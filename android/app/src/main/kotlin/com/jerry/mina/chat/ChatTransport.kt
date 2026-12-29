package com.jerry.mina.chat

import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.MalformedURLException
import java.net.SocketTimeoutException
import java.net.URL
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.ThreadFactory
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.HttpsURLConnection

internal const val CHAT_CONNECT_TIMEOUT_MS = 10_000
internal const val CHAT_TOTAL_TIMEOUT_MS = 90_000L
internal const val CHAT_MAX_REQUEST_BYTES = 64 * 1024
internal const val CHAT_MAX_RESPONSE_BYTES = 256 * 1024

/** HTTP 状态到固定错误码的映射；200 由调用方读取响应体。 */
internal fun chatErrorForStatus(code: Int): String? = when (code) {
    200 -> null
    in 200..299 -> "invalid_response"
    in 300..399 -> "redirect"
    401, 403 -> "auth"
    404 -> "not_found"
    429 -> "rate_limited"
    in 400..499 -> "rejected"
    in 500..599 -> "server"
    else -> "invalid_response"
}

/**
 * 单请求 HTTPS 传输。只访问已保存基础地址对应的 `/chat/completions`，
 * 请求/响应正文与密钥不进入日志；每个尝试只有一个终态回调。
 */
internal class ChatTransport(
    private val settingsSnapshot: () -> ChatSettings?,
    private val connectionOpener: (URL) -> HttpsURLConnection = { url ->
        url.openConnection() as HttpsURLConnection
    },
    private val connectTimeoutMs: Int = CHAT_CONNECT_TIMEOUT_MS,
    private val totalTimeoutMs: Long = CHAT_TOTAL_TIMEOUT_MS,
    private val maxRequestBytes: Int = CHAT_MAX_REQUEST_BYTES,
    private val maxResponseBytes: Int = CHAT_MAX_RESPONSE_BYTES,
) {
    private val worker = Executors.newCachedThreadPool(daemonFactory("mina-chat-worker"))
    private val timer: ScheduledExecutorService =
        Executors.newSingleThreadScheduledExecutor(daemonFactory("mina-chat-timer"))
    private val active = AtomicReference<Attempt?>(null)

    /**
     * 异步发起请求，立即返回。回调可能在后台线程或稍后发生，但绝不会在返回前同步调用；
     * 同一时刻只有一个活动请求，重复调用会异步回调 `busy`。
     */
    fun send(attemptId: Long, endpointUrl: String, requestBody: String, callback: (Long, String) -> Unit) {
        val gate = CountDownLatch(1)
        val attempt = Attempt(attemptId, callback, gate)
        try {
            if (!active.compareAndSet(null, attempt)) {
                deliverAsync(attemptId, errorJson("busy"), callback, gate)
                return
            }
            try {
                attempt.watchdog = timer.schedule({ onTimeout(attempt) }, totalTimeoutMs, TimeUnit.MILLISECONDS)
                worker.execute { runAttempt(attempt, endpointUrl, requestBody) }
            } catch (_: Throwable) {
                if (attempt.finish()) {
                    attempt.watchdog?.cancel(false)
                    active.compareAndSet(attempt, null)
                    deliverAsync(attemptId, errorJson("internal"), callback, gate)
                }
            }
        } finally {
            // 回调至少等到 send 完成调度后才交给其他线程，避免在返回前同步回调。
            gate.countDown()
        }
    }

    fun close() {
        worker.shutdownNow()
        timer.shutdownNow()
    }

    private fun runAttempt(attempt: Attempt, endpointUrl: String, requestBody: String) {
        try {
            if (attempt.isFinished()) return
            val settings = settingsSnapshot() ?: return fail(attempt, "config")
            if (!ChatRules.matchesEndpoint(endpointUrl, settings.baseUrl)) return fail(attempt, "config")
            val expectedEndpoint = ChatRules.endpointFor(settings.baseUrl) ?: return fail(attempt, "config")
            val body = requestBody.toByteArray(Charsets.UTF_8)
            if (body.size > maxRequestBytes) return fail(attempt, "too_large")
            val url = try {
                URL(expectedEndpoint)
            } catch (_: MalformedURLException) {
                return fail(attempt, "config")
            }
            if (url.protocol != "https") return fail(attempt, "config")
            val connection = try {
                connectionOpener(url)
            } catch (_: SocketTimeoutException) {
                return fail(attempt, "timeout")
            } catch (_: IOException) {
                return fail(attempt, "network")
            }
            attempt.connection.set(connection)
            if (attempt.isFinished()) return
            try {
                connection.instanceFollowRedirects = false
                connection.useCaches = false
                connection.connectTimeout = connectTimeoutMs
                connection.readTimeout = totalTimeoutMs.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
                connection.requestMethod = "POST"
                connection.doOutput = true
                connection.setRequestProperty("Content-Type", "application/json")
                connection.setRequestProperty("Accept", "application/json")
                connection.setRequestProperty("Authorization", "Bearer ${settings.apiKey}")
                connection.setFixedLengthStreamingMode(body.size)
                connection.outputStream.use { it.write(body) }
                val code = connection.responseCode
                val statusError = chatErrorForStatus(code)
                if (statusError != null) return fail(attempt, statusError)
                val declaredLength = connection.contentLengthLong
                if (declaredLength > maxResponseBytes) return fail(attempt, "too_large")
                val bytes = readBounded(connection.inputStream, maxResponseBytes)
                    ?: return fail(attempt, "too_large")
                // 空响应在这里按 invalid_response 处理；JSON 结构解析由 Rust 负责。
                if (bytes.isEmpty()) return fail(attempt, "invalid_response")
                finish(attempt, successJson(String(bytes, Charsets.UTF_8)))
            } catch (_: SocketTimeoutException) {
                fail(attempt, "timeout")
            } catch (_: IOException) {
                fail(attempt, "network")
            } catch (_: Throwable) {
                fail(attempt, "internal")
            }
        } catch (_: Throwable) {
            fail(attempt, "internal")
        } finally {
            disconnect(attempt)
        }
    }

    private fun readBounded(input: InputStream, limit: Int): ByteArray? {
        input.use { stream ->
            val output = ByteArrayOutputStream()
            val buffer = ByteArray(8192)
            var total = 0
            while (true) {
                val read = stream.read(buffer)
                if (read < 0) break
                if (read == 0) continue
                total += read
                if (total > limit) return null
                output.write(buffer, 0, read)
            }
            return output.toByteArray()
        }
    }

    private fun onTimeout(attempt: Attempt) {
        if (!attempt.finish()) return
        attempt.watchdog?.cancel(false)
        disconnect(attempt)
        active.compareAndSet(attempt, null)
        awaitGate(attempt.gate)
        try {
            attempt.callback(attempt.id, errorJson("timeout"))
        } catch (_: Throwable) {
            // 回调异常不能影响传输状态。
        }
    }

    private fun finish(attempt: Attempt, resultJson: String) {
        if (!attempt.finish()) return
        attempt.watchdog?.cancel(false)
        disconnect(attempt)
        active.compareAndSet(attempt, null)
        awaitGate(attempt.gate)
        try {
            attempt.callback(attempt.id, resultJson)
        } catch (_: Throwable) {
            // 回调异常不能影响传输状态。
        }
    }

    private fun fail(attempt: Attempt, code: String) {
        finish(attempt, errorJson(code))
    }

    private fun disconnect(attempt: Attempt) {
        try {
            attempt.connection.get()?.disconnect()
        } catch (_: Throwable) {
            // 关闭失败不影响终态判定。
        }
    }

    private fun deliverAsync(
        attemptId: Long,
        resultJson: String,
        callback: (Long, String) -> Unit,
        gate: CountDownLatch,
    ) {
        val task = Runnable {
            awaitGate(gate)
            try {
                callback(attemptId, resultJson)
            } catch (_: Throwable) {
                // 回调异常不能影响传输状态。
            }
        }
        try {
            worker.execute(task)
        } catch (_: Throwable) {
            try {
                Thread(task, "mina-chat-callback").apply {
                    isDaemon = true
                    start()
                }
            } catch (_: Throwable) {
                // 无可用线程时无法回调，Rust 侧兜底计时会结束等待。
            }
        }
    }

    private fun awaitGate(gate: CountDownLatch) {
        var interrupted = false
        while (true) {
            try {
                gate.await()
                break
            } catch (_: InterruptedException) {
                interrupted = true
            }
        }
        if (interrupted) Thread.currentThread().interrupt()
    }

    private fun successJson(body: String): String = try {
        JSONObject().put("ok", true).put("body", body).toString()
    } catch (_: Throwable) {
        errorJson("internal")
    }

    private fun errorJson(code: String): String = "{\"ok\":false,\"error\":\"$code\"}"

    private fun daemonFactory(prefix: String): ThreadFactory {
        val counter = AtomicInteger()
        return ThreadFactory { task ->
            Thread(task, "$prefix-${counter.incrementAndGet()}").apply { isDaemon = true }
        }
    }

    private class Attempt(val id: Long, val callback: (Long, String) -> Unit, val gate: CountDownLatch) {
        private val finished = AtomicBoolean(false)
        val connection = AtomicReference<HttpsURLConnection?>(null)

        @Volatile
        var watchdog: ScheduledFuture<*>? = null

        fun finish(): Boolean = finished.compareAndSet(false, true)

        fun isFinished(): Boolean = finished.get()
    }
}

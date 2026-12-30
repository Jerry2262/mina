package com.jerry.mina.chat

import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.PushbackInputStream
import java.net.MalformedURLException
import java.net.SocketTimeoutException
import java.net.URL
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.util.Locale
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
internal const val CHAT_STREAM_TOTAL_TIMEOUT_MS = 300_000L
internal const val CHAT_IDLE_TIMEOUT_MS = 90_000L
internal const val CHAT_MAX_REQUEST_BYTES = 64 * 1024
internal const val CHAT_MAX_RESPONSE_BYTES = 256 * 1024
internal const val CHAT_MAX_SSE_FRAME_BYTES = 64 * 1024
internal const val CHAT_MAX_SSE_EVENTS = 65_600
internal const val CHAT_MAX_SSE_BYTES = 20 * 1024 * 1024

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
 * SSE 帧由本类增量读取并转发 data 负载，事件 JSON 语义由 Rust 负责。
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
    private val streamTotalTimeoutMs: Long = CHAT_STREAM_TOTAL_TIMEOUT_MS,
    private val idleTimeoutMs: Long = CHAT_IDLE_TIMEOUT_MS,
    private val maxSseFrameBytes: Int = CHAT_MAX_SSE_FRAME_BYTES,
    private val maxSseEvents: Int = CHAT_MAX_SSE_EVENTS,
    private val maxSseBytes: Int = CHAT_MAX_SSE_BYTES,
) {
    private val worker = Executors.newCachedThreadPool(daemonFactory("mina-chat-worker"))
    private val timer: ScheduledExecutorService =
        Executors.newSingleThreadScheduledExecutor(daemonFactory("mina-chat-timer"))
    private val active = AtomicReference<Attempt?>(null)

    /** 兼容旧调用：requestId 取 attemptId，不接收阶段证据。 */
    fun send(attemptId: Long, endpointUrl: String, requestBody: String, callback: (Long, String) -> Unit) {
        send(attemptId, attemptId, endpointUrl, requestBody, { _, _ -> }, { _, _ -> }, callback)
    }

    /** 兼容旧调用：requestId 取 attemptId，不接收阶段证据。 */
    fun send(
        attemptId: Long,
        endpointUrl: String,
        requestBody: String,
        onStreamData: (Long, String) -> Unit,
        callback: (Long, String) -> Unit,
    ) {
        send(attemptId, attemptId, endpointUrl, requestBody, { _, _ -> }, onStreamData, callback)
    }

    /**
     * 异步发起请求，立即返回。回调可能在后台线程或稍后发生，但绝不会在返回前同步调用；
     * 同一时刻只有一个活动请求，重复调用会异步回调 `busy`。
     *
     * `requestId` 是流式数据、终态结果与阶段证据的唯一匹配键；`attemptId` 只随桥保留用于同轮关联，
     * 不参与回调匹配。阶段证据只上报 `pre_write`/`written`/`response`，不含正文或密钥。
     */
    fun send(
        requestId: Long,
        attemptId: Long,
        endpointUrl: String,
        requestBody: String,
        onStage: (Long, String) -> Unit,
        onStreamData: (Long, String) -> Unit,
        callback: (Long, String) -> Unit,
    ) {
        val gate = CountDownLatch(1)
        val attempt = Attempt(requestId, onStage, onStreamData, callback, gate, System.nanoTime())
        try {
            if (!active.compareAndSet(null, attempt)) {
                deliverAsync(attempt, errorJson("busy"), preWrite = true)
                return
            }
            try {
                val streaming = isStreamingRequest(requestBody)
                val initialTimeoutMs = if (streaming) streamTotalTimeoutMs else totalTimeoutMs
                val remainingMs = (initialTimeoutMs - elapsedMs(attempt)).coerceAtLeast(0)
                attempt.watchdog = timer.schedule({ onTimeout(attempt) }, remainingMs, TimeUnit.MILLISECONDS)
                worker.execute { runAttempt(attempt, endpointUrl, requestBody, streaming) }
            } catch (_: Throwable) {
                if (attempt.finish()) {
                    attempt.watchdog?.cancel(false)
                    active.compareAndSet(attempt, null)
                    deliverAsync(attempt, errorJson("internal"), preWrite = true)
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

    private fun runAttempt(attempt: Attempt, endpointUrl: String, requestBody: String, streamingRequest: Boolean) {
        var writeStarted = false
        try {
            awaitGate(attempt.gate)
            if (attempt.isFinished()) return
            val settings = settingsSnapshot() ?: return failPreWrite(attempt, "config")
            if (!ChatRules.matchesEndpoint(endpointUrl, settings.baseUrl)) return failPreWrite(attempt, "config")
            val expectedEndpoint = ChatRules.endpointFor(settings.baseUrl) ?: return failPreWrite(attempt, "config")
            val body = requestBody.toByteArray(Charsets.UTF_8)
            if (body.size > maxRequestBytes) return failPreWrite(attempt, "too_large")
            val url = try {
                URL(expectedEndpoint)
            } catch (_: MalformedURLException) {
                return failPreWrite(attempt, "config")
            }
            if (url.protocol != "https") return failPreWrite(attempt, "config")
            val connection = connectionOpener(url)
            attempt.connection.set(connection)
            if (attempt.isFinished()) return
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = connectTimeoutMs
            connection.readTimeout = idleTimeoutMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt()
            connection.requestMethod = "POST"
            connection.doOutput = true
            connection.setRequestProperty("Content-Type", "application/json")
            connection.setRequestProperty(
                "Accept",
                if (streamingRequest) "text/event-stream, application/json" else "application/json",
            )
            connection.setRequestProperty("Authorization", "Bearer ${settings.apiKey}")
            connection.setFixedLengthStreamingMode(body.size)
            connection.outputStream.use { stream ->
                writeStarted = true
                stream.write(body)
            }
            if (attempt.isFinished()) return
            attempt.deliverStage(STAGE_WRITTEN)
            if (attempt.isFinished()) return

            val code = connection.responseCode
            if (code !in 100..599) return fail(attempt, "network")
            attempt.deliverStage(STAGE_RESPONSE)
            val statusError = chatErrorForStatus(code)
            if (statusError != null) return fail(attempt, statusError)

            val declaredLength = connection.contentLengthLong
            when (responseKindFor(connection.contentType)) {
                ResponseKind.SSE -> {
                    if (!streamingRequest) return fail(attempt, "invalid_response")
                    if (declaredLength > maxSseBytes) return fail(attempt, "too_large")
                    val result = connection.inputStream.use { readSse(attempt, it) }
                    return finish(attempt, result)
                }
                ResponseKind.JSON -> {
                    if (streamingRequest && !enforceJsonTotalTimeout(attempt)) return
                    if (declaredLength > maxResponseBytes) return fail(attempt, "too_large")
                    val bytes = readBounded(connection.inputStream, maxResponseBytes)
                        ?: return fail(attempt, "too_large")
                    if (bytes.isEmpty()) return fail(attempt, "invalid_response")
                    return finish(attempt, successJson(String(bytes, Charsets.UTF_8)))
                }
                null -> {
                    val initialLimit = if (streamingRequest) maxSseBytes else maxResponseBytes
                    if (declaredLength > initialLimit) return fail(attempt, "too_large")
                    val input = PushbackInputStream(connection.inputStream, SNIFF_BUFFER_BYTES)
                    try {
                        when (sniffKind(input)) {
                            ResponseKind.SSE -> {
                                if (!streamingRequest) return fail(attempt, "invalid_response")
                                val result = readSse(attempt, input)
                                return finish(attempt, result)
                            }
                            ResponseKind.JSON -> {
                                if (streamingRequest && !enforceJsonTotalTimeout(attempt)) return
                                if (declaredLength > maxResponseBytes) return fail(attempt, "too_large")
                                val bytes = readBounded(input, maxResponseBytes)
                                    ?: return fail(attempt, "too_large")
                                if (bytes.isEmpty()) return fail(attempt, "invalid_response")
                                return finish(attempt, successJson(String(bytes, Charsets.UTF_8)))
                            }
                        }
                    } finally {
                        try {
                            input.close()
                        } catch (_: Throwable) {
                            // 关闭失败不影响终态判定。
                        }
                    }
                }
            }
        } catch (_: SocketTimeoutException) {
            if (writeStarted) fail(attempt, "timeout") else failPreWrite(attempt, "timeout")
        } catch (_: IOException) {
            if (writeStarted) fail(attempt, "network") else failPreWrite(attempt, "network")
        } catch (_: Throwable) {
            if (writeStarted) fail(attempt, "internal") else failPreWrite(attempt, "internal")
        } finally {
            disconnect(attempt)
        }
    }

    private fun isStreamingRequest(requestBody: String): Boolean = try {
        JSONObject(requestBody).opt("stream") == true
    } catch (_: Exception) {
        false
    }

    private fun responseKindFor(contentType: String?): ResponseKind? {
        val type = contentType?.substringBefore(';')?.trim()?.lowercase(Locale.ROOT) ?: return null
        return when {
            type == "text/event-stream" -> ResponseKind.SSE
            type == "application/json" || type == "text/json" || type.endsWith("+json") -> ResponseKind.JSON
            else -> null
        }
    }

    private fun sniffKind(input: PushbackInputStream): ResponseKind {
        val prefix = ByteArray(SNIFF_BUFFER_BYTES)
        var length = 0
        var result = ResponseKind.JSON
        try {
            var first = -1
            while (length < prefix.size) {
                val b = input.read()
                if (b < 0) break
                prefix[length++] = b.toByte()
                if (!isSniffWhitespace(b)) {
                    first = b
                    break
                }
            }
            if (first == ':'.code) {
                result = ResponseKind.SSE
            } else if (first == 'd'.code || first == 'e'.code || first == 'i'.code || first == 'r'.code) {
                val token = ByteArrayOutputStream()
                token.write(first)
                while (true) {
                    val tokenBytes = token.toByteArray()
                    val candidates = SSE_FIELDS.filter { startsWithAscii(it, tokenBytes) }
                    if (candidates.isEmpty()) {
                        result = ResponseKind.JSON
                        break
                    }
                    if (candidates.any { it.length == tokenBytes.size }) {
                        if (length >= prefix.size) {
                            result = ResponseKind.JSON
                            break
                        }
                        val b = input.read()
                        if (b < 0) {
                            result = ResponseKind.SSE
                            break
                        }
                        prefix[length++] = b.toByte()
                        result = if (b == ':'.code || b == '\r'.code || b == '\n'.code) {
                            ResponseKind.SSE
                        } else {
                            ResponseKind.JSON
                        }
                        break
                    }
                    if (length >= prefix.size) {
                        result = ResponseKind.JSON
                        break
                    }
                    val b = input.read()
                    if (b < 0) {
                        result = ResponseKind.JSON
                        break
                    }
                    prefix[length++] = b.toByte()
                    if (b == ':'.code || b == '\r'.code || b == '\n'.code) {
                        result = ResponseKind.JSON
                        break
                    }
                    token.write(b)
                }
            } else {
                result = ResponseKind.JSON
            }
        } finally {
            if (length > 0) input.unread(prefix, 0, length)
        }
        return result
    }

    private fun startsWithAscii(text: String, token: ByteArray): Boolean {
        if (token.size > text.length) return false
        for (i in token.indices) {
            if (text[i].code.toByte() != token[i]) return false
        }
        return true
    }

    private fun isSniffWhitespace(b: Int): Boolean =
        b == ' '.code || b == '\t'.code || b == '\r'.code || b == '\n'.code

    private fun readSse(attempt: Attempt, input: InputStream): String {
        val line = ByteArrayOutputStream()
        val eventData = ByteArrayOutputStream()
        var hasDataField = false
        var dataEvents = 0
        var rawBytes = 0
        var pendingCr = false

        fun resetEvent() {
            eventData.reset()
            hasDataField = false
        }

        fun dispatchEvent(): String? {
            if (!hasDataField) {
                resetEvent()
                return null
            }
            if (dataEvents >= maxSseEvents) return errorJson("too_large")
            dataEvents++
            val data = decodeUtf8(eventData.toByteArray()) ?: return errorJson("invalid_response")
            resetEvent()
            if (data.isEmpty()) return null
            attempt.deliverData(data)
            return if (data.trim() == "[DONE]") successJsonWithoutBody() else null
        }

        fun processLine(): String? {
            if (line.size() == 0) return dispatchEvent()
            val bytes = line.toByteArray()
            if (bytes[0] == ':'.code.toByte()) return null
            var colon = -1
            for (i in bytes.indices) {
                if (bytes[i] == ':'.code.toByte()) {
                    colon = i
                    break
                }
            }
            val fieldEnd = if (colon >= 0) colon else bytes.size
            if (!matchesDataField(bytes, fieldEnd)) return null
            val valueStart = if (colon >= 0) {
                var start = colon + 1
                if (start < bytes.size && bytes[start] == ' '.code.toByte()) start++
                start
            } else {
                bytes.size
            }
            val separatorBytes = if (hasDataField) 1 else 0
            if (eventData.size() + separatorBytes + (bytes.size - valueStart) > maxSseFrameBytes) {
                return errorJson("too_large")
            }
            if (hasDataField) eventData.write('\n'.code)
            eventData.write(bytes, valueStart, bytes.size - valueStart)
            hasDataField = true
            return null
        }

        while (true) {
            val raw = input.read()
            if (raw < 0) break
            rawBytes++
            if (rawBytes > maxSseBytes) return errorJson("too_large")
            if (pendingCr) {
                pendingCr = false
                if (raw == '\n'.code) continue
            }
            when (raw) {
                '\r'.code -> {
                    val terminal = processLine()
                    line.reset()
                    pendingCr = true
                    if (terminal != null) return terminal
                }
                '\n'.code -> {
                    val terminal = processLine()
                    line.reset()
                    if (terminal != null) return terminal
                }
                else -> {
                    if (line.size() >= maxSseFrameBytes) return errorJson("too_large")
                    line.write(raw)
                }
            }
        }
        return successJsonWithoutBody()
    }

    private fun matchesDataField(bytes: ByteArray, fieldEnd: Int): Boolean {
        if (fieldEnd != DATA_FIELD.size) return false
        for (i in 0 until fieldEnd) {
            if (bytes[i] != DATA_FIELD[i]) return false
        }
        return true
    }

    private fun decodeUtf8(bytes: ByteArray): String? = try {
        Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
            .decode(ByteBuffer.wrap(bytes))
            .toString()
    } catch (_: CharacterCodingException) {
        null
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

    private fun enforceJsonTotalTimeout(attempt: Attempt): Boolean {
        if (attempt.isFinished()) return false
        val remainingMs = totalTimeoutMs - elapsedMs(attempt)
        if (remainingMs <= 0) {
            onTimeout(attempt)
            return false
        }
        return try {
            attempt.watchdog?.cancel(false)
            attempt.watchdog = timer.schedule({ onTimeout(attempt) }, remainingMs, TimeUnit.MILLISECONDS)
            !attempt.isFinished()
        } catch (_: Throwable) {
            finish(attempt, errorJson("internal"))
            false
        }
    }

    private fun elapsedMs(attempt: Attempt): Long =
        (System.nanoTime() - attempt.startedAtNanos) / 1_000_000L

    private fun onTimeout(attempt: Attempt) {
        if (!attempt.finish()) return
        attempt.watchdog?.cancel(false)
        disconnect(attempt)
        active.compareAndSet(attempt, null)
        awaitGate(attempt.gate)
        attempt.deliverResult(errorJson("timeout"))
    }

    private fun finish(attempt: Attempt, resultJson: String, preWrite: Boolean = false) {
        if (!attempt.finish()) return
        attempt.watchdog?.cancel(false)
        disconnect(attempt)
        active.compareAndSet(attempt, null)
        awaitGate(attempt.gate)
        if (preWrite) attempt.deliverStage(STAGE_PRE_WRITE)
        attempt.deliverResult(resultJson)
    }

    private fun fail(attempt: Attempt, code: String) {
        finish(attempt, errorJson(code))
    }

    private fun failPreWrite(attempt: Attempt, code: String) {
        finish(attempt, errorJson(code), preWrite = true)
    }

    private fun disconnect(attempt: Attempt) {
        try {
            attempt.connection.get()?.disconnect()
        } catch (_: Throwable) {
            // 关闭失败不影响终态判定。
        }
    }

    private fun deliverAsync(
        attempt: Attempt,
        resultJson: String,
        preWrite: Boolean,
    ) {
        val task = Runnable {
            awaitGate(attempt.gate)
            if (preWrite) attempt.deliverStage(STAGE_PRE_WRITE)
            attempt.deliverResult(resultJson)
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

    private fun successJsonWithoutBody(): String = "{\"ok\":true}"

    private fun errorJson(code: String): String = "{\"ok\":false,\"error\":\"$code\"}"

    private fun daemonFactory(prefix: String): ThreadFactory {
        val counter = AtomicInteger()
        return ThreadFactory { task ->
            Thread(task, "$prefix-${counter.incrementAndGet()}").apply { isDaemon = true }
        }
    }

    private enum class ResponseKind { JSON, SSE }

    private class Attempt(
        val requestId: Long,
        private val onStage: (Long, String) -> Unit,
        private val onStreamData: (Long, String) -> Unit,
        private val callback: (Long, String) -> Unit,
        val gate: CountDownLatch,
        val startedAtNanos: Long,
    ) {
        private val finished = AtomicBoolean(false)
        private val callbackLock = Any()
        private val emittedStages = mutableSetOf<String>()
        val connection = AtomicReference<HttpsURLConnection?>(null)

        @Volatile
        var watchdog: ScheduledFuture<*>? = null

        fun finish(): Boolean = finished.compareAndSet(false, true)

        fun isFinished(): Boolean = finished.get()

        fun deliverStage(stage: String) {
            synchronized(callbackLock) {
                if (!emittedStages.add(stage)) return
                try {
                    onStage(requestId, stage)
                } catch (_: Throwable) {
                    // 回调异常不能影响传输状态与终态。
                }
            }
        }

        fun deliverData(data: String) {
            synchronized(callbackLock) {
                if (finished.get()) return
                try {
                    onStreamData(requestId, data)
                } catch (_: Throwable) {
                    // 回调异常不能影响流式读取和终态。
                }
            }
        }

        fun deliverResult(resultJson: String) {
            synchronized(callbackLock) {
                try {
                    callback(requestId, resultJson)
                } catch (_: Throwable) {
                    // 回调异常不能影响传输状态。
                }
            }
        }
    }

    private companion object {
        const val SNIFF_BUFFER_BYTES = 64
        const val STAGE_PRE_WRITE = "pre_write"
        const val STAGE_WRITTEN = "written"
        const val STAGE_RESPONSE = "response"
        val SSE_FIELDS = listOf("data", "event", "id", "retry")
        val DATA_FIELD = "data".toByteArray(Charsets.US_ASCII)
    }
}

package com.jerry.mina.chat

import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.PrintStream
import java.net.SocketTimeoutException
import java.net.URL
import java.net.UnknownHostException
import java.security.cert.Certificate
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLException

class ChatTransportTest {
    private var transport: ChatTransport? = null
    private val settings = ChatSettings(
        baseUrl = "https://api.example.com/v1",
        model = "model-a",
        apiKey = "sk-test-secret-123",
        source = "https://api.example.com",
    )
    private val endpoint = "https://api.example.com/v1/chat/completions"

    @After
    fun tearDown() {
        transport?.close()
    }

    private fun newTransport(
        snapshot: () -> ChatSettings? = { settings },
        opener: (URL) -> HttpsURLConnection = { error("connection must not be opened") },
        connectTimeoutMs: Int = CHAT_CONNECT_TIMEOUT_MS,
        totalTimeoutMs: Long = CHAT_TOTAL_TIMEOUT_MS,
        maxRequestBytes: Int = CHAT_MAX_REQUEST_BYTES,
        maxResponseBytes: Int = CHAT_MAX_RESPONSE_BYTES,
    ): ChatTransport = ChatTransport(
        settingsSnapshot = snapshot,
        connectionOpener = opener,
        connectTimeoutMs = connectTimeoutMs,
        totalTimeoutMs = totalTimeoutMs,
        maxRequestBytes = maxRequestBytes,
        maxResponseBytes = maxResponseBytes,
    ).also { transport = it }

    private fun okBody(json: String): String {
        val obj = JSONObject(json)
        assertTrue("expected ok: $json", obj.getBoolean("ok"))
        assertEquals(setOf("ok", "body"), obj.keySet())
        return obj.getString("body")
    }

    private fun assertError(json: String, code: String) {
        val obj = JSONObject(json)
        assertFalse("expected error: $json", obj.getBoolean("ok"))
        assertEquals(code, obj.getString("error"))
        assertEquals(setOf("ok", "error"), obj.keySet())
    }

    @Test
    fun sendReturnsImmediatelyAndCallbacksOnBackgroundThread() {
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val connection = FakeConnection(URL(endpoint))
        val t = newTransport(opener = {
            entered.countDown()
            release.await(5, TimeUnit.SECONDS)
            connection
        })
        val recorder = Recorder()
        val caller = Thread.currentThread().name
        val started = System.nanoTime()
        t.send(7, endpoint, "{\"model\":\"m\"}", recorder::callback)
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        try {
            assertTrue("send blocked for $elapsedMs ms", elapsedMs < 1_000)
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            assertEquals(0, recorder.count())
            release.countDown()
            val callback = recorder.awaitOne()
            assertEquals(7L, callback.id)
            assertEquals("{\"choices\":[]}", okBody(callback.json))
            assertNotEquals(caller, callback.thread)
            assertTrue(callback.thread.startsWith("mina-chat-"))
        } finally {
            release.countDown()
        }
    }

    @Test
    fun buildsPostWithBearerAndExpectedEndpoint() {
        var openedUrl: URL? = null
        val responseBody = "{\"choices\":[{\"message\":{\"content\":\"hi\"}}]}"
        val connection = FakeConnection(URL(endpoint), body = responseBody.toByteArray())
        val t = newTransport(opener = { url ->
            openedUrl = url
            connection
        })
        val recorder = Recorder()
        val body = "{\"model\":\"m\",\"stream\":false}"
        t.send(1, "https://API.Example.COM:443/v1/chat/completions", body, recorder::callback)
        val callback = recorder.awaitOne()
        assertEquals(1L, callback.id)
        assertEquals(responseBody, okBody(callback.json))
        assertEquals("https://api.example.com/v1/chat/completions", openedUrl.toString())
        assertEquals("POST", connection.methodSeen)
        assertTrue(connection.doOutputSeen)
        assertEquals("application/json", connection.header("Content-Type"))
        assertEquals("application/json", connection.header("Accept"))
        assertEquals("Bearer sk-test-secret-123", connection.header("Authorization"))
        assertEquals(setOf("Content-Type", "Accept", "Authorization"), connection.headerNames())
        assertEquals(body, connection.outputBytes.toString(Charsets.UTF_8))
        assertEquals(body.toByteArray().size.toLong(), connection.fixedLengthSeen)
        assertFalse(connection.followRedirectsSeen!!)
        assertFalse(connection.useCachesSeen!!)
        assertEquals(CHAT_CONNECT_TIMEOUT_MS, connection.connectTimeoutSeen)
        assertEquals(CHAT_TOTAL_TIMEOUT_MS.toInt(), connection.readTimeoutSeen)
        assertTrue(connection.disconnectCount.get() >= 1)
    }

    @Test
    fun rejectsNonHttpsAndUnexpectedEndpointsWithoutOpeningConnection() {
        var opened = 0
        val t = newTransport(opener = {
            opened++
            error("must not open")
        })
        val recorder = Recorder()
        val badEndpoints = listOf(
            "http://api.example.com/v1/chat/completions",
            "https://api.example.com/v2/chat/completions",
            "https://evil.example/v1/chat/completions",
            "https://api.example.com/v1/chat/completions/",
            "https://api.example.com/v1/chat/completions?x=1",
            "https://api.example.com/v1/chat/completions#f",
            "https://user@api.example.com/v1/chat/completions",
            "https://api.example.com:8443/v1/chat/completions",
            "not a url",
            "",
        )
        for ((index, bad) in badEndpoints.withIndex()) {
            t.send(index.toLong(), bad, "{}", recorder::callback)
            val callback = recorder.awaitOne()
            assertEquals(index.toLong(), callback.id)
            assertError(callback.json, "config")
            assertNotEquals(Thread.currentThread().name, callback.thread)
        }
        assertEquals(0, opened)
    }

    @Test
    fun missingSettingsReturnConfigWithoutConnecting() {
        var opened = 0
        val t = newTransport(snapshot = { null }, opener = {
            opened++
            error("must not open")
        })
        val recorder = Recorder()
        t.send(1, endpoint, "{}", recorder::callback)
        assertError(recorder.awaitOne().json, "config")
        assertEquals(0, opened)
    }

    @Test
    fun acceptsEquivalentEndpointAndConnectsToSavedAddress() {
        var snapshot = settings
        val urls = CopyOnWriteArrayList<String>()
        val t = newTransport(snapshot = { snapshot }, opener = { url ->
            urls += url.toString()
            FakeConnection(url)
        })
        val recorder = Recorder()
        t.send(1, "https://API.Example.COM:443/v1/chat/completions", "{}", recorder::callback)
        assertTrue(JSONObject(recorder.awaitOne().json).getBoolean("ok"))

        snapshot = settings.copy(baseUrl = "https://api.example.com/openai/v1", source = "https://api.example.com")
        t.send(2, "https://api.example.com/openai/v1/chat/completions", "{}", recorder::callback)
        assertTrue(JSONObject(recorder.awaitOne().json).getBoolean("ok"))
        assertEquals(
            listOf(
                "https://api.example.com/v1/chat/completions",
                "https://api.example.com/openai/v1/chat/completions",
            ),
            urls.toList(),
        )
    }

    @Test
    fun mapsHttpStatusesToFixedErrorsWithoutLeakingServerBody() {
        val cases = listOf(
            401 to "auth", 403 to "auth", 404 to "not_found", 429 to "rate_limited",
            400 to "rejected", 413 to "rejected", 422 to "rejected", 418 to "rejected", 499 to "rejected",
            500 to "server", 502 to "server", 599 to "server",
            301 to "redirect", 302 to "redirect", 303 to "redirect", 307 to "redirect", 308 to "redirect",
            399 to "redirect",
            201 to "invalid_response", 204 to "invalid_response", 299 to "invalid_response",
            199 to "invalid_response",
        )
        val connections = cases.map { (status, _) ->
            FakeConnection(URL(endpoint), status = status, body = "SECRET-SERVER-BODY-$status".toByteArray())
        }
        val iterator = connections.iterator()
        val t = newTransport(opener = { iterator.next() })
        val recorder = Recorder()
        for ((status, expected) in cases) {
            t.send(status.toLong(), endpoint, "{}", recorder::callback)
            val callback = recorder.awaitOne()
            assertEquals(status.toLong(), callback.id)
            assertError(callback.json, expected)
            assertFalse(callback.json.contains("SECRET-SERVER-BODY"))
            assertFalse(callback.json.contains("sk-test-secret-123"))
        }
        assertTrue(connections.all { it.inputStreamCalls.get() == 0 })
        assertTrue(connections.all { it.responseCodeCalls.get() == 1 })
        assertTrue(connections.all { it.followRedirectsSeen == false })
    }

    @Test
    fun successfulResponseDoesNotParseJsonAndRejectsEmptyBody() {
        val bodies = listOf("not json", "", "{}")
        val connections = bodies.map { FakeConnection(URL(endpoint), body = it.toByteArray()) }
        val iterator = connections.iterator()
        val t = newTransport(opener = { iterator.next() })
        val recorder = Recorder()
        t.send(1, endpoint, "{}", recorder::callback)
        assertEquals("not json", okBody(recorder.awaitOne().json))
        t.send(2, endpoint, "{}", recorder::callback)
        assertError(recorder.awaitOne().json, "invalid_response")
        t.send(3, endpoint, "{}", recorder::callback)
        assertEquals("{}", okBody(recorder.awaitOne().json))
        assertTrue(connections.all { it.inputStreamCalls.get() == 1 })
    }

    @Test
    fun enforcesResponseSizeLimit() {
        val limit = CHAT_MAX_RESPONSE_BYTES
        assertEquals(256 * 1024, limit)
        val declaredTooLarge = FakeConnection(URL(endpoint), body = "{}".toByteArray(), declaredLength = limit + 1L)
        val actualTooLarge = FakeConnection(
            URL(endpoint),
            body = ByteArray(limit + 1) { 'a'.code.toByte() },
            declaredLength = -1L,
        )
        val exact = FakeConnection(
            URL(endpoint),
            body = ByteArray(limit) { 'a'.code.toByte() },
            declaredLength = limit.toLong(),
        )
        val iterator = listOf(declaredTooLarge, actualTooLarge, exact).iterator()
        val t = newTransport(opener = { iterator.next() })
        val recorder = Recorder()

        t.send(1, endpoint, "{}", recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(0, declaredTooLarge.inputStreamCalls.get())

        t.send(2, endpoint, "{}", recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(1, actualTooLarge.inputStreamCalls.get())

        t.send(3, endpoint, "{}", recorder::callback)
        assertEquals(limit, okBody(recorder.awaitOne().json).length)
        assertEquals(1, exact.inputStreamCalls.get())
    }

    @Test
    fun enforcesRequestSizeLimitInUtf8Bytes() {
        var opened = 0
        val connection = FakeConnection(URL(endpoint))
        val t = newTransport(opener = {
            opened++
            connection
        })
        val recorder = Recorder()

        t.send(1, endpoint, "x".repeat(CHAT_MAX_REQUEST_BYTES + 1), recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(0, opened)

        val multibyte = "\u4e2d".repeat(CHAT_MAX_REQUEST_BYTES / 3 + 1)
        assertTrue(multibyte.toByteArray(Charsets.UTF_8).size > CHAT_MAX_REQUEST_BYTES)
        t.send(2, endpoint, multibyte, recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(0, opened)

        val exact = "x".repeat(CHAT_MAX_REQUEST_BYTES)
        t.send(3, endpoint, exact, recorder::callback)
        assertTrue(JSONObject(recorder.awaitOne().json).getBoolean("ok"))
        assertEquals(1, opened)
        assertEquals(CHAT_MAX_REQUEST_BYTES.toLong(), connection.fixedLengthSeen)
        assertEquals(CHAT_MAX_REQUEST_BYTES, connection.outputBytes.size)
    }

    @Test
    fun mapsNetworkTimeoutAndInternalErrorsWithoutLeakingExceptionText() {
        val failures: List<Pair<Throwable, String>> = listOf(
            UnknownHostException("SECRET-EXCEPTION-TEXT") to "network",
            IOException("SECRET-EXCEPTION-TEXT") to "network",
            SSLException("SECRET-EXCEPTION-TEXT") to "network",
            SocketTimeoutException("SECRET-EXCEPTION-TEXT") to "timeout",
            IllegalStateException("SECRET-EXCEPTION-TEXT") to "internal",
        )
        val connections = failures.map { (error, _) ->
            FakeConnection(URL(endpoint), responseError = error)
        }
        val iterator = connections.iterator()
        val t = newTransport(opener = { iterator.next() })
        val recorder = Recorder()
        for ((index, failure) in failures.withIndex()) {
            t.send(index.toLong(), endpoint, "{}", recorder::callback)
            val callback = recorder.awaitOne()
            assertEquals(index.toLong(), callback.id)
            assertError(callback.json, failure.second)
            assertFalse(callback.json.contains("SECRET-EXCEPTION-TEXT"))
            assertFalse(callback.json.contains("sk-test-secret-123"))
        }
    }

    @Test
    fun enforcesTotalTimeoutDisconnectsAndCallsBackOnce() {
        val gate = CountDownLatch(1)
        val readEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            body = "{\"late\":true}".toByteArray(),
            responseGate = gate,
            releaseGateOnDisconnect = true,
            readFailsAfterGate = true,
            inputEntered = readEntered,
        )
        val t = newTransport(opener = { connection }, totalTimeoutMs = 1_000)
        val recorder = Recorder()
        t.send(1, endpoint, "{}", recorder::callback)
        assertTrue(readEntered.await(5, TimeUnit.SECONDS))
        val callback = recorder.awaitOne(3_000)
        assertEquals(1L, callback.id)
        assertError(callback.json, "timeout")
        assertTrue(connection.disconnectCount.get() >= 1)
        Thread.sleep(200)
        assertEquals(1, recorder.count())
    }

    @Test
    fun lateResultFromTimedOutAttemptCannotAffectNewAttempt() {
        val gate = CountDownLatch(1)
        val readEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            body = "{\"old\":true}".toByteArray(),
            responseGate = gate,
            releaseGateOnDisconnect = false,
            readFailsAfterGate = false,
            inputEntered = readEntered,
        )
        val newConnection = FakeConnection(URL(endpoint), body = "{\"new\":true}".toByteArray())
        val iterator = listOf(oldConnection, newConnection).iterator()
        val t = newTransport(opener = { iterator.next() }, totalTimeoutMs = 1_000)
        val recorder = Recorder()

        t.send(1, endpoint, "{}", recorder::callback)
        assertTrue(readEntered.await(5, TimeUnit.SECONDS))
        val timeout = recorder.awaitOne(3_000)
        assertEquals(1L, timeout.id)
        assertError(timeout.json, "timeout")
        assertTrue(oldConnection.disconnectCount.get() >= 1)

        t.send(2, endpoint, "{}", recorder::callback)
        val fresh = recorder.awaitOne(3_000)
        assertEquals(2L, fresh.id)
        assertEquals("{\"new\":true}", okBody(fresh.json))

        gate.countDown()
        Thread.sleep(300)
        val all = recorder.all()
        assertEquals(2, all.size)
        assertEquals(listOf(1L, 2L), all.map { it.id })
        assertError(all[0].json, "timeout")
        assertEquals("{\"new\":true}", okBody(all[1].json))
        assertTrue(oldConnection.disconnectCount.get() >= 1)
    }

    @Test
    fun secondRequestWhileActiveGetsBusyAndNextAttemptWorks() {
        val gate = CountDownLatch(1)
        val entered = CountDownLatch(1)
        val opens = AtomicInteger()
        val first = FakeConnection(URL(endpoint), body = "{\"first\":true}".toByteArray(), responseGate = gate)
        val t = newTransport(opener = {
            if (opens.incrementAndGet() == 1) {
                entered.countDown()
                first
            } else {
                FakeConnection(URL(endpoint), body = "{\"second\":true}".toByteArray())
            }
        }, totalTimeoutMs = 5_000)
        val recorder = Recorder()

        t.send(1, endpoint, "{}", recorder::callback)
        assertTrue(entered.await(5, TimeUnit.SECONDS))
        t.send(2, endpoint, "{}", recorder::callback)
        val busy = recorder.awaitOne(3_000)
        assertEquals(2L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(1, opens.get())
        assertNotEquals(Thread.currentThread().name, busy.thread)
        assertTrue(busy.thread.startsWith("mina-chat-"))

        gate.countDown()
        val firstResult = recorder.awaitOne(3_000)
        assertEquals(1L, firstResult.id)
        assertEquals("{\"first\":true}", okBody(firstResult.json))

        t.send(3, endpoint, "{}", recorder::callback)
        val third = recorder.awaitOne(3_000)
        assertEquals(3L, third.id)
        assertEquals("{\"second\":true}", okBody(third.json))
        assertEquals(2, opens.get())
    }

    @Test
    fun callbackExceptionDoesNotBlockLaterRequests() {
        val firstConnection = FakeConnection(URL(endpoint), body = "{\"first\":true}".toByteArray())
        val secondConnection = FakeConnection(URL(endpoint), body = "{\"second\":true}".toByteArray())
        val iterator = listOf(firstConnection, secondConnection).iterator()
        val t = newTransport(opener = { iterator.next() })
        val firstCalled = CountDownLatch(1)
        t.send(1, endpoint, "{}", { _, _ ->
            firstCalled.countDown()
            throw IllegalStateException("callback failure")
        })
        assertTrue(firstCalled.await(5, TimeUnit.SECONDS))

        val recorder = Recorder()
        t.send(2, endpoint, "{}", recorder::callback)
        assertEquals("{\"second\":true}", okBody(recorder.awaitOne().json))
    }

    @Test
    fun neverWritesKeyOrBodiesToStandardStreams() {
        val originalOut = System.out
        val originalErr = System.err
        val out = ByteArrayOutputStream()
        val err = ByteArrayOutputStream()
        val key = "sk-UNIQUE-STREAM-SECRET-555"
        val requestMarker = "REQUEST-BODY-MARKER-555"
        val responseMarker = "RESPONSE-BODY-MARKER-555"
        val localSettings = settings.copy(apiKey = key)
        val connections = listOf(
            FakeConnection(URL(endpoint), body = "{\"content\":\"$responseMarker\"}".toByteArray()),
            FakeConnection(URL(endpoint), status = 500, body = responseMarker.toByteArray()),
        ).iterator()
        val t = newTransport(snapshot = { localSettings }, opener = { connections.next() })
        val recorder = Recorder()
        try {
            System.setOut(PrintStream(out, true, "UTF-8"))
            System.setErr(PrintStream(err, true, "UTF-8"))
            t.send(1, endpoint, requestMarker, recorder::callback)
            assertTrue(JSONObject(recorder.awaitOne().json).getBoolean("ok"))
            t.send(2, endpoint, requestMarker, recorder::callback)
            assertError(recorder.awaitOne().json, "server")
        } finally {
            System.setOut(originalOut)
            System.setErr(originalErr)
        }
        val logged = out.toString("UTF-8") + err.toString("UTF-8")
        assertFalse(logged.contains(key))
        assertFalse(logged.contains(requestMarker))
        assertFalse(logged.contains(responseMarker))
    }
}

private data class Callback(val id: Long, val json: String, val thread: String)

private class Recorder {
    private val queue = LinkedBlockingQueue<Callback>()
    private val all = CopyOnWriteArrayList<Callback>()

    fun callback(id: Long, json: String) {
        val item = Callback(id, json, Thread.currentThread().name)
        all += item
        queue += item
    }

    fun awaitOne(timeoutMs: Long = 5_000): Callback {
        val item = queue.poll(timeoutMs, TimeUnit.MILLISECONDS)
        assertNotNull("callback timeout", item)
        return item!!
    }

    fun count(): Int = all.size

    fun all(): List<Callback> = all.toList()
}

private class FakeConnection(
    url: URL,
    private val status: Int = 200,
    private val body: ByteArray = "{\"choices\":[]}".toByteArray(),
    private val declaredLength: Long = body.size.toLong(),
    private val responseError: Throwable? = null,
    private val responseGate: CountDownLatch? = null,
    private val releaseGateOnDisconnect: Boolean = false,
    private val readFailsAfterGate: Boolean = false,
    private val inputEntered: CountDownLatch? = null,
) : HttpsURLConnection(url) {
    private val headers = mutableMapOf<String, String>()
    private val output = ByteArrayOutputStream()

    val disconnectCount = AtomicInteger()
    val inputStreamCalls = AtomicInteger()
    val responseCodeCalls = AtomicInteger()
    val outputBytes: ByteArray get() = synchronized(output) { output.toByteArray() }

    @Volatile
    var methodSeen: String? = null

    @Volatile
    var doOutputSeen = false

    @Volatile
    var fixedLengthSeen = -1L

    @Volatile
    var followRedirectsSeen: Boolean? = null

    @Volatile
    var useCachesSeen: Boolean? = null

    @Volatile
    var connectTimeoutSeen = -1

    @Volatile
    var readTimeoutSeen = -1

    fun header(name: String): String? = synchronized(headers) { headers[name] }

    fun headerNames(): Set<String> = synchronized(headers) { headers.keys.toSet() }

    override fun connect() {
        // 不建立真实连接。
    }

    override fun disconnect() {
        disconnectCount.incrementAndGet()
        if (releaseGateOnDisconnect) responseGate?.countDown()
    }

    override fun usingProxy(): Boolean = false

    override fun getCipherSuite(): String = "TLS_AES_128_GCM_SHA256"

    override fun getLocalCertificates(): Array<Certificate>? = null

    override fun getServerCertificates(): Array<Certificate>? = null

    override fun setRequestProperty(key: String, value: String) {
        synchronized(headers) { headers[key] = value }
    }

    override fun getRequestProperty(key: String): String? = synchronized(headers) { headers[key] }

    override fun setFixedLengthStreamingMode(length: Int) {
        fixedLengthSeen = length.toLong()
    }

    override fun setFixedLengthStreamingMode(length: Long) {
        fixedLengthSeen = length
    }

    override fun getOutputStream(): OutputStream {
        methodSeen = requestMethod
        doOutputSeen = doOutput
        return object : OutputStream() {
            override fun write(b: Int) {
                synchronized(output) { output.write(b) }
            }

            override fun write(b: ByteArray, off: Int, len: Int) {
                synchronized(output) { output.write(b, off, len) }
            }
        }
    }

    override fun getResponseCode(): Int {
        responseCodeCalls.incrementAndGet()
        followRedirectsSeen = instanceFollowRedirects
        useCachesSeen = useCaches
        methodSeen = requestMethod
        connectTimeoutSeen = connectTimeout
        readTimeoutSeen = readTimeout
        responseError?.let { throw it }
        return status
    }

    override fun getContentLengthLong(): Long = declaredLength

    override fun getInputStream(): InputStream {
        inputStreamCalls.incrementAndGet()
        inputEntered?.countDown()
        val gate = responseGate
        return object : InputStream() {
            private var position = 0
            private var waited = false

            private fun waitGate() {
                if (!waited && gate != null) {
                    waited = true
                    gate.await()
                    if (readFailsAfterGate) throw IOException("connection closed")
                }
            }

            override fun read(): Int {
                waitGate()
                if (position >= body.size) return -1
                return body[position++].toInt() and 0xFF
            }

            override fun read(b: ByteArray, off: Int, len: Int): Int {
                if (len == 0) return 0
                waitGate()
                if (position >= body.size) return -1
                val count = minOf(len, body.size - position)
                System.arraycopy(body, position, b, off, count)
                position += count
                return count
            }
        }
    }
}

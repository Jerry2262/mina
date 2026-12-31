package com.jerry.mina.chat

import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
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
    private val settings = ChatServiceSnapshot(
        id = TEST_SERVICE_ID,
        baseUrl = "https://api.example.com/v1",
        source = "https://api.example.com",
        apiKey = "sk-test-secret-123",
        credentialVersion = TEST_CREDENTIAL_VERSION,
    )
    private val endpoint = TEST_ENDPOINT

    @After
    fun tearDown() {
        transport?.close()
    }

    private fun newTransport(
        snapshot: (Long) -> ChatServiceSnapshot? = { _ -> settings },
        opener: (URL) -> HttpsURLConnection = { error("connection must not be opened") },
        connectTimeoutMs: Int = CHAT_CONNECT_TIMEOUT_MS,
        totalTimeoutMs: Long = CHAT_TOTAL_TIMEOUT_MS,
        maxRequestBytes: Int = CHAT_MAX_REQUEST_BYTES,
        maxResponseBytes: Int = CHAT_MAX_RESPONSE_BYTES,
        streamTotalTimeoutMs: Long = CHAT_STREAM_TOTAL_TIMEOUT_MS,
        idleTimeoutMs: Long = CHAT_IDLE_TIMEOUT_MS,
        maxSseFrameBytes: Int = CHAT_MAX_SSE_FRAME_BYTES,
        maxSseEvents: Int = CHAT_MAX_SSE_EVENTS,
        maxSseBytes: Int = CHAT_MAX_SSE_BYTES,
        beforeWriteAuthorization: (Long) -> Unit = {},
        afterWriteAuthorization: (Long) -> Unit = {},
    ): ChatTransport = ChatTransport(
        settingsSnapshot = snapshot,
        connectionOpener = opener,
        connectTimeoutMs = connectTimeoutMs,
        totalTimeoutMs = totalTimeoutMs,
        maxRequestBytes = maxRequestBytes,
        maxResponseBytes = maxResponseBytes,
        streamTotalTimeoutMs = streamTotalTimeoutMs,
        idleTimeoutMs = idleTimeoutMs,
        maxSseFrameBytes = maxSseFrameBytes,
        maxSseEvents = maxSseEvents,
        maxSseBytes = maxSseBytes,
        beforeWriteAuthorization = beforeWriteAuthorization,
        afterWriteAuthorization = afterWriteAuthorization,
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

    private fun assertOkWithoutBody(json: String) {
        val obj = JSONObject(json)
        assertTrue("expected ok: $json", obj.getBoolean("ok"))
        assertEquals(setOf("ok"), obj.keySet())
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
            FakeConnection(
                URL(endpoint),
                body = "data: $responseMarker\n\ndata: [DONE]\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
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
            val streamRecorder = Recorder()
            t.send(
                3,
                endpoint,
                "{\"model\":\"$requestMarker\",\"stream\":true}",
                streamRecorder::onStreamData,
                streamRecorder::callback,
            )
            assertOkWithoutBody(streamRecorder.awaitOne().json)
            assertEquals(listOf(responseMarker, "[DONE]"), streamRecorder.dataAll().map { it.data })
        } finally {
            System.setOut(originalOut)
            System.setErr(originalErr)
        }
        val logged = out.toString("UTF-8") + err.toString("UTF-8")
        assertFalse(logged.contains(key))
        assertFalse(logged.contains(requestMarker))
        assertFalse(logged.contains(responseMarker))
    }

    @Test
    fun streamingLimitsMatchDesign() {
        assertEquals(10_000, CHAT_CONNECT_TIMEOUT_MS)
        assertEquals(90_000L, CHAT_TOTAL_TIMEOUT_MS)
        assertEquals(300_000L, CHAT_STREAM_TOTAL_TIMEOUT_MS)
        assertEquals(90_000L, CHAT_IDLE_TIMEOUT_MS)
        assertEquals(64 * 1024, CHAT_MAX_REQUEST_BYTES)
        assertEquals(256 * 1024, CHAT_MAX_RESPONSE_BYTES)
        assertEquals(64 * 1024, CHAT_MAX_SSE_FRAME_BYTES)
        assertEquals(65_600, CHAT_MAX_SSE_EVENTS)
        assertEquals(20 * 1024 * 1024, CHAT_MAX_SSE_BYTES)
    }

    @Test
    fun streamsSseEventsInOrderAndStopsAtDone() {
        val body = (
            ": keep-alive\r\n\r\n" +
                "event: message\r\nid: 1\r\nretry: 1000\r\n" +
                "data: {\"n\":1}\r\n" +
                "data: second line\r\n\r\n" +
                "data:\r\n\r\n" +
                "data: 你好\r\n\r\n" +
                "data: [DONE]\r\n\r\n" +
                "data: after-done\r\n\r\n"
            ).toByteArray(Charsets.UTF_8)
        val connection = FakeConnection(
            URL(endpoint),
            body = body,
            contentType = "text/event-stream",
        )
        val t = newTransport(opener = { connection })
        val recorder = Recorder()
        t.send(
            1,
            endpoint,
            "{\"model\":\"m\",\"stream\":true}",
            recorder::onStreamData,
            recorder::callback,
        )

        val terminal = recorder.awaitOne()
        assertEquals(1L, terminal.id)
        assertOkWithoutBody(terminal.json)
        assertEquals(
            listOf("{\"n\":1}\nsecond line", "你好", "[DONE]"),
            recorder.dataAll().map { it.data },
        )
        assertEquals("result:1", recorder.order().last())
        assertTrue(connection.bytesRead.get() < body.size)
        assertEquals("text/event-stream, application/json", connection.header("Accept"))
        assertEquals(CHAT_IDLE_TIMEOUT_MS.toInt(), connection.readTimeoutSeen)
        assertTrue(connection.disconnectCount.get() >= 1)
        Thread.sleep(100)
        assertEquals(1, recorder.count())
    }

    @Test
    fun sseCleanEofDispatchesOnlyCompleteEvents() {
        val connections = listOf(
            FakeConnection(
                URL(endpoint),
                body = "data: one\n\ndata: two\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
            FakeConnection(
                URL(endpoint),
                body = "data: complete\n\ndata: partial\n".toByteArray(),
                contentType = "text/event-stream",
            ),
        ).iterator()
        val t = newTransport(opener = { connections.next() })

        val first = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", first::onStreamData, first::callback)
        assertOkWithoutBody(first.awaitOne().json)
        assertEquals(listOf("one", "two"), first.dataAll().map { it.data })

        val second = Recorder()
        t.send(2, endpoint, "{\"stream\":true}", second::onStreamData, second::callback)
        assertOkWithoutBody(second.awaitOne().json)
        assertEquals(listOf("complete"), second.dataAll().map { it.data })
    }

    @Test
    fun detectsJsonAndSseAndRejectsSseWhenStreamingDisabled() {
        val connections = listOf(
            FakeConnection(
                URL(endpoint),
                body = "data: x\r\n\r\n".toByteArray(),
                contentType = "text/event-stream",
            ),
            FakeConnection(URL(endpoint), body = "data: x\r\n\r\n".toByteArray()),
            FakeConnection(URL(endpoint), body = "data: y\r\n\r\n".toByteArray()),
            FakeConnection(
                URL(endpoint),
                body = "{\"choices\":[{\"message\":{\"content\":\"hi\"}}]}".toByteArray(),
            ),
        )
        val iterator = connections.iterator()
        val t = newTransport(opener = { iterator.next() })
        val recorder = Recorder()

        t.send(1, endpoint, "{\"stream\":false}", recorder::onStreamData, recorder::callback)
        assertError(recorder.awaitOne().json, "invalid_response")
        assertEquals(0, connections[0].inputStreamCalls.get())

        t.send(2, endpoint, "{\"stream\":false}", recorder::onStreamData, recorder::callback)
        assertError(recorder.awaitOne().json, "invalid_response")

        t.send(3, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertOkWithoutBody(recorder.awaitOne().json)

        t.send(4, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertEquals(
            "{\"choices\":[{\"message\":{\"content\":\"hi\"}}]}",
            okBody(recorder.awaitOne().json),
        )
        assertEquals(listOf("y"), recorder.dataAll().map { it.data })
    }

    @Test
    fun streamingJsonFallbackUsesJsonPathAndLimit() {
        val jsonBody = "{\"choices\":[{\"message\":{\"content\":\"ok\"}}]}"
        val okConnection = FakeConnection(
            URL(endpoint),
            body = jsonBody.toByteArray(),
            contentType = "application/json; charset=utf-8",
        )
        val tooLarge = FakeConnection(
            URL(endpoint),
            body = "{\"a\":1}".toByteArray(),
            declaredLength = CHAT_MAX_RESPONSE_BYTES + 1L,
            contentType = "application/json",
        )
        val connections = listOf(okConnection, tooLarge).iterator()
        val t = newTransport(opener = { connections.next() })
        val recorder = Recorder()

        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertEquals(jsonBody, okBody(recorder.awaitOne().json))
        assertEquals("text/event-stream, application/json", okConnection.header("Accept"))
        assertEquals(CHAT_IDLE_TIMEOUT_MS.toInt(), okConnection.readTimeoutSeen)
        assertEquals(0, recorder.dataCount())

        t.send(2, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(0, tooLarge.inputStreamCalls.get())
        assertEquals(0, recorder.dataCount())
    }

    @Test
    fun streamingJsonFallbackUsesNonStreamDeadlineFromRequestStart() {
        val gate = CountDownLatch(1)
        val blocked = FakeConnection(
            URL(endpoint),
            body = "{\"a\":1}".toByteArray(),
            contentType = "application/json",
            responseGate = gate,
            releaseGateOnDisconnect = true,
            readFailsAfterGate = true,
        )
        val delayed = FakeConnection(
            URL(endpoint),
            body = "{\"a\":1}".toByteArray(),
            contentType = "application/json",
            responseDelayMs = 250,
        )
        val connections = listOf(blocked, delayed).iterator()
        val t = newTransport(
            opener = { connections.next() },
            totalTimeoutMs = 150,
            streamTotalTimeoutMs = 5_000,
            idleTimeoutMs = 5_000,
        )

        val first = Recorder()
        val started = System.nanoTime()
        t.send(1, endpoint, "{\"stream\":true}", first::onStreamData, first::callback)
        val terminal = first.awaitOne(2_000)
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        assertError(terminal.json, "timeout")
        assertTrue("JSON fallback used stream deadline: $elapsedMs ms", elapsedMs < 1_500)
        assertEquals(0, first.dataCount())
        Thread.sleep(200)
        assertEquals(1, first.count())

        val second = Recorder()
        t.send(2, endpoint, "{\"stream\":true}", second::onStreamData, second::callback)
        assertError(second.awaitOne(2_000).json, "timeout")
        assertEquals(0, second.dataCount())
    }

    @Test
    fun sseUsesStreamDeadlineAndSuppressesDataAfterTimeout() {
        val gate = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: x\n\n".toByteArray(),
            contentType = "text/event-stream",
            responseGate = gate,
            releaseGateOnDisconnect = true,
            readFailsAfterGate = false,
        )
        val t = newTransport(
            opener = { connection },
            totalTimeoutMs = 150,
            streamTotalTimeoutMs = 500,
            idleTimeoutMs = 5_000,
        )
        val recorder = Recorder()
        val started = System.nanoTime()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)

        val terminal = recorder.awaitOne(2_000)
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        assertError(terminal.json, "timeout")
        assertTrue("SSE used non-stream deadline: $elapsedMs ms", elapsedMs >= 300)
        assertEquals(5_000, connection.readTimeoutSeen)
        assertEquals(0, recorder.dataCount())
        assertTrue(connection.disconnectCount.get() >= 1)
        Thread.sleep(200)
        assertEquals(1, recorder.count())
    }

    @Test
    fun sseReadTimeoutMapsToTimeout() {
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: x\n\n".toByteArray(),
            contentType = "text/event-stream",
            inputError = SocketTimeoutException("idle timeout"),
        )
        val t = newTransport(
            opener = { connection },
            idleTimeoutMs = 1_234,
            streamTotalTimeoutMs = 5_000,
        )
        val recorder = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)

        assertError(recorder.awaitOne().json, "timeout")
        assertEquals(1_234, connection.readTimeoutSeen)
        assertEquals(0, recorder.dataCount())
        Thread.sleep(100)
        assertEquals(1, recorder.count())
    }

    @Test
    fun enforcesSseFrameAndEventLimits() {
        val connections = listOf(
            FakeConnection(
                URL(endpoint),
                body = "data: 12345678901234567890\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
            FakeConnection(
                URL(endpoint),
                body = "data: abcdefghij\ndata: klmnopqrst\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
        ).iterator()
        val t = newTransport(opener = { connections.next() }, maxSseFrameBytes = 20)

        val first = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", first::onStreamData, first::callback)
        assertError(first.awaitOne().json, "too_large")
        assertEquals(0, first.dataCount())

        val second = Recorder()
        t.send(2, endpoint, "{\"stream\":true}", second::onStreamData, second::callback)
        assertError(second.awaitOne().json, "too_large")
        assertEquals(0, second.dataCount())
    }

    @Test
    fun enforcesSseEventCountLimit() {
        val connections = listOf(
            FakeConnection(
                URL(endpoint),
                body = "data: a\n\ndata: b\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
            FakeConnection(
                URL(endpoint),
                body = "data: a\n\ndata: b\n\ndata: c\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
        ).iterator()
        val t = newTransport(opener = { connections.next() }, maxSseEvents = 2)

        val first = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", first::onStreamData, first::callback)
        assertOkWithoutBody(first.awaitOne().json)
        assertEquals(listOf("a", "b"), first.dataAll().map { it.data })

        val second = Recorder()
        t.send(2, endpoint, "{\"stream\":true}", second::onStreamData, second::callback)
        assertError(second.awaitOne().json, "too_large")
        assertEquals(listOf("a", "b"), second.dataAll().map { it.data })
    }

    @Test
    fun enforcesSseRawByteLimitIncludingComments() {
        val connection = FakeConnection(
            URL(endpoint),
            body = ": 12345678901234567890\r\n\r\n".toByteArray(),
            declaredLength = -1L,
            contentType = "text/event-stream",
        )
        val t = newTransport(opener = { connection }, maxSseBytes = 20)
        val recorder = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertError(recorder.awaitOne().json, "too_large")
        assertEquals(0, recorder.dataCount())
    }

    @Test
    fun sseResponseIsNotLimitedByJsonResponseSize() {
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: 1234567890\n\n".toByteArray(),
            contentType = "text/event-stream",
        )
        val t = newTransport(opener = { connection }, maxResponseBytes = 8)
        val recorder = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)
        assertOkWithoutBody(recorder.awaitOne().json)
        assertEquals(listOf("1234567890"), recorder.dataAll().map { it.data })
    }

    @Test
    fun recognizesDoneWithTrailingSpacesAndStopsBeforeFurtherRead() {
        assertDoneWithTrailingWhitespace("[DONE]  ")
    }

    @Test
    fun recognizesDoneWithTrailingTabAndStopsBeforeFurtherRead() {
        assertDoneWithTrailingWhitespace("[DONE]\t")
    }

    private fun assertDoneWithTrailingWhitespace(payload: String) {
        val frame = "data: $payload\n\n".toByteArray()
        val connection = FakeConnection(
            URL(endpoint),
            body = frame,
            contentType = "text/event-stream",
            failAfterBytes = frame.size,
        )
        val t = newTransport(opener = { connection })
        val recorder = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)

        val terminal = recorder.awaitOne()
        assertOkWithoutBody(terminal.json)
        assertEquals(listOf(payload), recorder.dataAll().map { it.data })
        assertEquals(frame.size, connection.bytesRead.get())
        assertEquals("result:1", recorder.order().last())
    }

    @Test
    fun sseContentContainingDonePrefixButNotDoneIsNotTerminal() {
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: [DONE]x\n\ndata: after\n\n".toByteArray(),
            contentType = "text/event-stream",
        )
        val t = newTransport(opener = { connection })
        val recorder = Recorder()
        t.send(1, endpoint, "{\"stream\":true}", recorder::onStreamData, recorder::callback)

        assertOkWithoutBody(recorder.awaitOne().json)
        assertEquals(listOf("[DONE]x", "after"), recorder.dataAll().map { it.data })
    }

    @Test
    fun streamTrueWithTargetEffortCombinationForwardsBodiesUnchanged() {
        val targetSettings = ChatServiceSnapshot(
            id = TEST_SERVICE_ID,
            baseUrl = "https://api.deepseek.com",
            source = "https://api.deepseek.com",
            apiKey = "sk-test-secret-123",
            credentialVersion = TEST_CREDENTIAL_VERSION,
        )
        val targetEndpoint = "https://api.deepseek.com/chat/completions"
        val baseBody = "{\"model\":\"deepseek-flash\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}],\"stream\":true"
        val bodies = listOf(
            "$baseBody}",
            "$baseBody,\"reasoning_effort\":\"high\"}",
            "$baseBody,\"reasoning_effort\":\"low\"}",
            "$baseBody,\"reasoning_effort\":\"max\"}",
        )
        val connections = bodies.map {
            FakeConnection(
                URL(targetEndpoint),
                body = "data: [DONE]\n\n".toByteArray(),
                contentType = "text/event-stream",
            )
        }
        var opened = 0
        val t = newTransport(
            snapshot = { targetSettings },
            opener = { connections[opened++] },
        )

        for ((index, body) in bodies.withIndex()) {
            val recorder = Recorder()
            t.send((index + 1).toLong(), targetEndpoint, body, recorder::onStreamData, recorder::callback)
            assertOkWithoutBody(recorder.awaitOne().json)
            assertEquals(body, connections[index].outputBytes.toString(Charsets.UTF_8))
            assertEquals("text/event-stream, application/json", connections[index].header("Accept"))
            assertEquals(listOf("[DONE]"), recorder.dataAll().map { it.data })
        }
    }

    @Test
    fun rejectedStreamingEffortRequestsAreNotRetriedOrStrippedAndManualRetryUsesCurrentBody() {
        val targetSettings = ChatServiceSnapshot(
            id = TEST_SERVICE_ID,
            baseUrl = "https://api.deepseek.com",
            source = "https://api.deepseek.com",
            apiKey = "sk-test-secret-123",
            credentialVersion = TEST_CREDENTIAL_VERSION,
        )
        val targetEndpoint = "https://api.deepseek.com/chat/completions"
        val baseBody = "{\"model\":\"deepseek-flash\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}],\"stream\":true"
        val rejectedBodies = listOf(
            "$baseBody,\"reasoning_effort\":\"max\"}",
            "$baseBody,\"reasoning_effort\":\"high\"}",
        )
        val currentBody = "$baseBody}"
        val connections = listOf(
            FakeConnection(
                URL(targetEndpoint),
                status = 400,
                body = "SECRET-SERVER-DETAIL".toByteArray(),
            ),
            FakeConnection(
                URL(targetEndpoint),
                status = 422,
                body = "SECRET-SERVER-DETAIL".toByteArray(),
            ),
            FakeConnection(
                URL(targetEndpoint),
                body = "data: [DONE]\n\n".toByteArray(),
                contentType = "text/event-stream",
            ),
        )
        val iterator = connections.iterator()
        val opens = AtomicInteger()
        val t = newTransport(
            snapshot = { targetSettings },
            opener = {
                opens.incrementAndGet()
                iterator.next()
            },
        )

        for ((index, body) in rejectedBodies.withIndex()) {
            val recorder = Recorder()
            t.send((index + 1).toLong(), targetEndpoint, body, recorder::onStreamData, recorder::callback)
            val terminal = recorder.awaitOne()
            assertEquals((index + 1).toLong(), terminal.id)
            assertError(terminal.json, "rejected")
            assertFalse(terminal.json.contains("SECRET-SERVER-DETAIL"))
            assertEquals(0, recorder.dataCount())
            assertEquals(1, recorder.count())
            assertEquals(1, connections[index].responseCodeCalls.get())
            assertEquals(0, connections[index].inputStreamCalls.get())
            assertEquals(body, connections[index].outputBytes.toString(Charsets.UTF_8))
            assertEquals("text/event-stream, application/json", connections[index].header("Accept"))
        }
        Thread.sleep(100)
        assertEquals(2, opens.get())

        // 手动重试由调用方按当前配置提供新的请求体，传输层不自动去参/降档/重试。
        val retry = Recorder()
        t.send(3, targetEndpoint, currentBody, retry::onStreamData, retry::callback)
        assertOkWithoutBody(retry.awaitOne().json)
        assertEquals(3, opens.get())
        assertEquals(currentBody, connections[2].outputBytes.toString(Charsets.UTF_8))
        assertFalse(connections[2].outputBytes.toString(Charsets.UTF_8).contains("reasoning_effort"))
        assertEquals("text/event-stream, application/json", connections[2].header("Accept"))
        assertEquals(listOf("[DONE]"), retry.dataAll().map { it.data })
    }

    @Test
    fun streamTrueWithEffortAndRoleBodyIsForwardedUnchanged() {
        val targetSettings = ChatServiceSnapshot(
            id = TEST_SERVICE_ID,
            baseUrl = "https://api.deepseek.com",
            source = "https://api.deepseek.com",
            apiKey = "sk-test-secret-123",
            credentialVersion = TEST_CREDENTIAL_VERSION,
        )
        val targetEndpoint = "https://api.deepseek.com/chat/completions"
        val body = "{\"model\":\"deepseek-flash\"," +
            "\"messages\":[{\"role\":\"system\",\"content\":\"温和\"},{\"role\":\"user\",\"content\":\"hi\"}]," +
            "\"stream\":true,\"reasoning_effort\":\"max\"}"
        val connection = FakeConnection(
            URL(targetEndpoint),
            body = "data: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
        )
        val t = newTransport(snapshot = { targetSettings }, opener = { connection })
        val recorder = Recorder()
        t.send(1, targetEndpoint, body, recorder::onStreamData, recorder::callback)

        assertOkWithoutBody(recorder.awaitOne().json)
        assertEquals(body, connection.outputBytes.toString(Charsets.UTF_8))
        assertEquals("text/event-stream, application/json", connection.header("Accept"))
        assertEquals(listOf("[DONE]"), recorder.dataAll().map { it.data })
    }

    @Test
    fun requestIdMatchesResultStreamAndStageCallbacks() {
        val requestId = 900L
        val attemptId = 7L
        val key = "sk-UNIQUE-STAGE-SECRET-900"
        val requestMarker = "REQUEST-STAGE-MARKER-900"
        val responseMarker = "RESPONSE-STAGE-MARKER-900"
        val localSettings = settings.copy(apiKey = key)
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: $responseMarker\n\ndata: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
        )
        val t = newTransport(snapshot = { localSettings }, opener = { connection })
        val recorder = Recorder()
        val body = "{\"model\":\"$requestMarker\",\"stream\":true}"
        t.send(
            requestId,
            attemptId,
            endpoint,
            body,
            recorder::onStage,
            recorder::onStreamData,
            recorder::callback,
        )

        val result = recorder.awaitOne()
        assertEquals(requestId, result.id)
        assertOkWithoutBody(result.json)
        assertEquals(listOf(responseMarker, "[DONE]"), recorder.dataAll().map { it.data })
        assertTrue(recorder.dataAll().all { it.id == requestId })
        assertEquals(listOf("written", "response"), recorder.stageAll().map { it.stage })
        assertTrue(recorder.stageAll().all { it.id == requestId })
        assertTrue(
            recorder.stageAll().none {
                it.stage.contains(key) ||
                    it.stage.contains(requestMarker) ||
                    it.stage.contains(responseMarker)
            },
        )
        assertEquals(body, connection.outputBytes.toString(Charsets.UTF_8))
        assertEquals(1, connection.outputClosed.get())
        val order = recorder.order()
        assertTrue(order.indexOf("stage:$requestId:written") < order.indexOf("stage:$requestId:response"))
        assertEquals("result:$requestId", order.last())
    }

    @Test
    fun legacyOverloadsKeepAttemptIdForCallbacks() {
        val first = FakeConnection(URL(endpoint), body = "{\"legacy\":true}".toByteArray())
        val second = FakeConnection(
            URL(endpoint),
            body = "data: legacy\n\n".toByteArray(),
            contentType = "text/event-stream",
        )
        val connections = listOf(first, second).iterator()
        val t = newTransport(opener = { connections.next() })

        val callbackOnly = Recorder()
        t.send(5, endpoint, "{}", callbackOnly::callback)
        val result = callbackOnly.awaitOne()
        assertEquals(5L, result.id)
        assertEquals("{\"legacy\":true}", okBody(result.json))

        val streaming = Recorder()
        t.send(6, endpoint, "{\"stream\":true}", streaming::onStreamData, streaming::callback)
        assertOkWithoutBody(streaming.awaitOne().json)
        assertEquals(listOf(6L), streaming.dataAll().map { it.id })
    }

    @Test
    fun writtenStageWaitsForOutputStreamClose() {
        val closeGate = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            body = "{\"ok\":true}".toByteArray(),
            closeGate = closeGate,
            closeEntered = closeEntered,
        )
        val t = newTransport(opener = { connection })
        val recorder = Recorder()
        t.send(31, 4, endpoint, "{}", recorder::onStage, recorder::onStreamData, recorder::callback)
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))
        assertTrue(recorder.stageAll().isEmpty())
        assertEquals(0, recorder.count())

        closeGate.countDown()
        val result = recorder.awaitOne()
        assertEquals(31L, result.id)
        assertTrue(JSONObject(result.json).getBoolean("ok"))
        assertEquals(listOf("written", "response"), recorder.stageAll().map { it.stage })
        assertTrue(recorder.stageAll().all { it.id == 31L })
        assertEquals(1, connection.outputClosed.get())
    }

    @Test
    fun writeAndCloseFailuresDoNotReportPreWriteOrWritten() {
        val writeFailure = FakeConnection(
            URL(endpoint),
            writeError = IOException("SECRET-WRITE-FAILURE"),
        )
        val closeFailure = FakeConnection(
            URL(endpoint),
            closeError = IOException("SECRET-CLOSE-FAILURE"),
        )
        val connections = listOf(writeFailure, closeFailure).iterator()
        val t = newTransport(opener = { connections.next() })

        val writeRecorder = Recorder()
        t.send(41, 1, endpoint, "{}", writeRecorder::onStage, writeRecorder::onStreamData, writeRecorder::callback)
        val writeResult = writeRecorder.awaitOne()
        assertEquals(41L, writeResult.id)
        assertError(writeResult.json, "network")
        assertFalse(writeResult.json.contains("SECRET-WRITE-FAILURE"))
        assertTrue(writeRecorder.stageAll().isEmpty())

        val closeRecorder = Recorder()
        t.send(42, 2, endpoint, "{}", closeRecorder::onStage, closeRecorder::onStreamData, closeRecorder::callback)
        val closeResult = closeRecorder.awaitOne()
        assertEquals(42L, closeResult.id)
        assertError(closeResult.json, "network")
        assertFalse(closeResult.json.contains("SECRET-CLOSE-FAILURE"))
        assertTrue(closeRecorder.stageAll().isEmpty())
        assertEquals(0, closeFailure.outputClosed.get())
    }

    @Test
    fun rejectedResponseReportsWrittenAndResponseWithoutLeakingBody() {
        val key = "sk-REJECT-SECRET-500"
        val serverBody = "SECRET-REJECT-BODY-500"
        val connection = FakeConnection(
            URL(endpoint),
            status = 400,
            body = serverBody.toByteArray(),
        )
        val t = newTransport(snapshot = { settings.copy(apiKey = key) }, opener = { connection })
        val recorder = Recorder()
        t.send(51, 9, endpoint, "{\"model\":\"m\"}", recorder::onStage, recorder::onStreamData, recorder::callback)

        val result = recorder.awaitOne()
        assertEquals(51L, result.id)
        assertError(result.json, "rejected")
        assertFalse(result.json.contains(serverBody))
        assertFalse(result.json.contains(key))
        assertEquals(listOf("written", "response"), recorder.stageAll().map { it.stage })
        assertTrue(recorder.stageAll().all { it.id == 51L })
        assertTrue(recorder.stageAll().none { it.stage.contains(serverBody) || it.stage.contains(key) })
        assertEquals(1, connection.responseCodeCalls.get())
        assertEquals(0, connection.inputStreamCalls.get())
        assertEquals(1, connection.outputClosed.get())
    }

    @Test
    fun responseStageOnlyForValidHttpStatusCodes() {
        val key = "sk-STATUS-RANGE-SECRET"
        val validBody = "SECRET-VALID-STATUS-199"
        val invalidBody = "SECRET-INVALID-STATUS-MINUS-ONE"
        val valid = FakeConnection(URL(endpoint), status = 199, body = validBody.toByteArray())
        val invalid = FakeConnection(URL(endpoint), status = -1, body = invalidBody.toByteArray())
        val connections = listOf(valid, invalid).iterator()
        val t = newTransport(snapshot = { settings.copy(apiKey = key) }, opener = { connections.next() })

        val validRecorder = Recorder()
        t.send(101, 1, endpoint, "{}", validRecorder::onStage, validRecorder::onStreamData, validRecorder::callback)
        val validResult = validRecorder.awaitOne()
        assertEquals(101L, validResult.id)
        assertError(validResult.json, "invalid_response")
        assertFalse(validResult.json.contains(validBody))
        assertFalse(validResult.json.contains(key))
        assertEquals(listOf("written", "response"), validRecorder.stageAll().map { it.stage })
        assertTrue(validRecorder.stageAll().all { it.id == 101L })
        assertEquals(0, valid.inputStreamCalls.get())

        val invalidRecorder = Recorder()
        t.send(
            102,
            2,
            endpoint,
            "{}",
            invalidRecorder::onStage,
            invalidRecorder::onStreamData,
            invalidRecorder::callback,
        )
        val invalidResult = invalidRecorder.awaitOne()
        assertEquals(102L, invalidResult.id)
        assertError(invalidResult.json, "network")
        assertFalse(invalidResult.json.contains(invalidBody))
        assertFalse(invalidResult.json.contains(key))
        assertEquals(listOf("written"), invalidRecorder.stageAll().map { it.stage })
        assertTrue(invalidRecorder.stageAll().all { it.id == 102L })
        assertEquals(0, invalid.inputStreamCalls.get())
    }

    @Test
    fun busySecondRequestReportsPreWriteOnlyForBusyAttempt() {
        val responseGate = CountDownLatch(1)
        val readEntered = CountDownLatch(1)
        val first = FakeConnection(
            URL(endpoint),
            body = "{\"first\":true}".toByteArray(),
            responseGate = responseGate,
            inputEntered = readEntered,
        )
        val t = newTransport(opener = { first }, totalTimeoutMs = 5_000)
        val firstRecorder = Recorder()
        val secondRecorder = Recorder()
        t.send(61, 1, endpoint, "{}", firstRecorder::onStage, firstRecorder::onStreamData, firstRecorder::callback)
        assertTrue(readEntered.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("written", "response"), firstRecorder.stageAll().map { it.stage })

        t.send(62, 2, endpoint, "{}", secondRecorder::onStage, secondRecorder::onStreamData, secondRecorder::callback)
        val busy = secondRecorder.awaitOne(3_000)
        assertEquals(62L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), secondRecorder.stageAll().map { it.stage })
        assertEquals(listOf(62L), secondRecorder.stageAll().map { it.id })
        assertEquals(0, secondRecorder.dataCount())

        responseGate.countDown()
        val firstResult = firstRecorder.awaitOne(3_000)
        assertEquals(61L, firstResult.id)
        assertEquals("{\"first\":true}", okBody(firstResult.json))
        assertEquals(listOf("written", "response"), firstRecorder.stageAll().map { it.stage })
        assertTrue(firstRecorder.stageAll().all { it.id == 61L })
    }

    @Test
    fun preWriteNegativeEvidenceCoversConfigAndOversize() {
        var configured = false
        var opened = 0
        val t = newTransport(
            snapshot = { if (configured) settings else null },
            opener = {
                opened++
                error("must not open")
            },
            maxRequestBytes = 8,
        )

        val configRecorder = Recorder()
        t.send(71, 1, endpoint, "{}", configRecorder::onStage, configRecorder::onStreamData, configRecorder::callback)
        val configResult = configRecorder.awaitOne()
        assertEquals(71L, configResult.id)
        assertError(configResult.json, "config")
        assertEquals(listOf("pre_write"), configRecorder.stageAll().map { it.stage })
        assertEquals(listOf(71L), configRecorder.stageAll().map { it.id })
        assertEquals(0, opened)

        configured = true
        val oversizeRecorder = Recorder()
        t.send(
            72,
            2,
            endpoint,
            "x".repeat(9),
            oversizeRecorder::onStage,
            oversizeRecorder::onStreamData,
            oversizeRecorder::callback,
        )
        val oversizeResult = oversizeRecorder.awaitOne()
        assertEquals(72L, oversizeResult.id)
        assertError(oversizeResult.json, "too_large")
        assertEquals(listOf("pre_write"), oversizeRecorder.stageAll().map { it.stage })
        assertEquals(listOf(72L), oversizeRecorder.stageAll().map { it.id })
        assertEquals(0, opened)
    }

    @Test
    fun connectionFailureBeforeWriteReportsPreWrite() {
        val t = newTransport(opener = { throw IOException("SECRET-CONNECT-FAILURE") })
        val recorder = Recorder()
        t.send(81, 3, endpoint, "{}", recorder::onStage, recorder::onStreamData, recorder::callback)

        val result = recorder.awaitOne()
        assertEquals(81L, result.id)
        assertError(result.json, "network")
        assertFalse(result.json.contains("SECRET-CONNECT-FAILURE"))
        assertEquals(listOf("pre_write"), recorder.stageAll().map { it.stage })
        assertEquals(listOf(81L), recorder.stageAll().map { it.id })
    }

    @Test
    fun timeoutDuringWriteDoesNotReportPreWriteOrWritten() {
        val writeGate = CountDownLatch(1)
        val writeEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            writeGate = writeGate,
            releaseWriteGateOnDisconnect = true,
            writeFailsAfterGate = true,
            writeEntered = writeEntered,
        )
        val t = newTransport(opener = { connection }, totalTimeoutMs = 1_000)
        val recorder = Recorder()
        t.send(91, 1, endpoint, "{}", recorder::onStage, recorder::onStreamData, recorder::callback)
        assertTrue(writeEntered.await(5, TimeUnit.SECONDS))

        val result = recorder.awaitOne(3_000)
        assertEquals(91L, result.id)
        assertError(result.json, "timeout")
        Thread.sleep(100)
        assertTrue(recorder.stageAll().isEmpty())
        assertEquals(1, recorder.count())
        assertTrue(connection.disconnectCount.get() >= 1)
    }

    @Test
    fun timeoutDuringCloseDoesNotReportPreWriteOrWritten() {
        val closeGate = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            closeGate = closeGate,
            releaseCloseGateOnDisconnect = true,
            closeEntered = closeEntered,
        )
        val t = newTransport(opener = { connection }, totalTimeoutMs = 1_000)
        val recorder = Recorder()
        t.send(92, 2, endpoint, "{}", recorder::onStage, recorder::onStreamData, recorder::callback)
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))

        val result = recorder.awaitOne(3_000)
        assertEquals(92L, result.id)
        assertError(result.json, "timeout")
        Thread.sleep(100)
        assertTrue(recorder.stageAll().isEmpty())
        assertEquals(1, recorder.count())
        assertTrue(connection.disconnectCount.get() >= 1)
    }

    @Test
    fun revokedGenerationSendIsRejectedWithPreWriteInterrupted() {
        var opened = 0
        val normal = FakeConnection(URL(endpoint), body = "{\"ok\":true}".toByteArray())
        val t = newTransport(opener = {
            opened++
            normal
        })
        assertTrue(t.revokeWrites(1, 100))

        val rejected = Recorder()
        t.send(
            201,
            1,
            1,
            endpoint,
            "{\"model\":\"SECRET-REVOKED-BODY\"}",
            rejected::onStage,
            rejected::onStreamData,
            rejected::callback,
        )
        val result = rejected.awaitOne()
        assertEquals(201L, result.id)
        assertError(result.json, "interrupted")
        assertFalse(result.json.contains("SECRET-REVOKED-BODY"))
        assertEquals(listOf("pre_write"), rejected.stageAll().map { it.stage })
        assertTrue(rejected.stageAll().all { it.id == 201L })
        assertEquals(0, opened)

        val fresh = Recorder()
        t.send(202, 2, 2, endpoint, "{}", fresh::onStage, fresh::onStreamData, fresh::callback)
        val freshResult = fresh.awaitOne()
        assertEquals(202L, freshResult.id)
        assertEquals("{\"ok\":true}", okBody(freshResult.json))
        assertEquals(listOf("written", "response"), fresh.stageAll().map { it.stage })
        assertEquals(1, opened)
    }

    @Test
    fun revokeBeforeWritePermissionReportsPreWriteAndBlocksLateWrite() {
        val permissionEntered = CountDownLatch(1)
        val permissionGate = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint), closeEntered = oldCloseEntered)
        val newConnection = FakeConnection(URL(endpoint), body = "{\"new\":true}".toByteArray())
        val connections = listOf(oldConnection, newConnection).iterator()
        val t = newTransport(
            opener = { connections.next() },
            beforeWriteAuthorization = { id ->
                if (id == 211L) {
                    permissionEntered.countDown()
                    permissionGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.send(
            211,
            1,
            1,
            endpoint,
            "{\"model\":\"old-secret\"}",
            oldRecorder::onStage,
            oldRecorder::onStreamData,
            oldRecorder::callback,
        )
        assertTrue(permissionEntered.await(5, TimeUnit.SECONDS))

        assertTrue(t.revokeWrites(1, 1_000))
        val oldResult = oldRecorder.awaitOne(3_000)
        assertEquals(211L, oldResult.id)
        assertError(oldResult.json, "interrupted")
        assertFalse(oldResult.json.contains("old-secret"))
        assertEquals(listOf("pre_write"), oldRecorder.stageAll().map { it.stage })
        assertTrue(oldRecorder.stageAll().all { it.id == 211L })
        assertTrue(oldConnection.outputBytes.isEmpty())

        val newRecorder = Recorder()
        t.send(212, 2, 2, endpoint, "{}", newRecorder::onStage, newRecorder::onStreamData, newRecorder::callback)
        val newResult = newRecorder.awaitOne(3_000)
        assertEquals(212L, newResult.id)
        assertEquals("{\"new\":true}", okBody(newResult.json))
        assertEquals(listOf("written", "response"), newRecorder.stageAll().map { it.stage })

        permissionGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldRecorder.count())
        assertEquals(1, oldConnection.outputClosed.get())
    }

    @Test
    fun revokeDuringAuthorizedWriteTimesOutUntilWriteEnds() {
        val writeGate = CountDownLatch(1)
        val writeEntered = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            body = "{\"ok\":true}".toByteArray(),
            writeGate = writeGate,
            writeEntered = writeEntered,
            closeEntered = closeEntered,
        )
        val t = newTransport(opener = { connection }, totalTimeoutMs = 5_000)
        val recorder = Recorder()
        t.send(
            221,
            1,
            1,
            endpoint,
            "{\"model\":\"old-write\"}",
            recorder::onStage,
            recorder::onStreamData,
            recorder::callback,
        )
        assertTrue(writeEntered.await(5, TimeUnit.SECONDS))

        val started = System.nanoTime()
        assertFalse(t.revokeWrites(1, 200))
        val revokeElapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("revoke returned too early: $revokeElapsedMs ms", revokeElapsedMs >= 100)
        assertEquals(0, recorder.count())

        writeGate.countDown()
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))
        val result = recorder.awaitOne(3_000)
        assertEquals(221L, result.id)
        assertError(result.json, "interrupted")
        assertFalse(result.json.contains("old-write"))
        assertEquals(listOf("written"), recorder.stageAll().map { it.stage })
        assertEquals("{\"model\":\"old-write\"}", connection.outputBytes.toString(Charsets.UTF_8))
        assertTrue(t.revokeWrites(1, 1_000))
        assertEquals(1, recorder.count())
    }

    @Test
    fun revokeDisconnectsAuthorizedWriteAndWaitsForAbandon() {
        val writeGate = CountDownLatch(1)
        val writeEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            writeGate = writeGate,
            releaseWriteGateOnDisconnect = true,
            writeFailsAfterGate = true,
            writeEntered = writeEntered,
        )
        val t = newTransport(opener = { connection }, totalTimeoutMs = 5_000)
        val recorder = Recorder()
        t.send(231, 1, 1, endpoint, "{}", recorder::onStage, recorder::onStreamData, recorder::callback)
        assertTrue(writeEntered.await(5, TimeUnit.SECONDS))

        assertTrue(t.revokeWrites(1, 1_000))
        val result = recorder.awaitOne(3_000)
        assertEquals(231L, result.id)
        assertError(result.json, "interrupted")
        assertTrue(recorder.stageAll().isEmpty())
        assertTrue(connection.outputBytes.isEmpty())
        assertEquals(1, recorder.count())
        assertTrue(connection.disconnectCount.get() >= 1)
        assertTrue(t.revokeWrites(1, 1_000))
    }

    @Test
    fun timeoutWhileAcquiringOutputStreamAndRevokeBlocksOldWrite() {
        val outputGate = CountDownLatch(1)
        val outputEntered = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            outputStreamGate = outputGate,
            outputStreamEntered = outputEntered,
            closeEntered = oldCloseEntered,
        )
        val newConnection = FakeConnection(URL(endpoint), body = "{\"new\":true}".toByteArray())
        val connections = listOf(oldConnection, newConnection).iterator()
        val t = newTransport(opener = { connections.next() }, totalTimeoutMs = 1_000)
        val oldRecorder = Recorder()
        t.send(
            241,
            1,
            1,
            endpoint,
            "{\"model\":\"old-secret\"}",
            oldRecorder::onStage,
            oldRecorder::onStreamData,
            oldRecorder::callback,
        )
        assertTrue(outputEntered.await(5, TimeUnit.SECONDS))

        val timeoutResult = oldRecorder.awaitOne(3_000)
        assertEquals(241L, timeoutResult.id)
        assertError(timeoutResult.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())

        assertTrue(t.revokeWrites(1, 1_000))
        val newRecorder = Recorder()
        t.send(242, 2, 2, endpoint, "{}", newRecorder::onStage, newRecorder::onStreamData, newRecorder::callback)
        val newResult = newRecorder.awaitOne(3_000)
        assertEquals(242L, newResult.id)
        assertEquals("{\"new\":true}", okBody(newResult.json))

        outputGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
        assertEquals(1, oldConnection.outputClosed.get())
    }

    @Test
    fun timeoutAfterOutputStreamBeforePermissionAndRevokeBlocksOldWrite() {
        val permissionEntered = CountDownLatch(1)
        val permissionGate = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint), closeEntered = oldCloseEntered)
        val newConnection = FakeConnection(URL(endpoint), body = "{\"new\":true}".toByteArray())
        val connections = listOf(oldConnection, newConnection).iterator()
        val t = newTransport(
            opener = { connections.next() },
            totalTimeoutMs = 1_000,
            beforeWriteAuthorization = { id ->
                if (id == 251L) {
                    permissionEntered.countDown()
                    permissionGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.send(
            251,
            1,
            1,
            endpoint,
            "{\"model\":\"old-secret\"}",
            oldRecorder::onStage,
            oldRecorder::onStreamData,
            oldRecorder::callback,
        )
        assertTrue(permissionEntered.await(5, TimeUnit.SECONDS))

        val timeoutResult = oldRecorder.awaitOne(3_000)
        assertEquals(251L, timeoutResult.id)
        assertError(timeoutResult.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())

        assertTrue(t.revokeWrites(1, 1_000))
        val newRecorder = Recorder()
        t.send(252, 2, 2, endpoint, "{}", newRecorder::onStage, newRecorder::onStreamData, newRecorder::callback)
        val newResult = newRecorder.awaitOne(3_000)
        assertEquals(252L, newResult.id)
        assertEquals("{\"new\":true}", okBody(newResult.json))

        permissionGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
    }

    @Test
    fun revokeDuringStreamingResponseDoesNotWaitForServer() {
        val responseGate = CountDownLatch(1)
        val inputEntered = CountDownLatch(1)
        val connection = FakeConnection(
            URL(endpoint),
            body = "data: x\n\ndata: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
            responseGate = responseGate,
            inputEntered = inputEntered,
        )
        val t = newTransport(opener = { connection }, streamTotalTimeoutMs = 5_000)
        val recorder = Recorder()
        t.send(
            271,
            1,
            1,
            endpoint,
            "{\"stream\":true}",
            recorder::onStage,
            recorder::onStreamData,
            recorder::callback,
        )
        assertTrue(inputEntered.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("written", "response"), recorder.stageAll().map { it.stage })

        val started = System.nanoTime()
        assertTrue(t.revokeWrites(1, 1_000))
        val revokeElapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("revoke waited for response: $revokeElapsedMs ms", revokeElapsedMs < 500)
        val result = recorder.awaitOne(3_000)
        assertEquals(271L, result.id)
        assertError(result.json, "interrupted")
        assertEquals(listOf("written", "response"), recorder.stageAll().map { it.stage })
        assertEquals(0, recorder.dataCount())

        responseGate.countDown()
        Thread.sleep(100)
        assertEquals(1, recorder.count())
        assertEquals(0, recorder.dataCount())
    }

    @Test
    fun staleAttemptDoesNotReleaseNewSlotOrAffectNewGeneration() {
        val outputGate = CountDownLatch(1)
        val outputEntered = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            outputStreamGate = outputGate,
            outputStreamEntered = outputEntered,
            closeEntered = oldCloseEntered,
        )
        val responseGate = CountDownLatch(1)
        val inputEntered = CountDownLatch(1)
        val newConnection = FakeConnection(
            URL(endpoint),
            body = "data: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
            responseGate = responseGate,
            inputEntered = inputEntered,
        )
        val opens = AtomicInteger()
        val connections = listOf(oldConnection, newConnection).iterator()
        val t = newTransport(
            opener = {
                opens.incrementAndGet()
                connections.next()
            },
            totalTimeoutMs = 300,
            streamTotalTimeoutMs = 5_000,
        )
        val oldRecorder = Recorder()
        t.send(261, 1, 1, endpoint, "{}", oldRecorder::onStage, oldRecorder::onStreamData, oldRecorder::callback)
        assertTrue(outputEntered.await(5, TimeUnit.SECONDS))
        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertError(oldTimeout.json, "timeout")

        val newRecorder = Recorder()
        t.send(
            262,
            2,
            2,
            endpoint,
            "{\"stream\":true}",
            newRecorder::onStage,
            newRecorder::onStreamData,
            newRecorder::callback,
        )
        assertTrue(inputEntered.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("written", "response"), newRecorder.stageAll().map { it.stage })

        assertTrue(t.revokeWrites(1, 1_000))
        outputGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)

        val busyRecorder = Recorder()
        t.send(263, 3, 2, endpoint, "{}", busyRecorder::onStage, busyRecorder::onStreamData, busyRecorder::callback)
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(263L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
        assertEquals(2, opens.get())

        responseGate.countDown()
        val newResult = newRecorder.awaitOne(3_000)
        assertEquals(262L, newResult.id)
        assertOkWithoutBody(newResult.json)
        assertEquals(1, oldRecorder.count())
        assertEquals(listOf("written", "response"), newRecorder.stageAll().map { it.stage })
        assertTrue(oldConnection.outputBytes.isEmpty())
    }

    @Test
    fun roleScopedRevokeDoesNotInterruptOtherRoleInFlight() {
        val responseGate = CountDownLatch(1)
        val inputEntered = CountDownLatch(1)
        val activeConnection = FakeConnection(
            URL(endpoint),
            body = "data: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
            responseGate = responseGate,
            inputEntered = inputEntered,
        )
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) activeConnection else FakeConnection(url)
            },
            streamTotalTimeoutMs = 5_000,
        )
        val activeRecorder = Recorder()
        t.sendLocked(
            301,
            roleId = 10,
            clearGeneration = 4,
            requestBody = "{\"stream\":true}",
            onStage = activeRecorder::onStage,
            onStreamData = activeRecorder::onStreamData,
            callback = activeRecorder::callback,
        )
        assertTrue(inputEntered.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("written", "response"), activeRecorder.stageAll().map { it.stage })

        val started = System.nanoTime()
        assertTrue(t.revokeWrites(4, setOf(20L), 1_000))
        val revokeElapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("revoke for another role waited: $revokeElapsedMs ms", revokeElapsedMs < 500)
        assertEquals(0, activeRecorder.count())

        responseGate.countDown()
        val activeResult = activeRecorder.awaitOne(3_000)
        assertEquals(301L, activeResult.id)
        assertOkWithoutBody(activeResult.json)
        assertEquals(listOf("[DONE]"), activeRecorder.dataAll().map { it.data })

        val sameRole = Recorder()
        t.sendLocked(302, roleId = 10, clearGeneration = 4, callback = sameRole::callback)
        assertEquals("{\"choices\":[]}", okBody(sameRole.awaitOne().json))

        val oldOther = Recorder()
        t.sendLocked(
            303,
            roleId = 20,
            clearGeneration = 4,
            onStage = oldOther::onStage,
            onStreamData = oldOther::onStreamData,
            callback = oldOther::callback,
        )
        val rejected = oldOther.awaitOne()
        assertEquals(303L, rejected.id)
        assertError(rejected.json, "interrupted")
        assertEquals(listOf("pre_write"), oldOther.stageAll().map { it.stage })

        val newerOther = Recorder()
        t.sendLocked(304, roleId = 20, clearGeneration = 5, callback = newerOther::callback)
        assertEquals("{\"choices\":[]}", okBody(newerOther.awaitOne().json))
        assertEquals(3, opens.get())
    }

    @Test
    fun revokeOnlyInterruptsListedRoleAtPreWritePermission() {
        val permissionEntered = CountDownLatch(1)
        val permissionGate = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint), closeEntered = oldCloseEntered)
        val t = newTransport(
            opener = { oldConnection },
            beforeWriteAuthorization = { id ->
                if (id == 311L) {
                    permissionEntered.countDown()
                    permissionGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            311,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-secret\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(permissionEntered.await(5, TimeUnit.SECONDS))

        assertTrue(t.revokeWrites(1, setOf(20L), 1_000))
        assertEquals(0, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
        assertTrue(oldConnection.outputBytes.isEmpty())

        assertTrue(t.revokeWrites(1, setOf(10L), 1_000))
        val oldResult = oldRecorder.awaitOne(3_000)
        assertEquals(311L, oldResult.id)
        assertError(oldResult.json, "interrupted")
        assertFalse(oldResult.json.contains("old-secret"))
        assertEquals(listOf("pre_write"), oldRecorder.stageAll().map { it.stage })
        assertTrue(oldConnection.outputBytes.isEmpty())

        permissionGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(listOf("pre_write"), oldRecorder.stageAll().map { it.stage })
        assertEquals(1, oldRecorder.count())
        assertEquals(1, oldConnection.outputClosed.get())
    }

    @Test
    fun revokeTimeoutForRoleRetriesIdempotentlyWithoutTouchingOtherRoles() {
        val writeGate = CountDownLatch(1)
        val writeEntered = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val blocked = FakeConnection(
            URL(endpoint),
            body = "{\"ok\":true}".toByteArray(),
            writeGate = writeGate,
            writeEntered = writeEntered,
            closeEntered = closeEntered,
        )
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) blocked else FakeConnection(url)
            },
            totalTimeoutMs = 5_000,
        )
        val recorder = Recorder()
        t.sendLocked(
            321,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-write\"}",
            onStage = recorder::onStage,
            onStreamData = recorder::onStreamData,
            callback = recorder::callback,
        )
        assertTrue(writeEntered.await(5, TimeUnit.SECONDS))

        val started = System.nanoTime()
        assertFalse(t.revokeWrites(1, setOf(10L), 200))
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("revoke returned too early: $elapsedMs ms", elapsedMs >= 100)

        val otherStarted = System.nanoTime()
        assertTrue(t.revokeWrites(1, setOf(20L), 1_000))
        val otherElapsedMs = (System.nanoTime() - otherStarted) / 1_000_000
        assertTrue("revoke for another role waited: $otherElapsedMs ms", otherElapsedMs < 500)
        assertEquals(0, recorder.count())
        assertFalse(t.revokeWrites(1, setOf(10L), 0))

        writeGate.countDown()
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))
        val result = recorder.awaitOne(3_000)
        assertEquals(321L, result.id)
        assertError(result.json, "interrupted")
        assertFalse(result.json.contains("old-write"))
        assertEquals(listOf("written"), recorder.stageAll().map { it.stage })
        assertEquals("{\"model\":\"old-write\"}", blocked.outputBytes.toString(Charsets.UTF_8))
        assertTrue(t.revokeWrites(1, setOf(10L), 1_000))
        assertTrue(t.revokeWrites(1, setOf(10L), 1_000))
        assertEquals(1, recorder.count())

        val revokedOther = Recorder()
        t.sendLocked(
            322,
            roleId = 20,
            clearGeneration = 1,
            onStage = revokedOther::onStage,
            onStreamData = revokedOther::onStreamData,
            callback = revokedOther::callback,
        )
        val rejected = revokedOther.awaitOne()
        assertEquals(322L, rejected.id)
        assertError(rejected.json, "interrupted")
        assertEquals(listOf("pre_write"), revokedOther.stageAll().map { it.stage })

        val freshSameRole = Recorder()
        t.sendLocked(323, roleId = 10, clearGeneration = 2, callback = freshSameRole::callback)
        assertEquals("{\"choices\":[]}", okBody(freshSameRole.awaitOne().json))
        val freshOther = Recorder()
        t.sendLocked(324, roleId = 20, clearGeneration = 2, callback = freshOther::callback)
        assertEquals("{\"choices\":[]}", okBody(freshOther.awaitOne().json))
        assertEquals(3, opens.get())
    }

    @Test
    fun revokedGenerationIsScopedToListedRolesAndGeneration() {
        val opens = AtomicInteger()
        val t = newTransport(opener = { url ->
            opens.incrementAndGet()
            FakeConnection(url)
        })
        assertTrue(t.revokeWrites(3, setOf(10L, 30L), 100))

        for ((id, role, generation) in listOf(
            Triple(401L, 10L, 3L),
            Triple(402L, 30L, 3L),
            Triple(403L, 10L, 2L),
        )) {
            val recorder = Recorder()
            t.sendLocked(
                id,
                roleId = role,
                clearGeneration = generation,
                onStage = recorder::onStage,
                onStreamData = recorder::onStreamData,
                callback = recorder::callback,
            )
            val result = recorder.awaitOne()
            assertEquals(id, result.id)
            assertError(result.json, "interrupted")
            assertEquals(listOf("pre_write"), recorder.stageAll().map { it.stage })
        }
        assertEquals(0, opens.get())

        for ((id, role, generation) in listOf(
            Triple(404L, 20L, 3L),
            Triple(405L, 10L, 4L),
            Triple(406L, 30L, 4L),
            Triple(407L, 20L, 1L),
        )) {
            val recorder = Recorder()
            t.sendLocked(id, roleId = role, clearGeneration = generation, callback = recorder::callback)
            assertEquals("{\"choices\":[]}", okBody(recorder.awaitOne().json))
        }
        assertEquals(4, opens.get())
    }

    @Test
    fun serviceReferenceMismatchFailsPreWriteWithConfig() {
        val locked = ChatServiceSnapshot(
            id = 7,
            baseUrl = TEST_BASE_URL,
            source = TEST_SOURCE,
            apiKey = TEST_API_KEY,
            credentialVersion = 3,
        )
        val cases: List<Pair<String, ChatServiceSnapshot?>> = listOf(
            "missing service" to null,
            "credential version" to locked.copy(credentialVersion = 4),
            "address" to locked.copy(baseUrl = "https://api.example.com/v2"),
            "source" to locked.copy(source = "https://other.example.com"),
            "invalid base url" to locked.copy(
                baseUrl = "http://api.example.com/v1",
                source = "http://api.example.com",
            ),
            "service id" to locked.copy(id = 8),
            "blank key" to locked.copy(apiKey = ""),
        )
        for ((name, snapshot) in cases) {
            var opened = 0
            val t = newTransport(
                snapshot = { serviceId ->
                    if (serviceId != 7L) error("unexpected service lookup: $serviceId")
                    snapshot
                },
                opener = {
                    opened++
                    error("must not open")
                },
            )
            try {
                val recorder = Recorder()
                t.sendLocked(
                    411,
                    roleId = 10,
                    serviceId = 7,
                    credentialVersion = 3,
                    requestBody = "{\"model\":\"SECRET-CONFIG-BODY\"}",
                    onStage = recorder::onStage,
                    onStreamData = recorder::onStreamData,
                    callback = recorder::callback,
                )
                val result = recorder.awaitOne()
                assertEquals(name, 411L, result.id)
                assertError(result.json, "config")
                assertFalse(name, result.json.contains("SECRET-CONFIG-BODY"))
                assertFalse(name, result.json.contains(TEST_API_KEY))
                assertEquals(name, listOf("pre_write"), recorder.stageAll().map { it.stage })
                assertEquals(name, 0, opened)
            } finally {
                t.close()
            }
        }
    }

    @Test
    fun writeValidationUsesLockedServiceSnapshotWithoutSelectionReRead() {
        val requested = CopyOnWriteArrayList<Long>()
        val urls = CopyOnWriteArrayList<String>()
        val connections = CopyOnWriteArrayList<FakeConnection>()
        var locked = ChatServiceSnapshot(
            id = 7,
            baseUrl = "https://api.other.com/v1",
            source = "https://api.other.com",
            apiKey = "sk-seven",
            credentialVersion = 3,
        )
        val lockedEndpoint = "https://api.other.com/v1/chat/completions"
        val t = newTransport(
            snapshot = { serviceId ->
                requested += serviceId
                if (serviceId != 7L) error("unexpected service lookup: $serviceId")
                locked
            },
            opener = { url ->
                urls += url.toString()
                FakeConnection(url, body = "{\"ok\":true}".toByteArray()).also { connections += it }
            },
        )
        val first = Recorder()
        t.sendLocked(
            421,
            roleId = 10,
            serviceId = 7,
            credentialVersion = 3,
            endpointUrl = lockedEndpoint,
            callback = first::callback,
        )
        assertEquals("{\"ok\":true}", okBody(first.awaitOne().json))
        assertEquals(listOf(7L), requested.toList())
        assertEquals(listOf(lockedEndpoint), urls.toList())
        assertEquals("Bearer sk-seven", connections[0].header("Authorization"))

        // 其他角色与选中服务不参与写前校验；凭据版本变化后旧锁定值拒发。
        locked = locked.copy(credentialVersion = 4)
        val stale = Recorder()
        t.sendLocked(
            422,
            roleId = 11,
            serviceId = 7,
            credentialVersion = 3,
            endpointUrl = lockedEndpoint,
            onStage = stale::onStage,
            onStreamData = stale::onStreamData,
            callback = stale::callback,
        )
        assertError(stale.awaitOne().json, "config")
        assertEquals(listOf("pre_write"), stale.stageAll().map { it.stage })
        assertEquals(1, urls.size)

        val fresh = Recorder()
        t.sendLocked(
            423,
            roleId = 11,
            serviceId = 7,
            credentialVersion = 4,
            endpointUrl = lockedEndpoint,
            callback = fresh::callback,
        )
        assertEquals("{\"ok\":true}", okBody(fresh.awaitOne().json))
        assertEquals(2, urls.size)

        // 同源但地址变化后，旧锁定端点仍拒发。
        locked = locked.copy(baseUrl = "https://api.other.com/v2")
        val moved = Recorder()
        t.sendLocked(
            424,
            roleId = 11,
            serviceId = 7,
            credentialVersion = 4,
            endpointUrl = lockedEndpoint,
            onStage = moved::onStage,
            onStreamData = moved::onStreamData,
            callback = moved::callback,
        )
        assertError(moved.awaitOne().json, "config")
        assertEquals(listOf("pre_write"), moved.stageAll().map { it.stage })
        assertEquals(2, urls.size)
        assertTrue(requested.all { it == 7L })
        assertEquals(4, requested.size)
    }

    @Test
    fun crossRoleTimedOutAttemptCannotReleaseOrRevokeNewRoleSlot() {
        val outputGate = CountDownLatch(1)
        val outputEntered = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            outputStreamGate = outputGate,
            outputStreamEntered = outputEntered,
            closeEntered = oldCloseEntered,
        )
        val responseGate = CountDownLatch(1)
        val inputEntered = CountDownLatch(1)
        val newConnection = FakeConnection(
            URL(endpoint),
            body = "data: [DONE]\n\n".toByteArray(),
            contentType = "text/event-stream",
            responseGate = responseGate,
            inputEntered = inputEntered,
        )
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                when (opens.incrementAndGet()) {
                    1 -> oldConnection
                    2 -> newConnection
                    else -> FakeConnection(url)
                }
            },
            totalTimeoutMs = 300,
            streamTotalTimeoutMs = 5_000,
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            601,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-secret\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(outputEntered.await(5, TimeUnit.SECONDS))
        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertEquals(601L, oldTimeout.id)
        assertError(oldTimeout.json, "timeout")

        val newRecorder = Recorder()
        t.sendLocked(
            602,
            roleId = 20,
            clearGeneration = 1,
            requestBody = "{\"stream\":true}",
            onStage = newRecorder::onStage,
            onStreamData = newRecorder::onStreamData,
            callback = newRecorder::callback,
        )
        assertTrue(inputEntered.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("written", "response"), newRecorder.stageAll().map { it.stage })

        assertTrue(t.revokeWrites(1, setOf(10L), 1_000))
        assertEquals(0, newRecorder.count())

        val busyRecorder = Recorder()
        t.sendLocked(
            603,
            roleId = 10,
            clearGeneration = 2,
            onStage = busyRecorder::onStage,
            onStreamData = busyRecorder::onStreamData,
            callback = busyRecorder::callback,
        )
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(603L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
        assertEquals(2, opens.get())

        outputGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldConnection.outputClosed.get())
        assertEquals(1, oldRecorder.count())

        responseGate.countDown()
        val newResult = newRecorder.awaitOne(3_000)
        assertEquals(602L, newResult.id)
        assertOkWithoutBody(newResult.json)
        assertEquals(listOf("[DONE]"), newRecorder.dataAll().map { it.data })

        val fresh = Recorder()
        t.sendLocked(604, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(3, opens.get())
        assertEquals(1, oldRecorder.count())
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
    }

    @Test
    fun timeoutAfterWriteAuthorizationAbandonsWriteBeforeBytes() {
        val authorizedEntered = CountDownLatch(1)
        val authorizedGate = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint), closeEntered = oldCloseEntered)
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) oldConnection else FakeConnection(url)
            },
            totalTimeoutMs = 300,
            afterWriteAuthorization = { id ->
                if (id == 801L) {
                    authorizedEntered.countDown()
                    authorizedGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            801,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-secret\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(authorizedEntered.await(5, TimeUnit.SECONDS))

        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertEquals(801L, oldTimeout.id)
        assertError(oldTimeout.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())
        assertTrue(oldConnection.outputBytes.isEmpty())

        val busyRecorder = Recorder()
        t.sendLocked(
            802,
            roleId = 10,
            clearGeneration = 2,
            onStage = busyRecorder::onStage,
            onStreamData = busyRecorder::onStreamData,
            callback = busyRecorder::callback,
        )
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(802L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
        assertEquals(1, opens.get())

        authorizedGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(100)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldConnection.outputClosed.get())
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())

        val fresh = Recorder()
        t.sendLocked(803, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(2, opens.get())
    }

    @Test
    fun revokeAfterWriteAuthorizationAbandonsWriteBeforeBytes() {
        val authorizedEntered = CountDownLatch(1)
        val authorizedGate = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint))
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) oldConnection else FakeConnection(url)
            },
            totalTimeoutMs = 5_000,
            afterWriteAuthorization = { id ->
                if (id == 811L) {
                    authorizedEntered.countDown()
                    authorizedGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            811,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-secret\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(authorizedEntered.await(5, TimeUnit.SECONDS))

        val started = System.nanoTime()
        assertFalse(t.revokeWrites(1, setOf(10L), 200))
        val elapsedMs = (System.nanoTime() - started) / 1_000_000
        assertTrue("revoke returned too early: $elapsedMs ms", elapsedMs >= 100)

        val busyRecorder = Recorder()
        t.sendLocked(
            812,
            roleId = 10,
            clearGeneration = 2,
            onStage = busyRecorder::onStage,
            onStreamData = busyRecorder::onStreamData,
            callback = busyRecorder::callback,
        )
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(812L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
        assertEquals(1, opens.get())

        authorizedGate.countDown()
        val oldResult = oldRecorder.awaitOne(3_000)
        assertEquals(811L, oldResult.id)
        assertError(oldResult.json, "interrupted")
        assertFalse(oldResult.json.contains("old-secret"))
        assertEquals(listOf("pre_write"), oldRecorder.stageAll().map { it.stage })
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldConnection.outputClosed.get())
        assertTrue(t.revokeWrites(1, setOf(10L), 1_000))
        assertEquals(1, oldRecorder.count())

        val fresh = Recorder()
        t.sendLocked(813, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(2, opens.get())
    }

    @Test
    fun timeoutDuringAuthorizedWriteKeepsSlotUntilWriteEnds() {
        val writeGate = CountDownLatch(1)
        val writeEntered = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            body = "{\"ok\":true}".toByteArray(),
            writeGate = writeGate,
            writeEntered = writeEntered,
            closeEntered = closeEntered,
        )
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) oldConnection else FakeConnection(url)
            },
            totalTimeoutMs = 300,
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            821,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-write\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(writeEntered.await(5, TimeUnit.SECONDS))

        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertEquals(821L, oldTimeout.id)
        assertError(oldTimeout.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())

        // 别的角色撤销不等待也不释放已超时但仍在写的槽。
        assertTrue(t.revokeWrites(1, setOf(20L), 1_000))

        val busyRecorder = Recorder()
        t.sendLocked(
            822,
            roleId = 10,
            clearGeneration = 2,
            onStage = busyRecorder::onStage,
            onStreamData = busyRecorder::onStreamData,
            callback = busyRecorder::callback,
        )
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(822L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(listOf("pre_write"), busyRecorder.stageAll().map { it.stage })
        assertEquals(1, opens.get())
        assertEquals(1, oldRecorder.count())

        writeGate.countDown()
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(100)
        val fresh = Recorder()
        t.sendLocked(823, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(2, opens.get())
        assertEquals("{\"model\":\"old-write\"}", oldConnection.outputBytes.toString(Charsets.UTF_8))
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
    }

    @Test
    fun timeoutDuringAuthorizedCloseKeepsSlotUntilCloseEnds() {
        val closeGate = CountDownLatch(1)
        val closeEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(
            URL(endpoint),
            body = "{\"ok\":true}".toByteArray(),
            closeGate = closeGate,
            closeEntered = closeEntered,
        )
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) oldConnection else FakeConnection(url)
            },
            totalTimeoutMs = 300,
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            831,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(closeEntered.await(5, TimeUnit.SECONDS))

        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertEquals(831L, oldTimeout.id)
        assertError(oldTimeout.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())

        val busyRecorder = Recorder()
        t.sendLocked(
            832,
            roleId = 10,
            clearGeneration = 2,
            onStage = busyRecorder::onStage,
            onStreamData = busyRecorder::onStreamData,
            callback = busyRecorder::callback,
        )
        val busy = busyRecorder.awaitOne(3_000)
        assertEquals(832L, busy.id)
        assertError(busy.json, "busy")
        assertEquals(1, opens.get())

        closeGate.countDown()
        Thread.sleep(100)
        val fresh = Recorder()
        t.sendLocked(833, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(2, opens.get())
        assertEquals("{}", oldConnection.outputBytes.toString(Charsets.UTF_8))
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
    }

    @Test
    fun timeoutBeforeWritePermissionReleasesSlotAndBlocksOldWrite() {
        val permissionEntered = CountDownLatch(1)
        val permissionGate = CountDownLatch(1)
        val oldCloseEntered = CountDownLatch(1)
        val oldConnection = FakeConnection(URL(endpoint), closeEntered = oldCloseEntered)
        val opens = AtomicInteger()
        val t = newTransport(
            opener = { url ->
                if (opens.incrementAndGet() == 1) oldConnection else FakeConnection(url)
            },
            totalTimeoutMs = 300,
            beforeWriteAuthorization = { id ->
                if (id == 841L) {
                    permissionEntered.countDown()
                    permissionGate.await()
                }
            },
        )
        val oldRecorder = Recorder()
        t.sendLocked(
            841,
            roleId = 10,
            clearGeneration = 1,
            requestBody = "{\"model\":\"old-secret\"}",
            onStage = oldRecorder::onStage,
            onStreamData = oldRecorder::onStreamData,
            callback = oldRecorder::callback,
        )
        assertTrue(permissionEntered.await(5, TimeUnit.SECONDS))

        val oldTimeout = oldRecorder.awaitOne(3_000)
        assertEquals(841L, oldTimeout.id)
        assertError(oldTimeout.json, "timeout")
        assertTrue(oldRecorder.stageAll().isEmpty())

        // 未获写许可的旧线程不占槽，新请求可直接开始。
        val fresh = Recorder()
        t.sendLocked(842, roleId = 10, clearGeneration = 2, callback = fresh::callback)
        assertEquals("{\"choices\":[]}", okBody(fresh.awaitOne().json))
        assertEquals(2, opens.get())

        permissionGate.countDown()
        assertTrue(oldCloseEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        assertTrue(oldConnection.outputBytes.isEmpty())
        assertEquals(1, oldConnection.outputClosed.get())
        assertEquals(1, oldRecorder.count())
        assertTrue(oldRecorder.stageAll().isEmpty())
    }

    @Test
    fun roleIdsCsvParsesDecimalSetsAndRejectsInvalidInput() {
        assertNull(parseRoleIdsCsv(null))
        assertEquals(setOf(0L), parseRoleIdsCsv("0"))
        assertEquals(setOf(1L, 2L, 10L), parseRoleIdsCsv("1,2,10"))
        assertEquals(setOf(3L), parseRoleIdsCsv("3,3"))
        assertEquals(setOf(0L, Long.MAX_VALUE), parseRoleIdsCsv("0,${Long.MAX_VALUE}"))
        val invalid = listOf(
            "", ",", "1,", ",1", "1,,2", " 1", "1 ", "1, 2", "x", "1,a",
            "-1", "+1", "1.0", "9223372036854775808", "18446744073709551615",
        )
        for (csv in invalid) {
            assertNull("expected invalid CSV: $csv", parseRoleIdsCsv(csv))
        }
    }
}

// 既有 52 项测试以默认角色/服务/凭据版本调用新签名，保持原断言不变。
private const val TEST_ROLE_ID = 0L
private const val TEST_SERVICE_ID = 1L
private const val TEST_CREDENTIAL_VERSION = 1L
private const val TEST_ENDPOINT = "https://api.example.com/v1/chat/completions"
private const val TEST_BASE_URL = "https://api.example.com/v1"
private const val TEST_SOURCE = "https://api.example.com"
private const val TEST_API_KEY = "sk-test-secret-123"

private fun ChatTransport.sendLocked(
    requestId: Long,
    roleId: Long,
    clearGeneration: Long = CHAT_DEFAULT_CLEAR_GENERATION,
    serviceId: Long = TEST_SERVICE_ID,
    credentialVersion: Long = TEST_CREDENTIAL_VERSION,
    endpointUrl: String = TEST_ENDPOINT,
    requestBody: String = "{}",
    onStage: (Long, String) -> Unit = { _, _ -> },
    onStreamData: (Long, String) -> Unit = { _, _ -> },
    callback: (Long, String) -> Unit,
) {
    send(
        requestId,
        requestId,
        clearGeneration,
        roleId,
        serviceId,
        credentialVersion,
        endpointUrl,
        requestBody,
        onStage,
        onStreamData,
        callback,
    )
}

private fun ChatTransport.send(
    attemptId: Long,
    endpointUrl: String,
    requestBody: String,
    callback: (Long, String) -> Unit,
) {
    send(
        attemptId,
        attemptId,
        CHAT_DEFAULT_CLEAR_GENERATION,
        TEST_ROLE_ID,
        TEST_SERVICE_ID,
        TEST_CREDENTIAL_VERSION,
        endpointUrl,
        requestBody,
        { _, _ -> },
        { _, _ -> },
        callback,
    )
}

private fun ChatTransport.send(
    attemptId: Long,
    endpointUrl: String,
    requestBody: String,
    onStreamData: (Long, String) -> Unit,
    callback: (Long, String) -> Unit,
) {
    send(
        attemptId,
        attemptId,
        CHAT_DEFAULT_CLEAR_GENERATION,
        TEST_ROLE_ID,
        TEST_SERVICE_ID,
        TEST_CREDENTIAL_VERSION,
        endpointUrl,
        requestBody,
        { _, _ -> },
        onStreamData,
        callback,
    )
}

private fun ChatTransport.send(
    requestId: Long,
    attemptId: Long,
    endpointUrl: String,
    requestBody: String,
    onStage: (Long, String) -> Unit,
    onStreamData: (Long, String) -> Unit,
    callback: (Long, String) -> Unit,
) {
    send(
        requestId,
        attemptId,
        CHAT_DEFAULT_CLEAR_GENERATION,
        TEST_ROLE_ID,
        TEST_SERVICE_ID,
        TEST_CREDENTIAL_VERSION,
        endpointUrl,
        requestBody,
        onStage,
        onStreamData,
        callback,
    )
}

private fun ChatTransport.send(
    requestId: Long,
    attemptId: Long,
    clearGeneration: Long,
    endpointUrl: String,
    requestBody: String,
    onStage: (Long, String) -> Unit,
    onStreamData: (Long, String) -> Unit,
    callback: (Long, String) -> Unit,
) {
    send(
        requestId,
        attemptId,
        clearGeneration,
        TEST_ROLE_ID,
        TEST_SERVICE_ID,
        TEST_CREDENTIAL_VERSION,
        endpointUrl,
        requestBody,
        onStage,
        onStreamData,
        callback,
    )
}

private fun ChatTransport.revokeWrites(upToGeneration: Long, timeoutMs: Long): Boolean =
    revokeWrites(upToGeneration, setOf(TEST_ROLE_ID), timeoutMs)

private data class Callback(val id: Long, val json: String, val thread: String)

private data class StreamData(val id: Long, val data: String, val thread: String)

private data class StageEvent(val id: Long, val stage: String, val thread: String)

private class Recorder {
    private val queue = LinkedBlockingQueue<Callback>()
    private val all = CopyOnWriteArrayList<Callback>()
    private val streamData = CopyOnWriteArrayList<StreamData>()
    private val stageEvents = CopyOnWriteArrayList<StageEvent>()
    private val order = CopyOnWriteArrayList<String>()

    fun callback(id: Long, json: String) {
        val item = Callback(id, json, Thread.currentThread().name)
        order += "result:$id"
        all += item
        queue += item
    }

    fun onStreamData(id: Long, data: String) {
        streamData += StreamData(id, data, Thread.currentThread().name)
        order += "data:$id:${data.length}"
    }

    fun onStage(id: Long, stage: String) {
        stageEvents += StageEvent(id, stage, Thread.currentThread().name)
        order += "stage:$id:$stage"
    }

    fun awaitOne(timeoutMs: Long = 5_000): Callback {
        val item = queue.poll(timeoutMs, TimeUnit.MILLISECONDS)
        assertNotNull("callback timeout", item)
        return item!!
    }

    fun count(): Int = all.size

    fun all(): List<Callback> = all.toList()

    fun dataCount(): Int = streamData.size

    fun dataAll(): List<StreamData> = streamData.toList()

    fun stageAll(): List<StageEvent> = stageEvents.toList()

    fun order(): List<String> = order.toList()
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
    private val contentType: String? = null,
    private val responseDelayMs: Long = 0,
    private val inputError: Throwable? = null,
    private val failAfterBytes: Int? = null,
    private val writeGate: CountDownLatch? = null,
    private val releaseWriteGateOnDisconnect: Boolean = false,
    private val writeFailsAfterGate: Boolean = false,
    private val writeEntered: CountDownLatch? = null,
    private val closeGate: CountDownLatch? = null,
    private val releaseCloseGateOnDisconnect: Boolean = false,
    private val closeEntered: CountDownLatch? = null,
    private val writeError: Throwable? = null,
    private val closeError: Throwable? = null,
    private val outputStreamGate: CountDownLatch? = null,
    private val outputStreamEntered: CountDownLatch? = null,
) : HttpsURLConnection(url) {
    private val headers = mutableMapOf<String, String>()
    private val output = ByteArrayOutputStream()

    val disconnectCount = AtomicInteger()
    val inputStreamCalls = AtomicInteger()
    val responseCodeCalls = AtomicInteger()
    val bytesRead = AtomicInteger()
    val outputClosed = AtomicInteger()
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
        if (releaseWriteGateOnDisconnect) writeGate?.countDown()
        if (releaseCloseGateOnDisconnect) closeGate?.countDown()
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
        outputStreamEntered?.countDown()
        outputStreamGate?.await()
        return object : OutputStream() {
            private var waitedForWrite = false
            private var closed = false

            private fun waitWrite() {
                val gate = writeGate
                if (!waitedForWrite && gate != null) {
                    waitedForWrite = true
                    gate.await()
                    if (writeFailsAfterGate) throw IOException("write interrupted")
                }
            }

            override fun write(b: Int) {
                writeError?.let { throw it }
                waitWrite()
                synchronized(output) { output.write(b) }
            }

            override fun write(b: ByteArray, off: Int, len: Int) {
                writeError?.let { throw it }
                writeEntered?.countDown()
                waitWrite()
                synchronized(output) { output.write(b, off, len) }
            }

            override fun close() {
                closeError?.let { throw it }
                closeEntered?.countDown()
                val gate = closeGate
                if (!closed && gate != null) {
                    closed = true
                    gate.await()
                }
                outputClosed.incrementAndGet()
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
        if (responseDelayMs > 0) Thread.sleep(responseDelayMs)
        return status
    }

    override fun getContentLengthLong(): Long = declaredLength

    override fun getContentType(): String? = contentType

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
                inputError?.let { throw it }
                waitGate()
                if (failAfterBytes != null && position >= failAfterBytes) {
                    throw IOException("read after terminal")
                }
                if (position >= body.size) return -1
                bytesRead.incrementAndGet()
                return body[position++].toInt() and 0xFF
            }

            override fun read(b: ByteArray, off: Int, len: Int): Int {
                if (len == 0) return 0
                inputError?.let { throw it }
                waitGate()
                if (failAfterBytes != null && position >= failAfterBytes) {
                    throw IOException("read after terminal")
                }
                if (position >= body.size) return -1
                val count = minOf(len, body.size - position)
                System.arraycopy(body, position, b, off, count)
                position += count
                bytesRead.addAndGet(count)
                return count
            }
        }
    }
}

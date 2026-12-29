package com.jerry.mina.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException
import java.security.SecureRandom
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

class ChatSettingsStoreTest {
    @get:Rule
    val temp = TemporaryFolder()

    private val cipher = FakeSettingsCipher()
    private val settingsFile get() = File(temp.root, ChatSettingsStore.SETTINGS_FILE)

    private fun store(writer: (File, ByteArray) -> Unit = ::writeSettingsAtomically) =
        ChatSettingsStore(temp.root, cipher, writer)

    private fun request(baseUrl: String, model: String, apiKey: String? = null): String {
        val json = JSONObject().put("baseUrl", baseUrl).put("model", model)
        if (apiKey != null) json.put("apiKey", apiKey)
        return json.toString()
    }

    private fun streamRequest(
        baseUrl: String,
        model: String,
        streamEnabled: Any?,
        apiKey: String? = null,
    ): String {
        val json = JSONObject()
            .put("baseUrl", baseUrl)
            .put("model", model)
            .put("streamEnabled", if (streamEnabled == null) JSONObject.NULL else streamEnabled)
        if (apiKey != null) json.put("apiKey", apiKey)
        return json.toString()
    }

    private fun saveError(store: ChatSettingsStore, json: String): String {
        val result = JSONObject(store.save(json))
        assertFalse(result.getBoolean("ok"))
        return result.getString("error")
    }

    private fun assertSummary(
        store: ChatSettingsStore,
        baseUrl: String,
        model: String,
        hasKey: Boolean = true,
        streamEnabled: Boolean = true,
    ) {
        val summary = JSONObject(store.summary())
        assertEquals(setOf("state", "baseUrl", "model", "hasKey", "streamEnabled"), summary.keySet())
        assertEquals("ok", summary.getString("state"))
        assertEquals(baseUrl, summary.getString("baseUrl"))
        assertEquals(model, summary.getString("model"))
        assertEquals(hasKey, summary.getBoolean("hasKey"))
        assertEquals(streamEnabled, summary.getBoolean("streamEnabled"))
    }

    @Test
    fun missingSummaryOnlyHasStateAndFirstSaveRequiresKey() {
        val store = store()
        val missing = JSONObject(store.summary())
        assertEquals("missing", missing.getString("state"))
        assertEquals(setOf("state"), missing.keySet())

        assertEquals("key_required", saveError(store, request("https://api.example.com/v1", "m1")))
        assertEquals("missing", JSONObject(store.summary()).getString("state"))
        assertFalse(settingsFile.exists())
    }

    @Test
    fun firstSaveNormalizesFieldsAndReturnsSummary() {
        val store = store()
        val result = JSONObject(
            store.save(request("  https://API.Example.COM:443/v1/  ", "  m1  ", "  sk-secret-abc  ")),
        )
        assertTrue(result.getBoolean("ok"))
        val summary = result.getJSONObject("summary")
        assertEquals("ok", summary.getString("state"))
        assertEquals("https://api.example.com/v1", summary.getString("baseUrl"))
        assertEquals("m1", summary.getString("model"))
        assertTrue(summary.getBoolean("hasKey"))
        assertTrue(summary.getBoolean("streamEnabled"))

        assertSummary(store, "https://api.example.com/v1", "m1")
        val snapshot = store.snapshot()
        assertNotNull(snapshot)
        assertEquals("sk-secret-abc", snapshot!!.apiKey)
        assertEquals("https://api.example.com", snapshot.source)
        assertEquals(1, cipher.generations)
        assertEquals(listOf(false), cipher.requireExistingCalls)
        assertTrue(settingsFile.isFile)
        assertFalse(File(temp.root, ChatSettingsStore.SETTINGS_FILE + ".tmp").exists())
    }

    @Test
    fun summaryNeverExposesKeyAndCiphertextContainsNoPlaintext() {
        val store = store()
        val key = "sk-UNIQUE-SECRET-987654321"
        val model = "model-unique-123456"
        val baseUrl = "https://api.example.com/unique-prefix-789"
        assertTrue(JSONObject(store.save(request(baseUrl, model, key))).getBoolean("ok"))

        val summaryText = store.summary()
        assertFalse(summaryText.contains(key))
        assertFalse(summaryText.contains("987654321"))
        assertFalse(summaryText.contains("apiKey"))
        assertFalse(summaryText.contains("\"key\""))
        val summary = JSONObject(summaryText)
        assertEquals(setOf("state", "baseUrl", "model", "hasKey", "streamEnabled"), summary.keySet())
        assertEquals("ok", summary.getString("state"))
        assertTrue(summary.getBoolean("streamEnabled"))

        val fileText = String(settingsFile.readBytes(), Charsets.ISO_8859_1)
        assertFalse(fileText.contains(key))
        assertFalse(fileText.contains(model))
        assertFalse(fileText.contains("unique-prefix-789"))
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun sameSourceRetainsKeyAndSourceChangeRequiresNewKey() {
        val store = store()
        val key1 = "sk-key-one-111111"
        val key2 = "sk-key-two-222222"
        val key3 = "sk-key-three-333333"
        assertTrue(JSONObject(store.save(request("https://api.example.com/v1", "m1", key1))).getBoolean("ok"))

        // 同源只改路径和模型，API Key 留空：保留已有密钥。
        assertTrue(JSONObject(store.save(request("https://api.example.com/v2", "m2"))).getBoolean("ok"))
        assertSummary(store, "https://api.example.com/v2", "m2")
        assertEquals(key1, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)

        // 主机大小写和显式默认端口属于同一源；空白 Key 视为未填写。
        assertTrue(
            JSONObject(store.save(request("https://API.Example.COM:443/v3/", "m3", ""))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v3", "m3")
        assertEquals(key1, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)

        // 仅替换密钥：同源，新密钥覆盖旧密钥。
        assertTrue(JSONObject(store.save(request("https://api.example.com/v3", "m3", key2))).getBoolean("ok"))
        assertEquals(key2, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)

        // 换源且 Key 留空：拒绝，旧配置不变。
        assertEquals("key_required", saveError(store, request("https://api.example.com:8443/v3", "m4")))
        assertSummary(store, "https://api.example.com/v3", "m3")
        assertEquals(key2, store.snapshot()!!.apiKey)

        // 换源并填写新密钥：新源使用新密钥，旧密钥不再保留。
        assertTrue(JSONObject(store.save(request("https://api.example.com:8443/v3", "m4", key3))).getBoolean("ok"))
        assertSummary(store, "https://api.example.com:8443/v3", "m4")
        val snapshot = store.snapshot()!!
        assertEquals(key3, snapshot.apiKey)
        assertEquals("https://api.example.com:8443", snapshot.source)
        assertEquals(1, cipher.generations)
        assertEquals(listOf(false, true, true, true, true), cipher.requireExistingCalls)
    }

    @Test
    fun saveFailureKeepsOldSettings() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key1 = "sk-old-key-1111"
        val key2 = "sk-new-key-2222"
        assertTrue(JSONObject(store.save(request("https://api.example.com/v1", "m1", key1))).getBoolean("ok"))
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals("storage", saveError(store, request("https://api.example.com/v2", "m2", key2)))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals(key1, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals("storage", saveError(store, request("https://api.example.com/v2", "m2", key2)))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals(key1, store.snapshot()!!.apiKey)

        // 默认写入器在临时路径不可写时失败，旧文件保持不变。
        val defaultStore = store()
        val tempPath = File(temp.root, ChatSettingsStore.SETTINGS_FILE + ".tmp")
        assertTrue(tempPath.mkdirs())
        assertEquals("storage", saveError(defaultStore, request("https://api.example.com/v2", "m2", key2)))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(defaultStore, "https://api.example.com/v1", "m1")

        // 失败之后仍可正常保存。
        assertTrue(
            JSONObject(defaultStore.save(request("https://api.example.com/v2", "m2", key2))).getBoolean("ok"),
        )
        assertSummary(defaultStore, "https://api.example.com/v2", "m2")
        assertEquals(key2, defaultStore.snapshot()!!.apiKey)
    }

    @Test
    fun corruptHigherVersionAndUnavailableKeyAreUnreadable() {
        val store = store()
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", "sk-key-1111"))).getBoolean("ok"),
        )
        val valid = settingsFile.readBytes()

        fun assertUnreadable() {
            val summary = JSONObject(store.summary())
            assertEquals("unreadable", summary.getString("state"))
            assertEquals(setOf("state"), summary.keySet())
            assertNull(store.snapshot())
        }

        val flipped = valid.copyOf().also { it[it.lastIndex] = (it[it.lastIndex].toInt() xor 0x01).toByte() }
        settingsFile.writeBytes(flipped)
        assertUnreadable()

        val higherVersion = valid.copyOf().also { it[4] = 2 }
        settingsFile.writeBytes(higherVersion)
        assertUnreadable()

        val badMagic = valid.copyOf().also { it[0] = (it[0].toInt() xor 0x01).toByte() }
        settingsFile.writeBytes(badMagic)
        assertUnreadable()

        settingsFile.writeBytes(valid.copyOf(10))
        assertUnreadable()

        settingsFile.writeBytes("not an envelope".toByteArray())
        assertUnreadable()

        // 旧配置不可读时，不填 Key 拒绝；填 Key 后可覆盖并恢复可读。
        assertEquals("key_required", saveError(store, request("https://api.example.com/v1", "m1")))
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v2", "m2", "sk-key-2222"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2")

        // 密钥不可用：旧文件不可读；重新填写 Key 保存会重建密钥并覆盖。
        cipher.dropKey()
        assertUnreadable()
        assertEquals("key_required", saveError(store, request("https://api.example.com/v3", "m3")))
        val generationsBefore = cipher.generations
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v3", "m3", "sk-key-3333"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v3", "m3")
        assertEquals("sk-key-3333", store.snapshot()!!.apiKey)
        assertTrue(cipher.generations > generationsBefore)
    }

    @Test
    fun invalidSaveRequestsLeaveSettingsUnchanged() {
        val store = store()
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", "sk-old-key"))).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()
        val invalid = listOf(
            "",
            "{",
            "[]",
            "null",
            "{\"baseUrl\":\"https://api.example.com/v1\"}",
            "{\"model\":\"m1\"}",
            "{\"baseUrl\":1,\"model\":\"m1\",\"apiKey\":\"k\"}",
            "{\"baseUrl\":\"https://api.example.com/v1\",\"model\":1,\"apiKey\":\"k\"}",
            "{\"baseUrl\":\"https://api.example.com/v1\",\"model\":\"m1\",\"apiKey\":1}",
            request("http://api.example.com/v1", "m1", "k"),
            request("https://user@api.example.com/v1", "m1", "k"),
            request("https://api.example.com/v1?x=1", "m1", "k"),
            request("https://api.example.com/v1#f", "m1", "k"),
            request("https://api.example.com/./v1", "m1", "k"),
            request("https://api.example.com/v1/../v2", "m1", "k"),
            request("https://api.example.com/v1/chat/completions", "m1", "k"),
            request("https://例え.example/v1", "m1", "k"),
            request("https://api.example.com/" + "a".repeat(2048), "m1", "k"),
            request("https://api.example.com/v1", "", "k"),
            request("https://api.example.com/v1", "bad\nmodel", "k"),
            request("https://api.example.com/v1", "m1", "bad\nkey"),
            request("https://api.example.com/v1", "m".repeat(201), "k"),
            request("https://api.example.com/v1", "m1", "k".repeat(4097)),
        )
        for (json in invalid) {
            val result = JSONObject(store.save(json))
            assertFalse("expected invalid for $json", result.getBoolean("ok"))
            assertEquals("invalid", result.getString("error"))
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals("sk-old-key", store.snapshot()!!.apiKey)
    }

    @Test
    fun encryptedPlaintextWithUnsupportedVersionOrShapeIsUnreadable() {
        val store = store()
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", "sk-key"))).getBoolean("ok"),
        )
        val aad = "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8)
        fun writeEncrypted(plaintext: String) {
            val sealed = cipher.encrypt(plaintext.toByteArray(Charsets.UTF_8), aad, requireExistingKey = true)
            settingsFile.writeBytes("MCS1".toByteArray(Charsets.US_ASCII) + byteArrayOf(1) + sealed)
        }

        writeEncrypted(
            JSONObject()
                .put("version", 2)
                .put("base_url", "https://api.example.com/v1")
                .put("model", "m1")
                .put("api_key", "sk-key")
                .toString(),
        )
        assertEquals("unreadable", JSONObject(store.summary()).getString("state"))
        assertNull(store.snapshot())

        writeEncrypted("not json")
        assertEquals("unreadable", JSONObject(store.summary()).getString("state"))
        assertNull(store.snapshot())

        writeEncrypted(
            JSONObject()
                .put("version", 1)
                .put("base_url", "https://api.example.com/v1")
                .put("model", "m1")
                .toString(),
        )
        assertEquals("unreadable", JSONObject(store.summary()).getString("state"))
        assertNull(store.snapshot())

        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v2", "m2", "sk-key-2"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2")
    }

    @Test
    fun saveIgnoresTemporaryFilesAndDoesNotTouchConversation() {
        val conversation = File(temp.root, "conversation.v1.json")
        val conversationBytes = "{\"version\":1,\"messages\":[]}".toByteArray()
        conversation.writeBytes(conversationBytes)
        val staleTemp = File(temp.root, ChatSettingsStore.SETTINGS_FILE + ".tmp")
        staleTemp.writeText("stale")

        val store = store()
        assertEquals("missing", JSONObject(store.summary()).getString("state"))
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", "sk-key"))).getBoolean("ok"),
        )
        assertTrue(conversationBytes.contentEquals(conversation.readBytes()))
        assertFalse(staleTemp.exists())
        assertSummary(store, "https://api.example.com/v1", "m1")
    }

    @Test
    fun concurrentSavesLeaveOneCompleteConfiguration() {
        val store = store()
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "init", "sk-init"))).getBoolean("ok"),
        )
        val start = CountDownLatch(1)
        val errors = CopyOnWriteArrayList<Throwable>()
        fun worker(model: String, key: String) = Thread {
            try {
                start.await()
                repeat(10) {
                    val result = JSONObject(store.save(request("https://api.example.com/v1", model, key)))
                    if (!result.getBoolean("ok")) errors += AssertionError("save failed: $result")
                }
            } catch (error: Throwable) {
                errors += error
            }
        }
        val threads = listOf(
            worker("m1", "sk-key-1111"),
            worker("m2", "sk-key-2222"),
        )
        threads.forEach { it.start() }
        start.countDown()
        threads.forEach { it.join(10_000) }
        assertFalse(threads.any { it.isAlive })
        assertTrue(errors.toString(), errors.isEmpty())

        val snapshot = store.snapshot()
        assertNotNull(snapshot)
        assertSummary(store, "https://api.example.com/v1", snapshot!!.model)
        val consistent = (snapshot.model == "m1" && snapshot.apiKey == "sk-key-1111") ||
            (snapshot.model == "m2" && snapshot.apiKey == "sk-key-2222")
        assertTrue("mixed configuration: ${snapshot.model}/${snapshot.apiKey}", consistent)
    }

    @Test
    fun streamEnabledDefaultsAndRoundTripsWithoutChangingKey() {
        val store = store()
        val key = "sk-stream-secret-1111"
        val first = JSONObject(
            store.save(request("https://api.example.com/v1", "m1", key)),
        )
        assertTrue(first.getBoolean("ok"))
        val firstSummary = first.getJSONObject("summary")
        assertEquals(
            setOf("state", "baseUrl", "model", "hasKey", "streamEnabled"),
            firstSummary.keySet(),
        )
        assertTrue(firstSummary.getBoolean("streamEnabled"))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertTrue(store.snapshot()!!.streamEnabled)
        val stored = JSONObject(cipher.plaintexts.last())
        assertEquals(1, stored.getInt("version"))
        assertEquals("https://api.example.com/v1", stored.getString("base_url"))
        assertEquals("m1", stored.getString("model"))
        assertTrue(stored.getBoolean("stream_enabled"))
        assertEquals(1, cipher.generations)

        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v1", "m1", false)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertFalse(JSONObject(cipher.plaintexts.last()).getBoolean("stream_enabled"))
        assertEquals(1, cipher.generations)

        // 缺省保留当前值（包括同源换模型）；显式布尔可覆盖。
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v2", "m2"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)

        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v2", "m2", true)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2", streamEnabled = true)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertTrue(JSONObject(cipher.plaintexts.last()).getBoolean("stream_enabled"))
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v2", "m2"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2", streamEnabled = true)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)
        assertFalse(store.summary().contains(key))
        assertFalse(store.summary().contains("apiKey"))
    }

    @Test
    fun oldSettingsWithoutStreamEnabledDefaultTrueAndKeepKey() {
        val store = store()
        val key = "sk-old-stream-2222"
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", key))).getBoolean("ok"),
        )
        fun writePlaintext(json: JSONObject) {
            val sealed = cipher.encrypt(
                json.toString().toByteArray(Charsets.UTF_8),
                "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8),
                requireExistingKey = true,
            )
            settingsFile.writeBytes("MCS1".toByteArray(Charsets.US_ASCII) + byteArrayOf(1) + sealed)
        }
        fun oldSettings() = JSONObject()
            .put("version", 1)
            .put("base_url", "https://api.example.com/v1")
            .put("model", "m1")
            .put("api_key", key)

        writePlaintext(oldSettings())
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)

        for (value in listOf("false", 0, 1, JSONObject.NULL, JSONArray(), JSONObject())) {
            writePlaintext(oldSettings().put("stream_enabled", value))
            assertSummary(store, "https://api.example.com/v1", "m1")
            assertTrue(store.snapshot()!!.streamEnabled)
            assertEquals(key, store.snapshot()!!.apiKey)
        }

        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = true)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v1", "m1", false)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
    }

    @Test
    fun invalidStreamEnabledRequestsLeaveSettingsUnchanged() {
        val store = store()
        val key = "sk-invalid-stream-3333"
        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v1", "m1", false, key)),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()
        val invalid = listOf(
            streamRequest("https://api.example.com/v1", "m1", "false"),
            streamRequest("https://api.example.com/v1", "m1", 0),
            streamRequest("https://api.example.com/v1", "m1", 1),
            streamRequest("https://api.example.com/v1", "m1", JSONArray()),
            streamRequest("https://api.example.com/v1", "m1", JSONObject()),
            streamRequest("https://api.example.com/v1", "m1", null),
        )
        for (json in invalid) {
            val result = JSONObject(store.save(json))
            assertFalse("expected invalid for $json", result.getBoolean("ok"))
            assertEquals("invalid", result.getString("error"))
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun streamEnabledWriteFailureKeepsOldFile() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key = "sk-stream-failure-4444"
        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v1", "m1", false, key)),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals(
            "storage",
            saveError(store, streamRequest("https://api.example.com/v1", "m1", true)),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals(
            "storage",
            saveError(store, streamRequest("https://api.example.com/v1", "m1", true)),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = false)

        assertTrue(
            JSONObject(
                store.save(streamRequest("https://api.example.com/v1", "m1", true)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", streamEnabled = true)
        assertTrue(store.snapshot()!!.streamEnabled)
    }
}

private class FakeSettingsCipher : SettingsCipher {
    private var key: ByteArray? = null
    private val random = SecureRandom()
    val requireExistingCalls = mutableListOf<Boolean>()
    val plaintexts = mutableListOf<String>()

    var generations = 0
        private set
    var failNextEncrypt = false

    override fun encrypt(plaintext: ByteArray, aad: ByteArray, requireExistingKey: Boolean): ByteArray {
        requireExistingCalls += requireExistingKey
        if (failNextEncrypt) {
            failNextEncrypt = false
            throw IOException("test encrypt failure")
        }
        val current = key ?: run {
            if (requireExistingKey) throw IOException("test key missing")
            generations++
            ByteArray(32).also { random.nextBytes(it) }.also { key = it }
        }
        val iv = ByteArray(SETTINGS_IV_LENGTH).also { random.nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, SecretKeySpec(current, "AES"), GCMParameterSpec(128, iv))
        cipher.updateAAD(aad)
        val sealed = iv + cipher.doFinal(plaintext)
        plaintexts += String(plaintext, Charsets.UTF_8)
        return sealed
    }

    override fun decrypt(sealed: ByteArray, aad: ByteArray): ByteArray {
        val current = key ?: throw IOException("test key unavailable")
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        try {
            cipher.init(
                Cipher.DECRYPT_MODE,
                SecretKeySpec(current, "AES"),
                GCMParameterSpec(128, sealed, 0, SETTINGS_IV_LENGTH),
            )
            cipher.updateAAD(aad)
            return cipher.doFinal(sealed, SETTINGS_IV_LENGTH, sealed.size - SETTINGS_IV_LENGTH)
        } catch (_: AEADBadTagException) {
            throw IOException("test authentication failure")
        }
    }

    fun dropKey() {
        key = null
    }
}

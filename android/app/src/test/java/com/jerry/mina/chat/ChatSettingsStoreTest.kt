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

    private fun effortRequest(
        baseUrl: String,
        model: String,
        reasoningEffort: Any?,
        apiKey: String? = null,
    ): String {
        val json = JSONObject()
            .put("baseUrl", baseUrl)
            .put("model", model)
            .put("reasoningEffort", if (reasoningEffort == null) JSONObject.NULL else reasoningEffort)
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

    private fun roleRequest(
        baseUrl: String,
        model: String,
        rolePrompt: Any?,
        apiKey: String? = null,
    ): String {
        val json = JSONObject()
            .put("baseUrl", baseUrl)
            .put("model", model)
            .put("rolePrompt", if (rolePrompt == null) JSONObject.NULL else rolePrompt)
        if (apiKey != null) json.put("apiKey", apiKey)
        return json.toString()
    }

    private fun saveError(store: ChatSettingsStore, json: String): String {
        val result = JSONObject(store.save(json))
        assertFalse(result.getBoolean("ok"))
        return result.getString("error")
    }

    private fun writePlaintext(json: JSONObject) {
        val sealed = cipher.encrypt(
            json.toString().toByteArray(Charsets.UTF_8),
            "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8),
            requireExistingKey = true,
        )
        settingsFile.writeBytes("MCS1".toByteArray(Charsets.US_ASCII) + byteArrayOf(1) + sealed)
    }

    private val omitted = Any()

    private fun combinedRequest(
        baseUrl: String,
        model: String,
        apiKey: String? = null,
        reasoningEffort: Any? = omitted,
        streamEnabled: Any? = omitted,
        rolePrompt: Any? = omitted,
    ): String {
        val json = JSONObject().put("baseUrl", baseUrl).put("model", model)
        if (reasoningEffort !== omitted) {
            json.put("reasoningEffort", if (reasoningEffort == null) JSONObject.NULL else reasoningEffort)
        }
        if (streamEnabled !== omitted) {
            json.put("streamEnabled", if (streamEnabled == null) JSONObject.NULL else streamEnabled)
        }
        if (rolePrompt !== omitted) {
            json.put("rolePrompt", if (rolePrompt == null) JSONObject.NULL else rolePrompt)
        }
        if (apiKey != null) json.put("apiKey", apiKey)
        return json.toString()
    }

    private fun assertSummary(
        store: ChatSettingsStore,
        baseUrl: String,
        model: String,
        hasKey: Boolean = true,
        reasoningEffort: String? = null,
        streamEnabled: Boolean = true,
        rolePrompt: String = "",
    ) {
        val summary = JSONObject(store.summary())
        val expectedKeys = mutableSetOf("state", "baseUrl", "model", "hasKey", "streamEnabled", "rolePrompt")
        if (reasoningEffort != null) expectedKeys += "reasoningEffort"
        assertEquals(expectedKeys, summary.keySet())
        assertEquals("ok", summary.getString("state"))
        assertEquals(baseUrl, summary.getString("baseUrl"))
        assertEquals(model, summary.getString("model"))
        assertEquals(hasKey, summary.getBoolean("hasKey"))
        assertEquals(streamEnabled, summary.getBoolean("streamEnabled"))
        assertEquals(rolePrompt, summary.getString("rolePrompt"))
        if (reasoningEffort != null) {
            assertEquals(reasoningEffort, summary.getString("reasoningEffort"))
        } else {
            assertFalse(summary.has("reasoningEffort"))
        }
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
        assertEquals("", summary.getString("rolePrompt"))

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
        assertEquals(setOf("state", "baseUrl", "model", "hasKey", "streamEnabled", "rolePrompt"), summary.keySet())
        assertEquals("ok", summary.getString("state"))
        assertTrue(summary.getBoolean("streamEnabled"))
        assertEquals("", summary.getString("rolePrompt"))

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
    fun targetReasoningEffortRoundTripsAndKeepsKey() {
        val store = store()
        val key = "sk-effort-secret-1111"
        assertTrue(
            JSONObject(store.save(request("https://api.deepseek.com", "deepseek-flash", key))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(1, cipher.generations)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))

        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "max")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "max")
        assertEquals("max", store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)
        val summaryText = store.summary()
        assertFalse(summaryText.contains(key))
        assertFalse(summaryText.contains("apiKey"))
        val stored = JSONObject(cipher.plaintexts.last())
        assertEquals(1, stored.getInt("version"))
        assertEquals("https://api.deepseek.com", stored.getString("base_url"))
        assertEquals("deepseek-flash", stored.getString("model"))
        assertEquals("max", stored.getString("reasoning_effort"))

        // 缺省 = 保留旧档位；同源密钥继续复用。
        assertTrue(
            JSONObject(store.save(request("https://api.deepseek.com", "deepseek-flash"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "max")
        assertEquals(key, store.snapshot()!!.apiKey)

        // 显式空串或 null = 清空，可再设置其他档位。
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "low")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "low")
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "high")),
            ).getBoolean("ok"),
        )
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", null)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))
        assertEquals(key, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)
    }

    @Test
    fun nonTargetConfigAndSwitchesClearReasoningEffort() {
        val store = store()
        val key1 = "sk-effort-key-2222"
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "max", key1)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "max")

        // 改为非目标模型，同源密钥保留；缺省不保留档位。
        assertTrue(
            JSONObject(store.save(request("https://api.deepseek.com", "deepseek-v4-flash"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-v4-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key1, store.snapshot()!!.apiKey)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))

        // 非目标配置提交显式 null / 空串是允许的清空，不是无效设置。
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-v4-flash", null)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-v4-flash")
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-v4-flash", "")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-v4-flash")

        // 切回目标但未提交档位：已清除的档位不会恢复。
        assertTrue(
            JSONObject(store.save(request("https://api.deepseek.com", "deepseek-flash"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key1, store.snapshot()!!.apiKey)

        // 换源为非目标：缺省清除旧档位；新源按既有规则使用新密钥。
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "high")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "high")
        val key2 = "sk-effort-key-3333"
        assertTrue(
            JSONObject(
                store.save(request("https://api.example.com/v1", "deepseek-flash", key2)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key2, store.snapshot()!!.apiKey)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))
    }

    @Test
    fun invalidReasoningEffortRequestsLeaveSettingsUnchanged() {
        val store = store()
        val key = "sk-invalid-effort-4444"
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "high", key)),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()
        val invalid = listOf(
            effortRequest("https://api.deepseek.com", "deepseek-flash", "none"),
            effortRequest("https://api.deepseek.com", "deepseek-flash", "medium"),
            effortRequest("https://api.deepseek.com", "deepseek-flash", "LOW"),
            effortRequest("https://api.deepseek.com", "deepseek-flash", " low"),
            effortRequest("https://api.deepseek.com", "deepseek-flash", "low "),
            effortRequest("https://api.deepseek.com", "deepseek-flash", "max\n"),
            effortRequest("https://api.deepseek.com", "deepseek-flash", 1),
            effortRequest("https://api.deepseek.com", "deepseek-flash", true),
            effortRequest("https://api.deepseek.com", "deepseek-flash", JSONObject()),
            effortRequest("https://api.deepseek.com", "deepseek-flash", JSONArray()),
            effortRequest("https://api.deepseek.com", "deepseek-v4-flash", "low"),
            effortRequest("https://api.deepseek.com/v1", "deepseek-flash", "low", key),
            effortRequest("https://api.example.com/v1", "deepseek-flash", "low", key),
        )
        for (json in invalid) {
            val result = JSONObject(store.save(json))
            assertFalse("expected invalid for $json", result.getBoolean("ok"))
            assertEquals("invalid", result.getString("error"))
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "high")
        assertEquals("high", store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun oldAndInvalidStoredReasoningEffortAreIgnoredWithoutLosingKey() {
        val store = store()
        val key = "sk-old-effort-5555"
        assertTrue(
            JSONObject(store.save(request("https://api.deepseek.com", "deepseek-flash", key))).getBoolean("ok"),
        )
        fun writePlaintext(json: JSONObject) {
            val sealed = cipher.encrypt(
                json.toString().toByteArray(Charsets.UTF_8),
                "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8),
                requireExistingKey = true,
            )
            settingsFile.writeBytes("MCS1".toByteArray(Charsets.US_ASCII) + byteArrayOf(1) + sealed)
        }
        fun oldTarget() = JSONObject()
            .put("version", 1)
            .put("base_url", "https://api.deepseek.com")
            .put("model", "deepseek-flash")
            .put("api_key", key)

        writePlaintext(oldTarget())
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)

        val invalidValues = listOf(
            "none", "medium", "LOW", " low", "", 1, true, JSONObject(), JSONArray(), JSONObject.NULL,
        )
        for (value in invalidValues) {
            writePlaintext(oldTarget().put("reasoning_effort", value))
            assertSummary(store, "https://api.deepseek.com", "deepseek-flash")
            assertNull(store.snapshot()!!.reasoningEffort)
            assertEquals(key, store.snapshot()!!.apiKey)
        }

        writePlaintext(oldTarget().put("reasoning_effort", "low"))
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "low")
        assertEquals("low", store.snapshot()!!.reasoningEffort)

        // 旧文件读取后仍可用保留的密钥更新档位。
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "max")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "max")
        assertEquals(key, store.snapshot()!!.apiKey)

        // 非目标文件即使带有效档位也视为未设置；下一次保存清除。
        writePlaintext(
            JSONObject()
                .put("version", 1)
                .put("base_url", "https://api.example.com/v1")
                .put("model", "deepseek-flash")
                .put("api_key", key)
                .put("reasoning_effort", "high"),
        )
        assertSummary(store, "https://api.example.com/v1", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "deepseek-flash"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "deepseek-flash")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))
    }

    @Test
    fun reasoningEffortWriteFailureKeepsOldFile() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key = "sk-effort-failure-6666"
        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "high", key)),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals(
            "storage",
            saveError(store, effortRequest("https://api.deepseek.com", "deepseek-flash", "max")),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "high")
        assertEquals("high", store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals(
            "storage",
            saveError(store, effortRequest("https://api.deepseek.com", "deepseek-flash", "low")),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "high")

        assertTrue(
            JSONObject(
                store.save(effortRequest("https://api.deepseek.com", "deepseek-flash", "max")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.deepseek.com", "deepseek-flash", reasoningEffort = "max")
        assertEquals("max", store.snapshot()!!.reasoningEffort)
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
            setOf("state", "baseUrl", "model", "hasKey", "streamEnabled", "rolePrompt"),
            firstSummary.keySet(),
        )
        assertTrue(firstSummary.getBoolean("streamEnabled"))
        assertEquals("", firstSummary.getString("rolePrompt"))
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

    @Test
    fun combinedStreamAndEffortSettingsRoundTrip() {
        val store = store()
        val key = "sk-combined-7777"
        val targetBase = "https://api.deepseek.com"
        val targetModel = "deepseek-flash"
        assertTrue(JSONObject(store.save(request(targetBase, targetModel, key))).getBoolean("ok"))
        assertSummary(store, targetBase, targetModel)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)

        val combined = JSONObject(
            store.save(
                combinedRequest(
                    targetBase,
                    targetModel,
                    reasoningEffort = "high",
                    streamEnabled = false,
                ),
            ),
        )
        assertTrue(combined.getBoolean("ok"))
        val combinedSummary = combined.getJSONObject("summary")
        assertEquals(
            setOf("state", "baseUrl", "model", "hasKey", "reasoningEffort", "streamEnabled", "rolePrompt"),
            combinedSummary.keySet(),
        )
        assertEquals("high", combinedSummary.getString("reasoningEffort"))
        assertFalse(combinedSummary.getBoolean("streamEnabled"))
        assertEquals("", combinedSummary.getString("rolePrompt"))
        assertSummary(store, targetBase, targetModel, reasoningEffort = "high", streamEnabled = false)
        assertEquals("high", store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        val storedCombined = JSONObject(cipher.plaintexts.last())
        assertEquals("high", storedCombined.getString("reasoning_effort"))
        assertFalse(storedCombined.getBoolean("stream_enabled"))

        // streamEnabled 缺省保留 false；档位改为 low。
        assertTrue(
            JSONObject(
                store.save(combinedRequest(targetBase, targetModel, reasoningEffort = "low")),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, reasoningEffort = "low", streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals("low", store.snapshot()!!.reasoningEffort)

        // 档位缺省保留 low；显式 streamEnabled=true 覆盖。
        assertTrue(
            JSONObject(store.save(combinedRequest(targetBase, targetModel, streamEnabled = true))).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, reasoningEffort = "low", streamEnabled = true)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals("low", store.snapshot()!!.reasoningEffort)

        // 显式最高档；streamEnabled 保持 true。
        assertTrue(
            JSONObject(store.save(combinedRequest(targetBase, targetModel, reasoningEffort = "max"))).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, reasoningEffort = "max", streamEnabled = true)
        assertEquals("max", store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)

        // 显式清空档位并关闭流式。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        targetBase,
                        targetModel,
                        reasoningEffort = null,
                        streamEnabled = false,
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, streamEnabled = false)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertFalse(JSONObject(cipher.plaintexts.last()).has("reasoning_effort"))

        // 换源：档位回默认、streamEnabled 保留、新源密钥生效。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        targetBase,
                        targetModel,
                        reasoningEffort = "high",
                        streamEnabled = true,
                    ),
                ),
            ).getBoolean("ok"),
        )
        val key2 = "sk-combined-8888"
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "deepseek-flash", key2))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "deepseek-flash", streamEnabled = true)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals(key2, store.snapshot()!!.apiKey)

        // 回到目标显式设置档位/关闭流式，再换模型：档位重置、流式开关保留。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        targetBase,
                        targetModel,
                        apiKey = key2,
                        reasoningEffort = "low",
                        streamEnabled = false,
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, reasoningEffort = "low", streamEnabled = false)
        assertTrue(
            JSONObject(store.save(request(targetBase, "deepseek-v4-flash"))).getBoolean("ok"),
        )
        assertSummary(store, targetBase, "deepseek-v4-flash", streamEnabled = false)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key2, store.snapshot()!!.apiKey)
        assertFalse(store.summary().contains(key2))
    }

    @Test
    fun combinedOldSettingsAndInvalidValuesKeepConfigAndKey() {
        val store = store()
        val key = "sk-combined-old-9999"
        val base = "https://api.deepseek.com"
        val model = "deepseek-flash"
        assertTrue(JSONObject(store.save(request(base, model, key))).getBoolean("ok"))
        fun baseJson() = JSONObject()
            .put("version", 1)
            .put("base_url", base)
            .put("model", model)
            .put("api_key", key)

        // 旧文件缺两个可选字段：streamEnabled=true、档位未设置。
        writePlaintext(baseJson())
        assertSummary(store, base, model)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 只有 #8 流式字段（关闭），缺档位。
        writePlaintext(baseJson().put("stream_enabled", false))
        assertSummary(store, base, model, streamEnabled = false)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 只有 #10 档位（max），缺流式字段：流式默认开启。
        writePlaintext(baseJson().put("reasoning_effort", "max"))
        assertSummary(store, base, model, reasoningEffort = "max", streamEnabled = true)
        assertEquals("max", store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)

        // 两个字段同时非法：按各自默认值读取，配置与密钥保留。
        writePlaintext(baseJson().put("stream_enabled", "yes").put("reasoning_effort", "none"))
        assertSummary(store, base, model)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 非目标配置即使存量档位有效也不生效；流式开关仍读取。
        writePlaintext(
            JSONObject()
                .put("version", 1)
                .put("base_url", "https://api.example.com/v1")
                .put("model", model)
                .put("api_key", key)
                .put("stream_enabled", false)
                .put("reasoning_effort", "high"),
        )
        assertSummary(store, "https://api.example.com/v1", model, streamEnabled = false)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 旧/非法存量仍可保存，缺省保留合法读取值并沿用密钥。
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", model))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", model, streamEnabled = false)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals(key, store.snapshot()!!.apiKey)
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        base,
                        model,
                        apiKey = key,
                        reasoningEffort = "max",
                        streamEnabled = true,
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, base, model, reasoningEffort = "max", streamEnabled = true)
        assertEquals("max", store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun combinedSaveFailureKeepsOldFileAndBothFields() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key = "sk-combined-failure-0000"
        val base = "https://api.deepseek.com"
        val model = "deepseek-flash"
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        base,
                        model,
                        apiKey = key,
                        reasoningEffort = "high",
                        streamEnabled = true,
                    ),
                ),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals(
            "storage",
            saveError(
                store,
                combinedRequest(base, model, reasoningEffort = "max", streamEnabled = false),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, base, model, reasoningEffort = "high", streamEnabled = true)
        assertEquals("high", store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals(key, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals(
            "storage",
            saveError(
                store,
                combinedRequest(base, model, reasoningEffort = "low", streamEnabled = false),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, base, model, reasoningEffort = "high", streamEnabled = true)

        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(base, model, reasoningEffort = "max", streamEnabled = false),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, base, model, reasoningEffort = "max", streamEnabled = false)
        assertEquals("max", store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
    }

    @Test
    fun rolePromptRoundTripsTrimsClearsAndSurvivesModelAndSourceChanges() {
        val store = store()
        val key = "sk-role-secret-1111"
        val first = JSONObject(
            store.save(request("https://api.example.com/v1", "m1", key)),
        )
        assertTrue(first.getBoolean("ok"))
        val firstSummary = first.getJSONObject("summary")
        assertEquals(
            setOf("state", "baseUrl", "model", "hasKey", "streamEnabled", "rolePrompt"),
            firstSummary.keySet(),
        )
        assertEquals("", firstSummary.getString("rolePrompt"))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals("", store.snapshot()!!.rolePrompt)
        val stored = JSONObject(cipher.plaintexts.last())
        assertEquals(1, stored.getInt("version"))
        assertEquals("https://api.example.com/v1", stored.getString("base_url"))
        assertEquals("m1", stored.getString("model"))
        assertEquals("", stored.getString("role_prompt"))
        assertEquals(1, cipher.generations)

        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "  第一行\n  第二行  ")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "第一行\n  第二行")
        assertEquals("第一行\n  第二行", store.snapshot()!!.rolePrompt)
        assertEquals("第一行\n  第二行", JSONObject(cipher.plaintexts.last()).getString("role_prompt"))
        assertEquals(key, store.snapshot()!!.apiKey)
        assertEquals(1, cipher.generations)
        assertFalse(store.summary().contains(key))
        assertFalse(store.summary().contains("apiKey"))

        // 缺省保留；同源换路径/模型不改变角色，密钥沿用。
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v2", "m2"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2", rolePrompt = "第一行\n  第二行")
        assertEquals("第一行\n  第二行", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 显式空串清空。
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v2", "m2", ""))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2")
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals("", JSONObject(cipher.plaintexts.last()).getString("role_prompt"))

        // 显式 null 清空。
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v2", "m2", "保留"))).getBoolean("ok"),
        )
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v2", "m2", null))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2")
        assertEquals("", store.snapshot()!!.rolePrompt)

        // 全空白视为清空，不报错。
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v2", "m2", " \n\t "))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v2", "m2")
        assertEquals("", store.snapshot()!!.rolePrompt)

        // 换源（新密钥）时缺省仍保留角色。
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v2", "m2", "保留角色"))).getBoolean("ok"),
        )
        val key2 = "sk-role-secret-2222"
        assertTrue(
            JSONObject(store.save(request("https://api.example.com:8443/v3", "m3", key2))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com:8443/v3", "m3", rolePrompt = "保留角色")
        assertEquals("保留角色", store.snapshot()!!.rolePrompt)
        assertEquals(key2, store.snapshot()!!.apiKey)
    }

    @Test
    fun rolePromptLengthAndControlValidation() {
        val store = store()
        val key = "sk-role-boundary-3333"
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "旧角色", key)),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "旧角色")

        val exact = "你".repeat(ChatRules.MAX_ROLE_CHARS)
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "  $exact  ")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = exact)
        assertEquals(exact, store.snapshot()!!.rolePrompt)
        val beforeTooLong = settingsFile.readBytes()

        assertEquals(
            "role_too_long",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", "你".repeat(2001))),
        )
        assertTrue(beforeTooLong.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = exact)

        val emoji = "😀".repeat(ChatRules.MAX_ROLE_CHARS)
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v1", "m1", emoji))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = emoji)
        assertEquals(emoji, store.snapshot()!!.rolePrompt)
        val beforeEmojiTooLong = settingsFile.readBytes()
        assertEquals(
            "role_too_long",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", emoji + "😀")),
        )
        assertTrue(beforeEmojiTooLong.contentEquals(settingsFile.readBytes()))

        // 全空白 >2000 仍清空，而不是 role_too_long。
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", " ".repeat(2001))),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals("", store.snapshot()!!.rolePrompt)

        // 恢复已知角色，验证控制字符拒绝且旧文件不变。
        assertTrue(
            JSONObject(store.save(roleRequest("https://api.example.com/v1", "m1", "已知角色"))).getBoolean("ok"),
        )
        val beforeBad = settingsFile.readBytes()
        for (bad in listOf(
            "\u0000",
            "a\u0000b",
            "a\u0001b",
            "a\u0008b",
            "a\u000Bb",
            "a\u000Cb",
            "a\u007Fb",
            "a\u0085b",
            "a\u009Fb",
            "a\u001Cb",
            "  \u0000  ",
        )) {
            assertEquals(
                "bad role: $bad",
                "role_invalid",
                saveError(store, roleRequest("https://api.example.com/v1", "m1", bad)),
            )
            assertTrue(beforeBad.contentEquals(settingsFile.readBytes()))
        }
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "已知角色")
        assertEquals("已知角色", store.snapshot()!!.rolePrompt)
        assertEquals(
            "role_too_long",
            saveError(
                store,
                roleRequest("https://api.example.com/v1", "m1", "a".repeat(2000) + "\u0000"),
            ),
        )
        assertEquals(
            "role_invalid",
            saveError(
                store,
                roleRequest("https://api.example.com/v1", "m1", "a".repeat(1999) + "\u0000"),
            ),
        )
        assertTrue(beforeBad.contentEquals(settingsFile.readBytes()))

        // 合法的换行/CR/制表符保留。
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "line1\r\n\tline2")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "line1\r\n\tline2")
    }

    @Test
    fun rolePromptValidationOrderWithFieldsAndKeyRules() {
        val store = store()
        val key = "sk-role-order-4444"
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1", key))).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()
        val tooLong = "a".repeat(2001)
        val invalidControl = "bad\u0000role"

        // 基础地址、模型、API Key 格式错误先于角色错误。
        assertEquals(
            "invalid",
            saveError(store, roleRequest("http://api.example.com/v1", "m1", tooLong, key)),
        )
        assertEquals(
            "invalid",
            saveError(store, roleRequest("https://api.example.com/v1", "", invalidControl, key)),
        )
        assertEquals(
            "invalid",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", tooLong, "bad\nkey")),
        )

        // 换源/缺失密钥的 key_required 先于角色错误。
        assertEquals(
            "key_required",
            saveError(store, roleRequest("https://other.example/v1", "m1", tooLong)),
        )
        assertEquals(
            "key_required",
            saveError(store, roleRequest("https://other.example/v1", "m1", invalidControl)),
        )
        val missingStore = ChatSettingsStore(temp.newFolder(), cipher)
        assertEquals(
            "key_required",
            saveError(missingStore, roleRequest("https://api.example.com/v1", "m1", tooLong)),
        )
        assertEquals(
            "key_required",
            saveError(missingStore, roleRequest("https://api.example.com/v1", "m1", invalidControl)),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))

        // 密钥规则通过后才返回角色错误码。
        assertEquals(
            "role_too_long",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", tooLong)),
        )
        assertEquals(
            "role_invalid",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", invalidControl)),
        )
        for (value in listOf(1, true, JSONArray(), JSONObject())) {
            assertEquals(
                "invalid",
                saveError(store, roleRequest("https://api.example.com/v1", "m1", value)),
            )
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun oldAndInvalidStoredRolePromptIsIgnoredAndKeepsKey() {
        val store = store()
        val key = "sk-old-role-5555"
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
        fun baseSettings() = JSONObject()
            .put("version", 1)
            .put("base_url", "https://api.example.com/v1")
            .put("model", "m1")
            .put("api_key", key)

        writePlaintext(baseSettings())
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 合法存量角色按同一规则裁剪后读取。
        writePlaintext(baseSettings().put("role_prompt", "  旧角色  "))
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "旧角色")
        assertEquals("旧角色", store.snapshot()!!.rolePrompt)

        val invalidStored = listOf(
            JSONObject.NULL,
            1,
            true,
            JSONArray(),
            JSONObject(),
            "a".repeat(2001),
            "bad\u0000role",
            " ".repeat(2001),
        )
        for (value in invalidStored) {
            writePlaintext(baseSettings().put("role_prompt", value))
            assertSummary(store, "https://api.example.com/v1", "m1")
            assertEquals("", store.snapshot()!!.rolePrompt)
            assertEquals(key, store.snapshot()!!.apiKey)
        }

        // 旧/非法存量配置仍可保存并沿用密钥；缺省角色保持为空。
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", "m1"))).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1")
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 非法存量之后仍可正常设置角色。
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "新角色")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "新角色")
        assertEquals("新角色", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun rolePromptWriteFailureKeepsOldFile() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key = "sk-role-failure-6666"
        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "旧角色", key)),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals(
            "storage",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", "新角色")),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "旧角色")
        assertEquals("旧角色", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals(
            "storage",
            saveError(store, roleRequest("https://api.example.com/v1", "m1", "新角色")),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "旧角色")

        assertTrue(
            JSONObject(
                store.save(roleRequest("https://api.example.com/v1", "m1", "新角色")),
            ).getBoolean("ok"),
        )
        assertSummary(store, "https://api.example.com/v1", "m1", rolePrompt = "新角色")
        assertEquals("新角色", store.snapshot()!!.rolePrompt)
    }

    @Test
    fun threeSettingsRoundTripDefaultsPreserveAndResetOnSourceModelChange() {
        val store = store()
        val key = "sk-three-0001"
        val targetBase = "https://api.deepseek.com"
        val targetModel = "deepseek-flash"

        // 默认：stream=true、档位未设置、角色为空；摘要不含密钥。
        assertTrue(JSONObject(store.save(request(targetBase, targetModel, key))).getBoolean("ok"))
        assertSummary(store, targetBase, targetModel)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals(1, cipher.generations)

        // 角色单独设置，其他缺省字段保持旧值。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(targetBase, targetModel, rolePrompt = "  温和\n  简洁  "),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, rolePrompt = "温和\n  简洁")
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals("温和\n  简洁", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 档位+关闭流式，角色缺省保留。
        val combined = JSONObject(
            store.save(
                combinedRequest(
                    targetBase,
                    targetModel,
                    reasoningEffort = "high",
                    streamEnabled = false,
                ),
            ),
        )
        assertTrue(combined.getBoolean("ok"))
        val summary = combined.getJSONObject("summary")
        assertEquals(
            setOf("state", "baseUrl", "model", "hasKey", "reasoningEffort", "streamEnabled", "rolePrompt"),
            summary.keySet(),
        )
        assertEquals("high", summary.getString("reasoningEffort"))
        assertFalse(summary.getBoolean("streamEnabled"))
        assertEquals("温和\n  简洁", summary.getString("rolePrompt"))
        assertSummary(
            store,
            targetBase,
            targetModel,
            reasoningEffort = "high",
            streamEnabled = false,
            rolePrompt = "温和\n  简洁",
        )
        val stored = JSONObject(cipher.plaintexts.last())
        assertEquals("high", stored.getString("reasoning_effort"))
        assertFalse(stored.getBoolean("stream_enabled"))
        assertEquals("温和\n  简洁", stored.getString("role_prompt"))
        assertEquals(key, store.snapshot()!!.apiKey)
        assertFalse(store.summary().contains(key))

        // 显式清空档位，不影响流式与角色。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(targetBase, targetModel, reasoningEffort = null),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, streamEnabled = false, rolePrompt = "温和\n  简洁")
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals("温和\n  简洁", store.snapshot()!!.rolePrompt)

        // 显式清空角色，不影响流式；档位保持未设置。
        assertTrue(
            JSONObject(
                store.save(combinedRequest(targetBase, targetModel, rolePrompt = null)),
            ).getBoolean("ok"),
        )
        assertSummary(store, targetBase, targetModel, streamEnabled = false)
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)

        // 显式打开流式并设最高档、设置角色。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        targetBase,
                        targetModel,
                        reasoningEffort = "max",
                        streamEnabled = true,
                        rolePrompt = "新角色",
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(
            store,
            targetBase,
            targetModel,
            reasoningEffort = "max",
            streamEnabled = true,
            rolePrompt = "新角色",
        )

        // 换源到非目标：档位重置、流式与角色保留、新源密钥生效。
        val key2 = "sk-three-0002"
        assertTrue(
            JSONObject(
                store.save(request("https://api.example.com/v1", "deepseek-flash", key2)),
            ).getBoolean("ok"),
        )
        assertSummary(
            store,
            "https://api.example.com/v1",
            "deepseek-flash",
            streamEnabled = true,
            rolePrompt = "新角色",
        )
        assertNull(store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals("新角色", store.snapshot()!!.rolePrompt)
        assertEquals(key2, store.snapshot()!!.apiKey)
        assertFalse(store.summary().contains(key2))

        // 回到目标并设置档位/关闭流式/角色，再换模型：档位重置，流式与角色保留。
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        targetBase,
                        targetModel,
                        apiKey = key2,
                        reasoningEffort = "low",
                        streamEnabled = false,
                        rolePrompt = " 保留角色 ",
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(
            store,
            targetBase,
            targetModel,
            reasoningEffort = "low",
            streamEnabled = false,
            rolePrompt = "保留角色",
        )
        assertTrue(
            JSONObject(store.save(request(targetBase, "deepseek-v4-flash"))).getBoolean("ok"),
        )
        assertSummary(
            store,
            targetBase,
            "deepseek-v4-flash",
            streamEnabled = false,
            rolePrompt = "保留角色",
        )
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals("保留角色", store.snapshot()!!.rolePrompt)
        assertEquals(key2, store.snapshot()!!.apiKey)
    }

    @Test
    fun threeSettingsLegacyAndInvalidStoredValuesKeepConfigAndKey() {
        val store = store()
        val key = "sk-three-old-0003"
        val base = "https://api.deepseek.com"
        val model = "deepseek-flash"
        assertTrue(JSONObject(store.save(request(base, model, key))).getBoolean("ok"))
        fun baseJson() = JSONObject()
            .put("version", 1)
            .put("base_url", base)
            .put("model", model)
            .put("api_key", key)

        // 旧文件缺三项可选字段。
        writePlaintext(baseJson())
        assertSummary(store, base, model)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 只含旧版流式与角色字段（缺档位）。
        writePlaintext(baseJson().put("stream_enabled", false).put("role_prompt", "  旧角色  "))
        assertSummary(store, base, model, streamEnabled = false, rolePrompt = "旧角色")
        assertFalse(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals("旧角色", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 三项字段都存在但值非法：分别按默认/空读取，保留配置密钥。
        writePlaintext(
            baseJson()
                .put("stream_enabled", "yes")
                .put("reasoning_effort", "none")
                .put("role_prompt", "bad\u0000role"),
        )
        assertSummary(store, base, model)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertNull(store.snapshot()!!.reasoningEffort)
        assertEquals("", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 非目标存量：档位不生效，流式与角色照常读取。
        writePlaintext(
            JSONObject()
                .put("version", 1)
                .put("base_url", "https://api.example.com/v1")
                .put("model", model)
                .put("api_key", key)
                .put("stream_enabled", false)
                .put("reasoning_effort", "high")
                .put("role_prompt", "非目标角色"),
        )
        assertSummary(
            store,
            "https://api.example.com/v1",
            model,
            streamEnabled = false,
            rolePrompt = "非目标角色",
        )
        assertNull(store.snapshot()!!.reasoningEffort)
        assertFalse(store.snapshot()!!.streamEnabled)
        assertEquals("非目标角色", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        // 旧/非法存量后仍可保存并保留读取值与密钥。
        assertTrue(
            JSONObject(store.save(request("https://api.example.com/v1", model))).getBoolean("ok"),
        )
        assertSummary(
            store,
            "https://api.example.com/v1",
            model,
            streamEnabled = false,
            rolePrompt = "非目标角色",
        )
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        base,
                        model,
                        apiKey = key,
                        reasoningEffort = "max",
                        streamEnabled = true,
                        rolePrompt = "新角色",
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(
            store,
            base,
            model,
            reasoningEffort = "max",
            streamEnabled = true,
            rolePrompt = "新角色",
        )
        assertEquals(key, store.snapshot()!!.apiKey)
    }

    @Test
    fun threeSettingsWriteFailureKeepsOldFile() {
        var failWrites = false
        val store = store { target, bytes ->
            if (failWrites) throw IOException("disk full")
            writeSettingsAtomically(target, bytes)
        }
        val key = "sk-three-failure-0004"
        val base = "https://api.deepseek.com"
        val model = "deepseek-flash"
        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        base,
                        model,
                        apiKey = key,
                        reasoningEffort = "high",
                        streamEnabled = true,
                        rolePrompt = "旧角色",
                    ),
                ),
            ).getBoolean("ok"),
        )
        val before = settingsFile.readBytes()

        failWrites = true
        assertEquals(
            "storage",
            saveError(
                store,
                combinedRequest(
                    base,
                    model,
                    reasoningEffort = "max",
                    streamEnabled = false,
                    rolePrompt = "新角色",
                ),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(
            store,
            base,
            model,
            reasoningEffort = "high",
            streamEnabled = true,
            rolePrompt = "旧角色",
        )
        assertEquals("high", store.snapshot()!!.reasoningEffort)
        assertTrue(store.snapshot()!!.streamEnabled)
        assertEquals("旧角色", store.snapshot()!!.rolePrompt)
        assertEquals(key, store.snapshot()!!.apiKey)

        failWrites = false
        cipher.failNextEncrypt = true
        assertEquals(
            "storage",
            saveError(
                store,
                combinedRequest(
                    base,
                    model,
                    reasoningEffort = "low",
                    streamEnabled = false,
                    rolePrompt = "新角色",
                ),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertSummary(
            store,
            base,
            model,
            reasoningEffort = "high",
            streamEnabled = true,
            rolePrompt = "旧角色",
        )

        assertTrue(
            JSONObject(
                store.save(
                    combinedRequest(
                        base,
                        model,
                        reasoningEffort = "max",
                        streamEnabled = false,
                        rolePrompt = "新角色",
                    ),
                ),
            ).getBoolean("ok"),
        )
        assertSummary(
            store,
            base,
            model,
            reasoningEffort = "max",
            streamEnabled = false,
            rolePrompt = "新角色",
        )
        assertEquals("新角色", store.snapshot()!!.rolePrompt)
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

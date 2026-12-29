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

    private fun assertSummary(
        store: ChatSettingsStore,
        baseUrl: String,
        model: String,
        hasKey: Boolean = true,
        rolePrompt: String = "",
    ) {
        val summary = JSONObject(store.summary())
        assertEquals(setOf("state", "baseUrl", "model", "hasKey", "rolePrompt"), summary.keySet())
        assertEquals("ok", summary.getString("state"))
        assertEquals(baseUrl, summary.getString("baseUrl"))
        assertEquals(model, summary.getString("model"))
        assertEquals(hasKey, summary.getBoolean("hasKey"))
        assertEquals(rolePrompt, summary.getString("rolePrompt"))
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
        assertEquals(setOf("state", "baseUrl", "model", "hasKey", "rolePrompt"), summary.keySet())
        assertEquals("ok", summary.getString("state"))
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
    fun rolePromptRoundTripsTrimsClearsAndSurvivesModelAndSourceChanges() {
        val store = store()
        val key = "sk-role-secret-1111"
        val first = JSONObject(
            store.save(request("https://api.example.com/v1", "m1", key)),
        )
        assertTrue(first.getBoolean("ok"))
        val firstSummary = first.getJSONObject("summary")
        assertEquals(
            setOf("state", "baseUrl", "model", "hasKey", "rolePrompt"),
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

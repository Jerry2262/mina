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
import java.util.concurrent.TimeUnit
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

class ChatSettingsStoreTest {
    @get:Rule
    val temp = TemporaryFolder()

    private val cipher = FakeSettingsCipher()
    private val settingsFile get() = File(temp.root, ChatSettingsStore.SETTINGS_FILE)
    private val tempFile get() = File(temp.root, ChatSettingsStore.SETTINGS_FILE + ".tmp")

    private fun store(
        writer: (File, ByteArray) -> Unit = ::writeSettingsTemp,
        dirSync: (File) -> Unit = ::syncSettingsDirectory,
        fileSync: (File) -> Unit = ::syncSettingsFile,
        replacer: (File, File) -> Unit = ::replaceSettingsFile,
    ): ChatSettingsStore = ChatSettingsStore(
        dir = temp.root,
        cipher = cipher,
        writer = writer,
        dirSync = dirSync,
        fileSync = fileSync,
        replacer = replacer,
    )

    private val omitted = Any()
    private val missing = Any()

    private fun roleDraft(
        id: Any? = null,
        name: Any? = "阿禾",
        avatar: Any? = "moon",
        rolePrompt: Any? = "",
        model: Any? = "deepseek-flash",
        reasoningEffort: Any? = JSONObject.NULL,
        service: Any? = serviceNone(),
    ): JSONObject {
        val obj = JSONObject()
        if (id !== missing) obj.put("id", if (id == null) JSONObject.NULL else id)
        if (name !== missing) obj.put("name", name)
        if (avatar !== missing) obj.put("avatar", avatar)
        if (rolePrompt !== missing) obj.put("rolePrompt", rolePrompt)
        if (model !== missing) obj.put("model", model)
        if (reasoningEffort !== missing) obj.put("reasoningEffort", reasoningEffort)
        if (service !== missing) obj.put("service", service)
        return obj
    }

    private fun serviceNone(): JSONObject = JSONObject().put("mode", "none")

    private fun serviceExisting(serviceId: Any?): JSONObject =
        JSONObject().put("mode", "existing").put("serviceId", serviceId)

    private fun serviceNew(
        baseUrl: Any? = "https://api.example.com/v1",
        apiKey: Any? = JSONObject.NULL,
        reuseFromServiceId: Any? = JSONObject.NULL,
    ): JSONObject {
        val obj = JSONObject().put("mode", "new")
        if (baseUrl !== missing) obj.put("baseUrl", baseUrl)
        if (apiKey !== missing) obj.put("apiKey", apiKey)
        if (reuseFromServiceId !== missing) obj.put("reuseFromServiceId", reuseFromServiceId)
        return obj
    }

    private fun updateKey(serviceId: Any? = 1L, apiKey: Any? = "sk-updated"): JSONObject {
        val obj = JSONObject()
        if (serviceId !== missing) obj.put("serviceId", serviceId)
        if (apiKey !== missing) obj.put("apiKey", apiKey)
        return obj
    }

    private fun saveRequest(
        version: Long,
        role: JSONObject,
        updateServiceKey: Any? = omitted,
        streamEnabled: Any? = omitted,
    ): String {
        val json = JSONObject().put("settingsVersion", version).put("role", role)
        if (updateServiceKey !== omitted) json.put("updateServiceKey", updateServiceKey)
        if (streamEnabled !== omitted) json.put("streamEnabled", streamEnabled)
        return json.toString()
    }

    private fun storedRole(
        id: Long,
        name: String = "mina",
        avatar: String = "sun",
        prompt: String = "",
        serviceId: Long? = null,
        model: String = "deepseek-flash",
        effort: String? = null,
    ): JSONObject = JSONObject()
        .put("id", id)
        .put("name", name)
        .put("avatar", avatar)
        .put("role_prompt", prompt)
        .put("service_id", serviceId ?: JSONObject.NULL)
        .put("model", model)
        .put("reasoning_effort", effort ?: JSONObject.NULL)

    private fun storedService(
        id: Long,
        baseUrl: String = "https://api.deepseek.com",
        apiKey: String = "sk-default-key",
        credentialVersion: Long = 1,
        source: String = ChatRules.parseBaseUrl(baseUrl)?.source ?: baseUrl,
    ): JSONObject = JSONObject()
        .put("id", id)
        .put("base_url", baseUrl)
        .put("source", source)
        .put("api_key", apiKey)
        .put("credential_version", credentialVersion)

    private fun v2Json(
        version: Long = 1,
        selected: Long = 0,
        roles: List<JSONObject> = listOf(storedRole(0)),
        services: List<JSONObject> = emptyList(),
        stream: Boolean = true,
        topVersion: Int = 2,
    ): JSONObject = JSONObject()
        .put("version", topVersion)
        .put("settings_version", version)
        .put("selected_role_id", selected)
        .put("roles", JSONArray(roles))
        .put("services", JSONArray(services))
        .put("stream_enabled", stream)

    private fun v1Json(
        baseUrl: String = "https://api.example.com/v1",
        model: String = "m1",
        apiKey: String = "sk-v1-key",
        effort: Any? = omitted,
        stream: Any? = omitted,
        prompt: Any? = omitted,
    ): JSONObject {
        val json = JSONObject()
            .put("version", 1)
            .put("base_url", baseUrl)
            .put("model", model)
            .put("api_key", apiKey)
        if (effort !== omitted) json.put("reasoning_effort", effort)
        if (stream !== omitted) json.put("stream_enabled", stream)
        if (prompt !== omitted) json.put("role_prompt", prompt)
        return json
    }

    private fun envelope(json: JSONObject): ByteArray {
        val sealed = cipher.encrypt(
            json.toString().toByteArray(Charsets.UTF_8),
            SETTINGS_AAD,
            requireExistingKey = false,
        )
        return ENVELOPE_MAGIC + byteArrayOf(1) + sealed
    }

    private fun writePlaintext(json: JSONObject) {
        settingsFile.writeBytes(envelope(json))
    }

    private fun readPlaintextFile(): JSONObject {
        val bytes = settingsFile.readBytes()
        return JSONObject(String(cipher.decrypt(bytes.copyOfRange(5, bytes.size), SETTINGS_AAD), Charsets.UTF_8))
    }

    private fun summary(store: ChatSettingsStore): JSONObject = JSONObject(store.summary())

    private fun assertOnlyState(json: JSONObject, state: String) {
        assertEquals(setOf("state"), json.keySet())
        assertEquals(state, json.getString("state"))
    }

    private fun saveResult(store: ChatSettingsStore, json: String): JSONObject = JSONObject(store.save(json))

    private fun saveOk(store: ChatSettingsStore, json: String): JSONObject {
        val result = saveResult(store, json)
        assertTrue("expected ok: $result", result.getBoolean("ok"))
        assertEquals(setOf("ok", "summary"), result.keySet())
        return result.getJSONObject("summary")
    }

    private fun saveError(store: ChatSettingsStore, json: String): String {
        val result = saveResult(store, json)
        assertFalse("expected error: $result", result.getBoolean("ok"))
        assertEquals(setOf("ok", "error"), result.keySet())
        return result.getString("error")
    }

    private fun profileRead(store: ChatSettingsStore): JSONObject = JSONObject(store.readProfile())

    private fun saveProfileResult(store: ChatSettingsStore, requestJson: String): JSONObject =
        JSONObject(store.saveProfile(requestJson))

    private fun saveProfileOk(store: ChatSettingsStore, profile: String): JSONObject {
        val result = saveProfileResult(store, JSONObject().put("profile", profile).toString())
        assertTrue("expected ok: $result", result.getBoolean("ok"))
        assertEquals(setOf("ok", "summary"), result.keySet())
        return result.getJSONObject("summary")
    }

    private fun saveProfileError(store: ChatSettingsStore, requestJson: String): String {
        val result = saveProfileResult(store, requestJson)
        assertFalse("expected error: $result", result.getBoolean("ok"))
        assertEquals(setOf("ok", "error"), result.keySet())
        return result.getString("error")
    }

    private fun selectOk(store: ChatSettingsStore, roleId: Long, version: Long): JSONObject {
        val result = JSONObject(store.selectRole(roleId, version))
        assertTrue("expected ok: $result", result.getBoolean("ok"))
        assertEquals(setOf("ok", "summary"), result.keySet())
        return result.getJSONObject("summary")
    }

    private fun selectError(store: ChatSettingsStore, roleId: Long, version: Long): String {
        val result = JSONObject(store.selectRole(roleId, version))
        assertFalse("expected error: $result", result.getBoolean("ok"))
        return result.getString("error")
    }

    private fun assertSummaryShape(summary: JSONObject) {
        assertEquals(
            setOf("state", "settingsVersion", "selectedRoleId", "streamEnabled", "selectedRolePrompt", "roles", "services"),
            summary.keySet(),
        )
        assertEquals("ok", summary.getString("state"))
        val roles = summary.getJSONArray("roles")
        for (index in 0 until roles.length()) {
            assertEquals(
                setOf("id", "name", "avatar", "model", "reasoningEffort", "serviceId", "configured"),
                roles.getJSONObject(index).keySet(),
            )
        }
        val services = summary.getJSONArray("services")
        for (index in 0 until services.length()) {
            assertEquals(
                setOf("id", "baseUrl", "source", "hasKey", "credentialVersion", "roleCount"),
                services.getJSONObject(index).keySet(),
            )
        }
    }

    private fun roleSummary(summary: JSONObject, id: Long): JSONObject {
        val roles = summary.getJSONArray("roles")
        for (index in 0 until roles.length()) {
            val role = roles.getJSONObject(index)
            if (role.getLong("id") == id) return role
        }
        error("role $id not found in $summary")
    }

    private fun serviceSummary(summary: JSONObject, id: Long): JSONObject {
        val services = summary.getJSONArray("services")
        for (index in 0 until services.length()) {
            val service = services.getJSONObject(index)
            if (service.getLong("id") == id) return service
        }
        error("service $id not found in $summary")
    }

    private fun seedDefaultConfiguredStore(): ChatSettingsStore {
        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        return store()
    }

    @Test
    fun missingStateOnlySummaryAndSelectRoleSpecial() {
        val store = store()
        assertOnlyState(summary(store), "missing")
        assertNull(store.serviceSnapshot(1))
        assertOnlyState(JSONObject(store.recheckSettings()), "missing")
        assertFalse(settingsFile.exists())

        val result = JSONObject(store.selectRole(0, 0))
        assertTrue(result.getBoolean("ok"))
        assertEquals(setOf("ok", "summary"), result.keySet())
        assertOnlyState(result.getJSONObject("summary"), "missing")
        assertEquals("stale", selectError(store, 0, 1))
        assertEquals("role_not_found", selectError(store, 1, 0))
        assertEquals("stale", selectError(store, 1, 1))
        assertFalse(settingsFile.exists())
    }

    @Test
    fun missingStateIgnoresTemporaryFile() {
        tempFile.writeBytes(
            envelope(
                v2Json(
                    version = 9,
                    selected = 1,
                    roles = listOf(storedRole(0, serviceId = 1), storedRole(1, "阿禾", "moon", serviceId = 1)),
                    services = listOf(storedService(1)),
                ),
            ),
        )
        val store = store()
        assertOnlyState(summary(store), "missing")
        assertOnlyState(JSONObject(store.recheckSettings()), "missing")
        val select = JSONObject(store.selectRole(0, 0))
        assertTrue(select.getBoolean("ok"))
        assertOnlyState(select.getJSONObject("summary"), "missing")
        assertNull(store.serviceSnapshot(1))
        assertFalse(settingsFile.exists())
        assertTrue(tempFile.isFile)
    }

    @Test
    fun firstCreateFromMissingNormalizesAndSelectsNewRole() {
        val store = store()
        val key = "  sk-first-secret-123  "
        val summary = saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = null,
                    name = "  阿禾  ",
                    avatar = "moon",
                    rolePrompt = "  设定  ",
                    model = "  deepseek-flash  ",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceNew("https://API.Example.COM:443/v1/", key),
                ),
            ),
        )
        assertSummaryShape(summary)
        assertEquals(1, summary.getLong("settingsVersion"))
        assertEquals(1, summary.getLong("selectedRoleId"))
        assertTrue(summary.getBoolean("streamEnabled"))
        assertEquals("设定", summary.getString("selectedRolePrompt"))
        assertEquals(2, summary.getJSONArray("roles").length())
        val defaultRole = roleSummary(summary, 0)
        assertEquals("mina", defaultRole.getString("name"))
        assertEquals("sun", defaultRole.getString("avatar"))
        assertEquals("deepseek-flash", defaultRole.getString("model"))
        assertTrue(defaultRole.isNull("reasoningEffort"))
        assertTrue(defaultRole.isNull("serviceId"))
        assertFalse(defaultRole.getBoolean("configured"))
        val newRole = roleSummary(summary, 1)
        assertEquals("阿禾", newRole.getString("name"))
        assertEquals("moon", newRole.getString("avatar"))
        assertEquals("deepseek-flash", newRole.getString("model"))
        assertTrue(newRole.isNull("reasoningEffort"))
        assertEquals(1L, newRole.getLong("serviceId"))
        assertTrue(newRole.getBoolean("configured"))
        val service = serviceSummary(summary, 1)
        assertEquals("https://api.example.com/v1", service.getString("baseUrl"))
        assertEquals("https://api.example.com", service.getString("source"))
        assertTrue(service.getBoolean("hasKey"))
        assertEquals(1, service.getLong("credentialVersion"))
        assertEquals(1, service.getInt("roleCount"))

        val snapshot = store.serviceSnapshot(1)
        assertNotNull(snapshot)
        assertEquals("sk-first-secret-123", snapshot!!.apiKey)
        assertEquals("https://api.example.com/v1", snapshot.baseUrl)
        assertEquals("https://api.example.com", snapshot.source)
        assertEquals(1, snapshot.credentialVersion)
        assertNull(store.serviceSnapshot(0))
        assertNull(store.serviceSnapshot(2))

        val summaryText = store.summary()
        assertFalse(summaryText.contains("sk-first-secret-123"))
        assertFalse(summaryText.contains("api_key"))
        assertFalse(summaryText.contains("\"apiKey\""))
        val ciphertext = String(settingsFile.readBytes(), Charsets.ISO_8859_1)
        assertFalse(ciphertext.contains("sk-first-secret-123"))
        assertFalse(ciphertext.contains("deepseek-flash"))
        assertFalse(ciphertext.contains("api.example.com"))
        assertTrue(settingsFile.isFile)
        assertFalse(tempFile.exists())
        assertEquals(listOf(false), cipher.requireExistingCalls)
    }

    @Test
    fun defaultRoleConfiguredFirstStaysSelectedAndCannotReturnToNone() {
        val store = store()
        val summary = saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "mina",
                    avatar = "sun",
                    rolePrompt = "默认设定",
                    service = serviceNew("https://api.deepseek.com", "sk-default-key"),
                ),
            ),
        )
        assertEquals(1, summary.getLong("settingsVersion"))
        assertEquals(0L, summary.getLong("selectedRoleId"))
        assertEquals("默认设定", summary.getString("selectedRolePrompt"))
        assertEquals(1L, roleSummary(summary, 0).getLong("serviceId"))
        assertTrue(roleSummary(summary, 0).getBoolean("configured"))
        assertEquals(1, serviceSummary(summary, 1).getInt("roleCount"))

        val edited = saveOk(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = 0,
                    name = "小满",
                    avatar = "leaf",
                    rolePrompt = "改过的设定",
                    service = serviceExisting(1),
                ),
                streamEnabled = false,
            ),
        )
        assertEquals(2, edited.getLong("settingsVersion"))
        assertEquals(0L, edited.getLong("selectedRoleId"))
        assertEquals("小满", roleSummary(edited, 0).getString("name"))
        assertEquals("leaf", roleSummary(edited, 0).getString("avatar"))
        assertEquals("改过的设定", edited.getString("selectedRolePrompt"))
        assertFalse(edited.getBoolean("streamEnabled"))
        assertEquals("sk-default-key", store.serviceSnapshot(1)!!.apiKey)

        val before = settingsFile.readBytes()
        assertEquals(
            "service_required",
            saveError(
                store,
                saveRequest(
                    2,
                    roleDraft(
                        id = 0,
                        name = "小满",
                        avatar = "leaf",
                        rolePrompt = "改过的设定",
                        service = serviceNone(),
                    ),
                ),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
    }

    @Test
    fun createNonDefaultRoleOnMissingLeavesDefaultUnconfigured() {
        val store = store()
        val summary = saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = null,
                    name = "阿禾",
                    avatar = "moon",
                    service = serviceNew("https://api.example.com/v1", "sk-role-key"),
                ),
            ),
        )
        assertEquals(1, summary.getLong("settingsVersion"))
        assertEquals(1L, summary.getLong("selectedRoleId"))
        assertEquals(2, summary.getJSONArray("roles").length())
        assertFalse(roleSummary(summary, 0).getBoolean("configured"))
        assertTrue(roleSummary(summary, 0).isNull("serviceId"))
        assertTrue(roleSummary(summary, 1).getBoolean("configured"))
        assertEquals(1, serviceSummary(summary, 1).getInt("roleCount"))
    }

    @Test
    fun v1ReadMapsDefaultRoleAndServiceAndSelectWritesV2() {
        writePlaintext(
            v1Json(
                baseUrl = "https://api.deepseek.com",
                model = "deepseek-flash",
                apiKey = "sk-v1-secret",
                effort = "high",
                stream = false,
                prompt = "旧设定",
            ),
        )
        val store = store()
        val summary = summary(store)
        assertSummaryShape(summary)
        assertEquals(0, summary.getLong("settingsVersion"))
        assertEquals(0L, summary.getLong("selectedRoleId"))
        assertFalse(summary.getBoolean("streamEnabled"))
        assertEquals("旧设定", summary.getString("selectedRolePrompt"))
        val role = roleSummary(summary, 0)
        assertEquals("mina", role.getString("name"))
        assertEquals("sun", role.getString("avatar"))
        assertEquals("deepseek-flash", role.getString("model"))
        assertEquals("high", role.getString("reasoningEffort"))
        assertEquals(1L, role.getLong("serviceId"))
        assertTrue(role.getBoolean("configured"))
        val service = serviceSummary(summary, 1)
        assertEquals("https://api.deepseek.com", service.getString("baseUrl"))
        assertEquals("https://api.deepseek.com", service.getString("source"))
        assertEquals(1, service.getLong("credentialVersion"))
        assertEquals(1, service.getInt("roleCount"))
        val snapshot = store.serviceSnapshot(1)
        assertEquals("sk-v1-secret", snapshot!!.apiKey)
        assertEquals(1, snapshot.credentialVersion)
        assertNull(store.serviceSnapshot(2))
        assertEquals("role_not_found", selectError(store, 1, 0))

        val selected = selectOk(store, 0, 0)
        assertSummaryShape(selected)
        assertEquals(1, selected.getLong("settingsVersion"))
        assertEquals(0L, selected.getLong("selectedRoleId"))
        assertEquals("旧设定", selected.getString("selectedRolePrompt"))
        assertEquals("high", roleSummary(selected, 0).getString("reasoningEffort"))
        val stored = readPlaintextFile()
        assertEquals(2, stored.getInt("version"))
        assertEquals(1, stored.getLong("settings_version"))
        assertEquals(0, stored.getLong("selected_role_id"))
        assertEquals("sk-v1-secret", stored.getJSONArray("services").getJSONObject(0).getString("api_key"))
        assertEquals("stale", selectError(store, 0, 0))
        assertEquals("role_not_found", selectError(store, 1, 1))
        assertEquals("sk-v1-secret", store.serviceSnapshot(1)!!.apiKey)
    }

    @Test
    fun v1DefaultsAndInvalidStoredValuesFollowOldRules() {
        writePlaintext(
            v1Json(
                baseUrl = "https://api.example.com/v1",
                model = "m1",
                apiKey = "sk-v1-key",
                effort = "high",
            ),
        )
        val store = store()
        val summary = summary(store)
        assertSummaryShape(summary)
        assertEquals(0, summary.getLong("settingsVersion"))
        assertTrue(summary.getBoolean("streamEnabled"))
        assertEquals("", summary.getString("selectedRolePrompt"))
        assertTrue(roleSummary(summary, 0).isNull("reasoningEffort"))
        assertEquals("sk-v1-key", store.serviceSnapshot(1)!!.apiKey)

        writePlaintext(
            v1Json(
                baseUrl = "https://api.example.com/v1",
                model = "m1",
                apiKey = "sk-v1-key",
                effort = "max",
                stream = JSONObject.NULL,
                prompt = "\u0000bad",
            ),
        )
        val defaults = summary(store)
        assertTrue(defaults.getBoolean("streamEnabled"))
        assertEquals("", defaults.getString("selectedRolePrompt"))
        assertTrue(roleSummary(defaults, 0).isNull("reasoningEffort"))
    }

    @Test
    fun v1InvalidShapeAndEnvelopeAreUnreadable() {
        val store = store()
        val invalid = listOf(
            JSONObject().put("version", 1),
            JSONObject().put("version", 1).put("base_url", "http://api.example.com/v1").put("model", "m1").put("api_key", "k"),
            JSONObject().put("version", 1).put("base_url", "https://api.example.com/v1").put("model", "bad\nmodel").put("api_key", "k"),
            JSONObject().put("version", 1).put("base_url", "https://api.example.com/v1").put("model", "m1").put("api_key", ""),
            JSONObject().put("version", 1).put("base_url", "https://api.example.com/v1").put("model", "m1").put("api_key", "bad\nkey"),
            JSONObject().put("version", 1).put("base_url", 1).put("model", "m1").put("api_key", "k"),
        )
        for (json in invalid) {
            writePlaintext(json)
            val before = settingsFile.readBytes()
            assertOnlyState(summary(store), "unreadable")
            assertNull(store.serviceSnapshot(1))
            assertEquals("unreadable", saveError(store, saveRequest(0, roleDraft(id = 0, name = "mina", avatar = "sun"))))
            assertEquals("unreadable", selectError(store, 0, 0))
            assertTrue(before.contentEquals(settingsFile.readBytes()))
        }
    }

    @Test
    fun newerVersionAndCorruptFilesAreReportedWithoutOverwrite() {
        val store = store()
        writePlaintext(
            v2Json(
                topVersion = 3,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        val beforeNewer = settingsFile.readBytes()
        assertOnlyState(summary(store), "newer")
        assertNull(store.serviceSnapshot(1))
        assertOnlyState(JSONObject(store.recheckSettings()), "newer")
        assertEquals("newer", saveError(store, saveRequest(0, roleDraft(id = 0, name = "mina", avatar = "sun", service = serviceExisting(1)))))
        assertEquals("newer", selectError(store, 0, 0))
        assertTrue(beforeNewer.contentEquals(settingsFile.readBytes()))

        writePlaintext(
            v2Json(
                version = 2,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        val valid = settingsFile.readBytes()
        val badFiles = listOf(
            valid.copyOf().also { it[0] = (it[0].toInt() xor 1).toByte() },
            valid.copyOf().also { it[4] = 2 },
            valid.copyOf(8),
            "not an envelope".toByteArray(),
            valid.copyOf().also { it[it.lastIndex] = (it[it.lastIndex].toInt() xor 1).toByte() },
        )
        for (bytes in badFiles) {
            settingsFile.writeBytes(bytes)
            val before = settingsFile.readBytes()
            assertOnlyState(summary(store), "unreadable")
            assertNull(store.serviceSnapshot(1))
            assertEquals("unreadable", saveError(store, saveRequest(2, roleDraft(id = 0, name = "mina", avatar = "sun", service = serviceExisting(1)))))
            assertEquals("unreadable", selectError(store, 0, 2))
            assertTrue(before.contentEquals(settingsFile.readBytes()))
        }
        val dropped = cipher.generations
        cipher.dropKey()
        settingsFile.writeBytes(valid)
        assertOnlyState(summary(store), "unreadable")
        assertEquals("unreadable", saveError(store, saveRequest(2, roleDraft(id = 0, name = "mina", avatar = "sun", service = serviceExisting(1)))))
        assertEquals(dropped, cipher.generations)
    }

    @Test
    fun v2RoundTripSummaryServiceSnapshotAndSelectedPrompt() {
        val keyOfficial = "sk-official-secret-111"
        val keyCustom = "sk-custom-secret-222"
        writePlaintext(
            v2Json(
                version = 5,
                selected = 2,
                roles = listOf(
                    storedRole(0, prompt = "默认设定", serviceId = null),
                    storedRole(1, "阿禾", "moon", "甲的设定", 1, "deepseek-flash", "high"),
                    storedRole(2, "小满", "leaf", "乙的设定", 2, "custom-model", null),
                ),
                services = listOf(
                    storedService(1, "https://api.deepseek.com", keyOfficial, 2),
                    storedService(2, "https://api.example.com/v1", keyCustom, 3),
                ),
                stream = false,
            ),
        )
        val store = store()
        val summary = summary(store)
        assertSummaryShape(summary)
        assertEquals(5, summary.getLong("settingsVersion"))
        assertEquals(2L, summary.getLong("selectedRoleId"))
        assertFalse(summary.getBoolean("streamEnabled"))
        assertEquals("乙的设定", summary.getString("selectedRolePrompt"))
        val summaryText = summary.toString()
        assertFalse(summaryText.contains(keyOfficial))
        assertFalse(summaryText.contains(keyCustom))
        assertFalse(summaryText.contains("甲的设定"))
        assertFalse(summaryText.contains("默认设定"))
        assertFalse(summaryText.contains("api_key"))
        val defaultRole = roleSummary(summary, 0)
        assertTrue(defaultRole.isNull("serviceId"))
        assertFalse(defaultRole.getBoolean("configured"))
        val role1 = roleSummary(summary, 1)
        assertEquals("high", role1.getString("reasoningEffort"))
        assertEquals(1L, role1.getLong("serviceId"))
        assertTrue(role1.getBoolean("configured"))
        val role2 = roleSummary(summary, 2)
        assertTrue(role2.isNull("reasoningEffort"))
        assertEquals(2L, role2.getLong("serviceId"))
        assertTrue(role2.getBoolean("configured"))
        val service1 = serviceSummary(summary, 1)
        assertEquals("https://api.deepseek.com", service1.getString("baseUrl"))
        assertEquals("https://api.deepseek.com", service1.getString("source"))
        assertTrue(service1.getBoolean("hasKey"))
        assertEquals(2, service1.getLong("credentialVersion"))
        assertEquals(1, service1.getInt("roleCount"))
        val service2 = serviceSummary(summary, 2)
        assertEquals("https://api.example.com/v1", service2.getString("baseUrl"))
        assertEquals("https://api.example.com", service2.getString("source"))
        assertEquals(3, service2.getLong("credentialVersion"))
        assertEquals(1, service2.getInt("roleCount"))
        val snapshot1 = store.serviceSnapshot(1)!!
        assertEquals(keyOfficial, snapshot1.apiKey)
        assertEquals(2, snapshot1.credentialVersion)
        val snapshot2 = store.serviceSnapshot(2)!!
        assertEquals(keyCustom, snapshot2.apiKey)
        assertNull(store.serviceSnapshot(3))
    }

    @Test
    fun v2OptionalFieldDefaultsFollowReadSemantics() {
        writePlaintext(
            JSONObject()
                .put("version", 2)
                .put("selected_role_id", 0)
                .put(
                    "roles",
                    JSONArray(
                        listOf(
                            JSONObject()
                                .put("id", 0)
                                .put("name", "mina")
                                .put("avatar", "sun")
                                .put("model", "deepseek-flash")
                                .put("service_id", 1),
                        ),
                    ),
                )
                .put(
                    "services",
                    JSONArray(
                        listOf(
                            JSONObject()
                                .put("id", 1)
                                .put("base_url", "https://api.deepseek.com")
                                .put("api_key", "sk-default-key"),
                        ),
                    ),
                ),
        )
        val store = store()
        val summary = summary(store)
        assertSummaryShape(summary)
        assertEquals(0, summary.getLong("settingsVersion"))
        assertTrue(summary.getBoolean("streamEnabled"))
        assertEquals("", summary.getString("selectedRolePrompt"))
        val role = roleSummary(summary, 0)
        assertEquals("sun", role.getString("avatar"))
        assertTrue(role.isNull("reasoningEffort"))
        assertTrue(role.getBoolean("configured"))
        val service = serviceSummary(summary, 1)
        assertEquals("https://api.deepseek.com", service.getString("source"))
        assertEquals(1, service.getLong("credentialVersion"))
    }

    @Test
    fun v2StructureAnomaliesAreUnreadable() {
        fun base(): JSONObject = v2Json(
            version = 2,
            selected = 0,
            roles = listOf(storedRole(0, serviceId = 1), storedRole(1, "阿禾", "moon", serviceId = 1)),
            services = listOf(storedService(1)),
        )

        fun assertUnreadable(json: JSONObject) {
            writePlaintext(json)
            val before = settingsFile.readBytes()
            assertOnlyState(summary(store()), "unreadable")
            assertTrue(before.contentEquals(settingsFile.readBytes()))
        }

        val broken = mutableListOf<JSONObject>()
        broken += JSONObject(base().toString()).apply { put("settings_version", -1) }
        broken += JSONObject(base().toString()).apply { put("settings_version", "2") }
        broken += JSONObject(base().toString()).apply { remove("selected_role_id") }
        broken += JSONObject(base().toString()).apply { put("selected_role_id", 9) }
        broken += JSONObject(base().toString()).apply { remove("roles") }
        broken += JSONObject(base().toString()).apply { put("roles", JSONArray()) }
        broken += JSONObject(base().toString()).apply { put("roles", JSONObject()) }
        broken += JSONObject(base().toString()).apply { put("stream_enabled", "yes") }
        broken += JSONObject(base().toString()).apply { put("stream_enabled", JSONObject.NULL) }
        broken += JSONObject(base().toString()).apply {
            val roles = getJSONArray("roles")
            roles.getJSONObject(0).put("id", 1)
            roles.getJSONObject(1).put("id", 2)
        }
        broken += JSONObject(base().toString()).apply {
            val roles = getJSONArray("roles")
            roles.getJSONObject(1).put("id", 0)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("name", "mina")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("name", "   ")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("name", "a".repeat(21))
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("name", "a\nb")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("name", "a\u202Eb")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("avatar", "dog")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).remove("avatar")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).remove("service_id")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).remove("id")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("model", "")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("role_prompt", "bad\u0000prompt")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("role_prompt", "x".repeat(2001))
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("role_prompt", JSONObject.NULL)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("reasoning_effort", "super")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("model", "custom-model")
            getJSONArray("roles").getJSONObject(1).put("reasoning_effort", "high")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("service_id", 9)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").getJSONObject(1).put("service_id", JSONObject.NULL)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("id", 0)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").put(storedService(1, "https://api.deepseek.com/alt"))
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").put(storedService(2, "https://API.DEEPSEEK.COM:443/"))
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("source", "https://other.example.com")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("source", JSONObject.NULL)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("base_url", "http://api.deepseek.com")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("api_key", "")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).remove("api_key")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).remove("base_url")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).remove("id")
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("credential_version", 0)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("services").getJSONObject(0).put("credential_version", JSONObject.NULL)
        }
        broken += JSONObject(base().toString()).apply {
            getJSONArray("roles").put("not-object")
        }
        broken += JSONObject().put("version", 2).put("settings_version", 1).put("selected_role_id", 0)
            .put("roles", JSONArray(listOf(JSONObject().put("id", 0))))
            .put("services", JSONArray())
        for (json in broken) {
            writePlaintext(json)
            val store = store()
            assertOnlyState(summary(store), "unreadable")
            assertNull(store.serviceSnapshot(1))
        }
    }

    @Test
    fun saveRejectsStateVersionTargetAndNameErrorsInOrder() {
        writePlaintext(
            v2Json(
                version = 5,
                selected = 1,
                roles = listOf(
                    storedRole(0, serviceId = 1),
                    storedRole(1, "阿禾", "moon", serviceId = 1),
                ),
                services = listOf(storedService(1)),
            ),
        )
        val seeded = store()
        val before = settingsFile.readBytes()

        assertEquals(
            "stale",
            saveError(seeded, saveRequest(4, roleDraft(id = 1, name = "", service = serviceExisting(9)))),
        )
        assertEquals(
            "role_not_found",
            saveError(seeded, saveRequest(5, roleDraft(id = 0, name = "", service = serviceExisting(9)))),
        )
        assertEquals(
            "role_not_found",
            saveError(seeded, saveRequest(5, roleDraft(id = 9, name = "阿禾", service = serviceExisting(1)))),
        )
        for (badName in listOf("", "   ", "a".repeat(21), "a\nb", "a\rb", "a\tb", "a\u0000b", "a\u202Eb", "a\u2066b", "a\u200Eb", "a\u061Cb")) {
            assertEquals(
                "name_invalid",
                saveError(
                    seeded,
                    saveRequest(
                        5,
                        roleDraft(id = 1, name = badName, avatar = "dog", service = serviceExisting(9)),
                    ),
                ),
            )
        }
        assertEquals(
            "name_duplicate",
            saveError(seeded, saveRequest(5, roleDraft(id = 1, name = "mina", service = serviceExisting(1)))),
        )
        assertEquals(
            "name_duplicate",
            saveError(seeded, saveRequest(5, roleDraft(id = null, name = "  mina  ", service = serviceExisting(1)))),
        )
        assertEquals(
            "invalid",
            saveError(seeded, saveRequest(5, roleDraft(id = 1, name = "阿禾", avatar = "dog", service = serviceExisting(1)))),
        )
        assertEquals(
            "service_required",
            saveError(seeded, saveRequest(5, roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceNone()))),
        )
        assertEquals(
            "service_required",
            saveError(seeded, saveRequest(5, roleDraft(id = null, name = "新角色", avatar = "moon", service = serviceNone()))),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertEquals(5, summary(seeded).getLong("settingsVersion"))

        val ok = saveOk(
            seeded,
            saveRequest(
                5,
                roleDraft(
                    id = 1,
                    name = "  阿禾  ",
                    avatar = "star",
                    rolePrompt = "",
                    model = "deepseek-flash",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(6, ok.getLong("settingsVersion"))
        assertEquals("阿禾", roleSummary(ok, 1).getString("name"))
        assertEquals("star", roleSummary(ok, 1).getString("avatar"))
        assertEquals(1L, ok.getLong("selectedRoleId"))
    }

    @Test
    fun saveRejectsServiceKeyModelReasoningStreamAndPromptErrorsInOrder() {
        writePlaintext(
            v2Json(
                version = 7,
                selected = 1,
                roles = listOf(
                    storedRole(0, serviceId = 1),
                    storedRole(1, "阿禾", "moon", serviceId = 2),
                ),
                services = listOf(
                    storedService(1, "https://api.deepseek.com", "sk-official"),
                    storedService(2, "https://api.example.com/v1", "sk-custom"),
                ),
            ),
        )
        val store = store()
        val before = settingsFile.readBytes()

        assertEquals(
            "service_not_found",
            saveError(store, saveRequest(7, roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(9)))),
        )
        assertEquals(
            "service_duplicate",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNew("https://API.DEEPSEEK.COM:443/", "sk-new"),
                    ),
                ),
            ),
        )
        assertEquals(
            "service_duplicate",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNew("https://api.deepseek.com/", apiKey = JSONObject.NULL),
                    ),
                ),
            ),
        )
        assertEquals(
            "invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNew("http://api.example.com/v2", "sk-new"),
                    ),
                ),
            ),
        )
        for (newService in listOf(
            serviceNew("https://api.example.com/v2", JSONObject.NULL, JSONObject.NULL),
            serviceNew("https://api.example.com/v2", "   ", JSONObject.NULL),
            serviceNew("https://api.example.com/v2", JSONObject.NULL, 9L),
            serviceNew("https://api.example.com/v2", JSONObject.NULL, 1L),
        )) {
            assertEquals(
                "key_required",
                saveError(store, saveRequest(7, roleDraft(id = 1, name = "阿禾", avatar = "moon", service = newService))),
            )
        }
        assertEquals(
            "invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNew("https://api.example.com/v2", "k".repeat(4097)),
                    ),
                ),
            ),
        )
        assertEquals(
            "service_not_found",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(2)),
                    updateServiceKey = updateKey(9, "sk-new"),
                ),
            ),
        )
        for (badKey in listOf(JSONObject.NULL, "", "   ")) {
            assertEquals(
                "key_required",
                saveError(
                    store,
                    saveRequest(
                        7,
                        roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(2)),
                        updateServiceKey = updateKey(1, badKey),
                    ),
                ),
            )
        }
        assertEquals(
            "key_required",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(2)),
                    updateServiceKey = updateKey(1, missing),
                ),
            ),
        )
        assertEquals(
            "invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(2)),
                    updateServiceKey = updateKey(1, "bad\nkey"),
                ),
            ),
        )
        for (badModel in listOf("", " ", "a".repeat(201), "bad\nmodel")) {
            assertEquals(
                "invalid",
                saveError(
                    store,
                    saveRequest(
                        7,
                        roleDraft(
                            id = 1,
                            name = "阿禾",
                            avatar = "moon",
                            model = badModel,
                            service = serviceExisting(2),
                        ),
                    ),
                ),
            )
        }
        for (badEffort in listOf("super", "", "high")) {
            assertEquals(
                "invalid",
                saveError(
                    store,
                    saveRequest(
                        7,
                        roleDraft(
                            id = 1,
                            name = "阿禾",
                            avatar = "moon",
                            model = "custom-model",
                            reasoningEffort = badEffort,
                            service = serviceExisting(2),
                        ),
                    ),
                ),
            )
        }
        assertEquals(
            "invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        model = "deepseek-flash",
                        reasoningEffort = missing,
                        service = serviceExisting(1),
                    ),
                ),
            ),
        )
        for (badStream in listOf("yes", JSONObject.NULL)) {
            assertEquals(
                "invalid",
                saveError(
                    store,
                    saveRequest(
                        7,
                        roleDraft(id = 1, name = "阿禾", avatar = "moon", service = serviceExisting(2)),
                        streamEnabled = badStream,
                    ),
                ),
            )
        }
        assertEquals(
            "role_too_long",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        rolePrompt = "x".repeat(2001),
                        service = serviceExisting(2),
                    ),
                ),
            ),
        )
        for (badPrompt in listOf(JSONObject.NULL, "bad\u0000prompt")) {
            assertEquals(
                "role_invalid",
                saveError(
                    store,
                    saveRequest(
                        7,
                        roleDraft(
                            id = 1,
                            name = "阿禾",
                            avatar = "moon",
                            rolePrompt = badPrompt,
                            service = serviceExisting(2),
                        ),
                    ),
                ),
            )
        }
        assertEquals(
            "role_invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(id = 1, name = "阿禾", avatar = "moon", rolePrompt = missing, service = serviceExisting(2)),
                ),
            ),
        )
        assertEquals(
            "invalid",
            saveError(
                store,
                saveRequest(
                    7,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        rolePrompt = "x".repeat(2001),
                        service = serviceExisting(2),
                    ),
                    streamEnabled = "yes",
                ),
            ),
        )
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertEquals(7, summary(store).getLong("settingsVersion"))
    }

    @Test
    fun createEditRoleSelectAndServiceKeyUpdatesAreAtomic() {
        val store = seedDefaultConfiguredStore()
        val created = saveOk(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = null,
                    name = "😀".repeat(20),
                    avatar = "star",
                    rolePrompt = "甲设定",
                    model = "deepseek-flash",
                    reasoningEffort = "max",
                    service = serviceExisting(1),
                ),
                streamEnabled = false,
            ),
        )
        assertEquals(2, created.getLong("settingsVersion"))
        assertEquals(1L, created.getLong("selectedRoleId"))
        assertFalse(created.getBoolean("streamEnabled"))
        assertEquals("甲设定", created.getString("selectedRolePrompt"))
        assertEquals("max", roleSummary(created, 1).getString("reasoningEffort"))
        assertEquals(1L, roleSummary(created, 1).getLong("serviceId"))
        assertEquals(2, serviceSummary(created, 1).getInt("roleCount"))

        val edited = saveOk(
            store,
            saveRequest(
                2,
                roleDraft(
                    id = 1,
                    name = "阿禾",
                    avatar = "leaf",
                    rolePrompt = "乙设定",
                    model = "deepseek-flash",
                    reasoningEffort = "low",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(3, edited.getLong("settingsVersion"))
        assertEquals(1L, edited.getLong("selectedRoleId"))
        assertEquals("阿禾", roleSummary(edited, 1).getString("name"))
        assertEquals("leaf", roleSummary(edited, 1).getString("avatar"))
        assertEquals("乙设定", edited.getString("selectedRolePrompt"))
        assertEquals("low", roleSummary(edited, 1).getString("reasoningEffort"))
        assertEquals(2, serviceSummary(edited, 1).getInt("roleCount"))
        assertFalse(edited.getBoolean("streamEnabled"))

        val newServiceRole = saveOk(
            store,
            saveRequest(
                3,
                roleDraft(
                    id = null,
                    name = "小满",
                    avatar = "sun",
                    rolePrompt = "丙设定",
                    model = "custom-model",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceNew("https://api.example.com/v1", "sk-custom-key"),
                ),
            ),
        )
        assertEquals(4, newServiceRole.getLong("settingsVersion"))
        assertEquals(2L, newServiceRole.getLong("selectedRoleId"))
        assertEquals(3, newServiceRole.getJSONArray("roles").length())
        assertEquals(2, newServiceRole.getJSONArray("services").length())
        assertEquals(2L, roleSummary(newServiceRole, 2).getLong("serviceId"))
        assertTrue(roleSummary(newServiceRole, 2).getBoolean("configured"))
        assertEquals(2, serviceSummary(newServiceRole, 1).getInt("roleCount"))
        assertEquals(1, serviceSummary(newServiceRole, 2).getInt("roleCount"))
        assertEquals("https://api.example.com/v1", serviceSummary(newServiceRole, 2).getString("baseUrl"))
        assertEquals("https://api.example.com", serviceSummary(newServiceRole, 2).getString("source"))
        assertEquals(1, serviceSummary(newServiceRole, 2).getLong("credentialVersion"))
        assertEquals("sk-custom-key", store.serviceSnapshot(2)!!.apiKey)

        val withRotatedKey = saveOk(
            store,
            saveRequest(
                4,
                roleDraft(
                    id = 2,
                    name = "小满",
                    avatar = "sun",
                    rolePrompt = "丙设定",
                    model = "custom-model",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceExisting(2),
                ),
                updateServiceKey = updateKey(1, "sk-rotated"),
            ),
        )
        assertEquals(5, withRotatedKey.getLong("settingsVersion"))
        assertEquals(2L, withRotatedKey.getLong("selectedRoleId"))
        assertEquals(2, serviceSummary(withRotatedKey, 1).getLong("credentialVersion"))
        assertEquals(2, serviceSummary(withRotatedKey, 1).getInt("roleCount"))
        assertEquals("sk-rotated", store.serviceSnapshot(1)!!.apiKey)
        assertEquals(2, store.serviceSnapshot(1)!!.credentialVersion)
        assertEquals("sk-custom-key", store.serviceSnapshot(2)!!.apiKey)
        assertEquals("sk-custom-key", store.serviceSnapshot(2)!!.apiKey)
        assertNull(store.serviceSnapshot(3))

        val selected = selectOk(store, 1, 5)
        assertEquals(6, selected.getLong("settingsVersion"))
        assertEquals(1L, selected.getLong("selectedRoleId"))
        assertEquals("乙设定", selected.getString("selectedRolePrompt"))
        assertFalse(selected.getBoolean("streamEnabled"))
        assertEquals("阿禾", roleSummary(selected, 1).getString("name"))
        assertEquals("low", roleSummary(selected, 1).getString("reasoningEffort"))
        assertEquals("stale", selectError(store, 2, 5))
        assertEquals("role_not_found", selectError(store, 9, 6))
        assertEquals(
            "role_not_found",
            saveError(
                store,
                saveRequest(
                    6,
                    roleDraft(id = 0, name = "mina", avatar = "sun", service = serviceExisting(1)),
                ),
            ),
        )
        assertEquals(
            "stale",
            saveError(
                store,
                saveRequest(
                    5,
                    roleDraft(id = 1, name = "新名", avatar = "moon", service = serviceExisting(1)),
                ),
            ),
        )
    }

    @Test
    fun unconfiguredDefaultAllowsNoServiceAndConfiguredRoleCannotReturnToNone() {
        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = null)),
                services = emptyList(),
            ),
        )
        val store = store()
        val saved = saveOk(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = 0,
                    name = "小满",
                    avatar = "moon",
                    rolePrompt = "默认设定",
                    model = "deepseek-flash",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceNone(),
                ),
            ),
        )
        assertEquals(2, saved.getLong("settingsVersion"))
        assertEquals(0L, saved.getLong("selectedRoleId"))
        assertEquals("小满", roleSummary(saved, 0).getString("name"))
        assertTrue(roleSummary(saved, 0).isNull("serviceId"))
        assertFalse(roleSummary(saved, 0).getBoolean("configured"))
        assertEquals("默认设定", saved.getString("selectedRolePrompt"))
        assertEquals(0, saved.getJSONArray("services").length())

        val created = saveOk(
            store,
            saveRequest(
                2,
                roleDraft(
                    id = null,
                    name = "阿禾",
                    avatar = "moon",
                    service = serviceNew("https://api.example.com/v1", "sk-key"),
                ),
            ),
        )
        assertEquals(3, created.getLong("settingsVersion"))
        assertEquals(1L, created.getLong("selectedRoleId"))
        assertTrue(roleSummary(created, 0).isNull("serviceId"))
        assertFalse(roleSummary(created, 0).getBoolean("configured"))
        assertEquals(1, serviceSummary(created, 1).getInt("roleCount"))

        assertEquals(
            "service_required",
            saveError(
                store,
                saveRequest(
                    3,
                    roleDraft(
                        id = 1,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNone(),
                    ),
                ),
            ),
        )
        val configuredDefault = saveOk(
            store,
            saveRequest(
                3,
                roleDraft(
                    id = 1,
                    name = "阿禾",
                    avatar = "moon",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(4, configuredDefault.getLong("settingsVersion"))
        val selectedDefault = selectOk(store, 0, 4)
        assertEquals(5, selectedDefault.getLong("settingsVersion"))
        val configured = saveOk(
            store,
            saveRequest(
                5,
                roleDraft(
                    id = 0,
                    name = "小满",
                    avatar = "moon",
                    rolePrompt = "默认设定",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(6, configured.getLong("settingsVersion"))
        assertTrue(roleSummary(configured, 0).getBoolean("configured"))
        assertEquals(
            "service_required",
            saveError(
                store,
                saveRequest(
                    6,
                    roleDraft(
                        id = 0,
                        name = "小满",
                        avatar = "moon",
                        rolePrompt = "默认设定",
                        service = serviceNone(),
                    ),
                ),
            ),
        )
    }

    @Test
    fun serviceReuseCopiesKeyAndIsIndependentFromSourceUpdates() {
        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1, "https://api.deepseek.com", "sk-source-key", 1)),
            ),
        )
        val store = store()
        val created = saveOk(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = null,
                    name = "阿禾",
                    avatar = "moon",
                    service = serviceNew(
                        "https://api.deepseek.com/alt",
                        apiKey = JSONObject.NULL,
                        reuseFromServiceId = 1L,
                    ),
                ),
            ),
        )
        assertEquals(2, created.getLong("settingsVersion"))
        assertEquals(1L, created.getLong("selectedRoleId"))
        val reused = store.serviceSnapshot(2)!!
        assertEquals("sk-source-key", reused.apiKey)
        assertEquals("https://api.deepseek.com/alt", reused.baseUrl)
        assertEquals("https://api.deepseek.com", reused.source)
        assertEquals(1, reused.credentialVersion)
        assertEquals(1, serviceSummary(created, 1).getLong("credentialVersion"))
        assertEquals(1, serviceSummary(created, 2).getLong("credentialVersion"))
        assertEquals(1, serviceSummary(created, 1).getInt("roleCount"))
        assertEquals(1, serviceSummary(created, 2).getInt("roleCount"))

        val updated = saveOk(
            store,
            saveRequest(
                2,
                roleDraft(
                    id = 1,
                    name = "阿禾",
                    avatar = "moon",
                    service = serviceExisting(2),
                ),
                updateServiceKey = updateKey(1, "sk-source-new"),
            ),
        )
        assertEquals(3, updated.getLong("settingsVersion"))
        assertEquals("sk-source-new", store.serviceSnapshot(1)!!.apiKey)
        assertEquals(2, store.serviceSnapshot(1)!!.credentialVersion)
        assertEquals("sk-source-key", store.serviceSnapshot(2)!!.apiKey)
        assertEquals(1, store.serviceSnapshot(2)!!.credentialVersion)
    }

    @Test
    fun v1SaveMigratesToV2AndPreservesLegacyFields() {
        writePlaintext(
            v1Json(
                baseUrl = "https://api.deepseek.com",
                model = "deepseek-flash",
                apiKey = "sk-v1-secret",
                effort = "high",
                stream = false,
                prompt = "旧设定",
            ),
        )
        val store = store()
        val migrated = saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = null,
                    name = "阿禾",
                    avatar = "moon",
                    rolePrompt = "新设定",
                    model = "deepseek-flash",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceNew("https://api.example.com/v1", "sk-new-key"),
                ),
            ),
        )
        assertEquals(1, migrated.getLong("settingsVersion"))
        assertEquals(1L, migrated.getLong("selectedRoleId"))
        assertFalse(migrated.getBoolean("streamEnabled"))
        assertEquals("新设定", migrated.getString("selectedRolePrompt"))
        val defaultRole = roleSummary(migrated, 0)
        assertEquals("mina", defaultRole.getString("name"))
        assertEquals("旧设定", storedRolePrompt(migrated, 0))
        assertEquals("high", defaultRole.getString("reasoningEffort"))
        assertEquals(1L, defaultRole.getLong("serviceId"))
        assertEquals(2L, roleSummary(migrated, 1).getLong("serviceId"))
        assertEquals(1, serviceSummary(migrated, 1).getLong("credentialVersion"))
        assertEquals(1, serviceSummary(migrated, 2).getLong("credentialVersion"))
        assertEquals("sk-v1-secret", store.serviceSnapshot(1)!!.apiKey)
        assertEquals("sk-new-key", store.serviceSnapshot(2)!!.apiKey)
        assertEquals("https://api.deepseek.com", serviceSummary(migrated, 1).getString("baseUrl"))
        assertEquals("https://api.example.com/v1", serviceSummary(migrated, 2).getString("baseUrl"))
        val stored = readPlaintextFile()
        assertEquals(2, stored.getInt("version"))
        assertEquals(1, stored.getLong("settings_version"))
        assertEquals(2, stored.getJSONArray("roles").length())
    }

    private fun storedRolePrompt(summary: JSONObject, id: Long): String {
        val role = roleSummary(summary, id)
        assertEquals(id, role.getLong("id"))
        return if (id == summary.getLong("selectedRoleId")) {
            summary.getString("selectedRolePrompt")
        } else {
            // 摘要只给当前选中角色设定；直接读取加密文件确认旧角色设定保留。
            val roles = readPlaintextFile().getJSONArray("roles")
            var result = ""
            for (index in 0 until roles.length()) {
                val obj = roles.getJSONObject(index)
                if (obj.getLong("id") == id) result = obj.getString("role_prompt")
            }
            result
        }
    }

    @Test
    fun writeFailuresAreKnownStorageAndKeepOldFile() {
        var failWrite = false
        var corruptWrite = false
        var failAfterTemp = false
        var writeDifferentValid = false
        val customStore = store(
            writer = { target, bytes ->
                if (failWrite) throw IOException("disk full")
                if (writeDifferentValid) {
                    writeSettingsTemp(
                        target,
                        envelope(
                            v2Json(
                                version = 99,
                                roles = listOf(storedRole(0, serviceId = 1)),
                                services = listOf(storedService(1)),
                            ),
                        ),
                    )
                } else if (failAfterTemp) {
                    writeSettingsTemp(target, bytes)
                    throw IOException("after temp")
                } else if (corruptWrite) {
                    val broken = bytes.copyOf()
                    broken[broken.lastIndex] = (broken[broken.lastIndex].toInt() xor 1).toByte()
                    writeSettingsTemp(target, broken)
                } else {
                    writeSettingsTemp(target, bytes)
                }
            },
        )
        val first = saveOk(
            customStore,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "mina",
                    avatar = "sun",
                    service = serviceNew("https://api.deepseek.com", "sk-old-key"),
                ),
            ),
        )
        assertEquals(1, first.getLong("settingsVersion"))
        val before = settingsFile.readBytes()
        val edit = saveRequest(
            1,
            roleDraft(
                id = 0,
                name = "新名",
                avatar = "moon",
                rolePrompt = "新设定",
                service = serviceExisting(1),
            ),
        )
        failWrite = true
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertEquals("mina", roleSummary(summary(customStore), 0).getString("name"))
        assertEquals("sk-old-key", customStore.serviceSnapshot(1)!!.apiKey)

        failWrite = false
        corruptWrite = true
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())

        corruptWrite = false
        failAfterTemp = true
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        failAfterTemp = false

        writeDifferentValid = true
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        writeDifferentValid = false

        cipher.failNextEncrypt = true
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))

        assertTrue(tempFile.mkdirs())
        assertEquals("storage", saveError(customStore, edit))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        if (tempFile.exists()) tempFile.delete()
        assertFalse(tempFile.exists())
        val ok = saveOk(customStore, edit)
        assertEquals(2, ok.getLong("settingsVersion"))
        assertEquals("新名", roleSummary(ok, 0).getString("name"))

        val missingDir = File(temp.root, "missing")
        val missingStore = ChatSettingsStore(
            dir = missingDir,
            cipher = cipher,
            writer = { _, _ -> throw IOException("write failed") },
        )
        assertEquals(
            "storage",
            saveError(
                missingStore,
                saveRequest(
                    0,
                    roleDraft(
                        id = null,
                        name = "阿禾",
                        avatar = "moon",
                        service = serviceNew("https://api.example.com/v1", "sk-key"),
                    ),
                ),
            ),
        )
        assertFalse(File(missingDir, ChatSettingsStore.SETTINGS_FILE).exists())
    }

    @Test
    fun replaceFailureIsUnknownAndDoesNotOverwrite() {
        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(storedRole(0, name = "旧名", serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        val before = settingsFile.readBytes()
        val store = store(replacer = { _, _ -> throw IOException("replace failed") })
        val result = saveResult(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = 0,
                    name = "新名",
                    avatar = "moon",
                    rolePrompt = "新设定",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertFalse(result.getBoolean("ok"))
        assertEquals("unknown", result.getString("error"))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        assertEquals("旧名", roleSummary(summary(store()), 0).getString("name"))
    }

    @Test
    fun dirSyncFailureIsUnknownLeavesReplacementAndRecheckSurvives() {
        var failDirSync = false
        val store = store(
            dirSync = { dir ->
                if (failDirSync) throw IOException("dir sync failed")
                syncSettingsDirectory(dir)
            },
        )
        saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "mina",
                    avatar = "sun",
                    service = serviceNew("https://api.deepseek.com", "sk-old-key"),
                ),
            ),
        )
        failDirSync = true
        val result = saveResult(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = 0,
                    name = "小满",
                    avatar = "moon",
                    rolePrompt = "新设定",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertFalse(result.getBoolean("ok"))
        assertEquals("unknown", result.getString("error"))
        val replaced = readPlaintextFile()
        assertEquals(2, replaced.getLong("settings_version"))
        assertEquals("小满", replaced.getJSONArray("roles").getJSONObject(0).getString("name"))
        assertEquals("sk-old-key", replaced.getJSONArray("services").getJSONObject(0).getString("api_key"))
        assertFalse(tempFile.exists())

        val reader = store()
        assertEquals(2, summary(reader).getLong("settingsVersion"))
        assertEquals("小满", roleSummary(summary(reader), 0).getString("name"))
        failDirSync = false
        val rechecked = JSONObject(store.recheckSettings())
        assertEquals("ok", rechecked.getString("state"))
        assertEquals(2, rechecked.getLong("settingsVersion"))
        assertEquals("小满", roleSummary(rechecked, 0).getString("name"))
        assertFalse(tempFile.exists())

        // 首次保存只有替换后目录同步失败，结果不明但正式文件已是新 v2，重新核实可恢复。
        val freshDir = File(temp.root, "fresh")
        var failFresh = true
        val freshStore = ChatSettingsStore(
            dir = freshDir,
            cipher = cipher,
            dirSync = { dir ->
                if (failFresh) throw IOException("dir sync failed")
                syncSettingsDirectory(dir)
            },
        )
        val freshResult = saveResult(
            freshStore,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "mina",
                    avatar = "sun",
                    service = serviceNew("https://api.deepseek.com", "sk-fresh"),
                ),
            ),
        )
        assertEquals("unknown", freshResult.getString("error"))
        assertTrue(File(freshDir, ChatSettingsStore.SETTINGS_FILE).isFile)
        failFresh = false
        val freshRecheck = JSONObject(freshStore.recheckSettings())
        assertEquals("ok", freshRecheck.getString("state"))
        assertEquals(1, freshRecheck.getLong("settingsVersion"))
    }

    @Test
    fun recheckSyncsFileAndDirectoryAndDoesNotUseTemp() {
        val store = store()
        saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "mina",
                    avatar = "sun",
                    service = serviceNew("https://api.deepseek.com", "sk-key"),
                ),
            ),
        )
        val before = settingsFile.readBytes()
        var failFileSync = false
        var failDirSync = false
        val checker = store(
            dirSync = { dir ->
                if (failDirSync) throw IOException("dir sync")
                syncSettingsDirectory(dir)
            },
            fileSync = { file ->
                if (failFileSync) throw IOException("file sync")
                syncSettingsFile(file)
            },
        )
        failFileSync = true
        assertOnlyState(JSONObject(checker.recheckSettings()), "unreadable")
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        failFileSync = false
        failDirSync = true
        assertOnlyState(JSONObject(checker.recheckSettings()), "unreadable")
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        failDirSync = false
        val ok = JSONObject(checker.recheckSettings())
        assertSummaryShape(ok)
        assertEquals("ok", ok.getString("state"))
        assertTrue(before.contentEquals(settingsFile.readBytes()))

        settingsFile.delete()
        tempFile.writeBytes(envelope(v2Json(roles = listOf(storedRole(0, serviceId = 1)), services = listOf(storedService(1)))))
        val tempBefore = tempFile.readBytes()
        val missing = JSONObject(checker.recheckSettings())
        assertOnlyState(missing, "missing")
        assertFalse(settingsFile.exists())
        assertTrue(tempBefore.contentEquals(tempFile.readBytes()))
    }

    @Test
    fun readOnlyQueriesDoNotWrite() {
        writePlaintext(
            v2Json(
                version = 3,
                selected = 0,
                roles = listOf(storedRole(0, prompt = "当前设定", serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        val store = store()
        val before = settingsFile.readBytes()
        repeat(3) {
            val summary = summary(store)
            assertSummaryShape(summary)
            assertEquals("当前设定", summary.getString("selectedRolePrompt"))
            assertNotNull(store.serviceSnapshot(1))
            assertNull(store.serviceSnapshot(2))
            val rechecked = JSONObject(store.recheckSettings())
            assertSummaryShape(rechecked)
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
    }

    @Test
    fun concurrentSavesWithSameVersionOneStale() {
        val store = seedDefaultConfiguredStore()
        val ready = CountDownLatch(2)
        val start = CountDownLatch(1)
        val results = CopyOnWriteArrayList<JSONObject>()
        val requestA = saveRequest(
            1,
            roleDraft(id = 0, name = "甲", avatar = "sun", service = serviceExisting(1)),
        )
        val requestB = saveRequest(
            1,
            roleDraft(id = 0, name = "乙", avatar = "moon", service = serviceExisting(1)),
        )
        val threads = listOf(requestA, requestB).map { request ->
            Thread {
                ready.countDown()
                start.await(5, TimeUnit.SECONDS)
                results += JSONObject(store.save(request))
            }.also { it.start() }
        }
        assertTrue(ready.await(5, TimeUnit.SECONDS))
        start.countDown()
        threads.forEach { it.join(5_000) }
        assertEquals(2, results.size)
        assertEquals(1, results.count { it.getBoolean("ok") })
        assertEquals(1, results.count { !it.getBoolean("ok") && it.getString("error") == "stale" })
        val finalSummary = summary(store)
        assertEquals(2, finalSummary.getLong("settingsVersion"))
        val name = roleSummary(finalSummary, 0).getString("name")
        assertTrue(name == "甲" || name == "乙")
        assertEquals("sk-default-key", store.serviceSnapshot(1)!!.apiKey)
    }

    @Test
    fun upgradeFromV1IsNotReimportedAfterSave() {
        writePlaintext(
            v1Json(
                baseUrl = "https://api.deepseek.com",
                model = "deepseek-flash",
                apiKey = "sk-v1-key",
                stream = true,
                prompt = "旧设定",
            ),
        )
        val store = store()
        val migrated = saveOk(
            store,
            saveRequest(
                0,
                roleDraft(
                    id = 0,
                    name = "阿禾",
                    avatar = "moon",
                    rolePrompt = "新设定",
                    service = serviceExisting(1),
                ),
                streamEnabled = false,
            ),
        )
        assertEquals(1, migrated.getLong("settingsVersion"))
        assertEquals("阿禾", roleSummary(migrated, 0).getString("name"))
        assertEquals("新设定", migrated.getString("selectedRolePrompt"))
        assertFalse(migrated.getBoolean("streamEnabled"))
        assertEquals("sk-v1-key", store.serviceSnapshot(1)!!.apiKey)
        val first = settingsFile.readBytes()
        // 已是 v2，后续读取不再重新导入 v1 字段。
        assertEquals("阿禾", roleSummary(summary(store), 0).getString("name"))
        assertTrue(first.contentEquals(settingsFile.readBytes()))
    }

    @Test
    fun profileReadStatesMissingV1V2NewerUnreadableAndTempIgnored() {
        val store = store()
        assertOnlyState(profileRead(store), "missing")
        assertFalse(settingsFile.exists())

        tempFile.writeBytes(
            envelope(
                v2Json(
                    version = 1,
                    roles = listOf(storedRole(0, serviceId = 1)),
                    services = listOf(storedService(1)),
                ).put("profile", "临时档案不应读取"),
            ),
        )
        assertOnlyState(profileRead(store), "missing")
        assertFalse(settingsFile.exists())
        assertTrue(tempFile.isFile)
        assertTrue(tempFile.delete())

        writePlaintext(
            v1Json(
                baseUrl = "https://api.deepseek.com",
                model = "deepseek-flash",
                apiKey = "sk-v1-key",
            ),
        )
        val v1 = profileRead(store)
        assertEquals(setOf("state", "profile"), v1.keySet())
        assertEquals("ok", v1.getString("state"))
        assertEquals("", v1.getString("profile"))

        writePlaintext(
            v2Json(
                version = 2,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        val missingField = profileRead(store)
        assertEquals(setOf("state", "profile"), missingField.keySet())
        assertEquals("ok", missingField.getString("state"))
        assertEquals("", missingField.getString("profile"))

        writePlaintext(
            v2Json(
                topVersion = 3,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ),
        )
        assertOnlyState(profileRead(store), "newer")
        settingsFile.writeBytes("not an envelope".toByteArray())
        assertOnlyState(profileRead(store), "unreadable")
    }

    @Test
    fun saveProfileMissingCreatesDefaultAndNormalizesAndClears() {
        val store = store()
        val raw = "  我叫小林；\n\t不吃辣\u2028喜欢安静  "
        val summary = saveProfileOk(store, raw)
        assertSummaryShape(summary)
        assertEquals(1, summary.getLong("settingsVersion"))
        assertEquals(0L, summary.getLong("selectedRoleId"))
        assertTrue(summary.getBoolean("streamEnabled"))
        assertEquals("", summary.getString("selectedRolePrompt"))
        assertEquals(1, summary.getJSONArray("roles").length())
        val defaultRole = roleSummary(summary, 0)
        assertEquals("mina", defaultRole.getString("name"))
        assertTrue(defaultRole.isNull("serviceId"))
        assertFalse(defaultRole.getBoolean("configured"))
        assertEquals(0, summary.getJSONArray("services").length())
        val summaryText = summary.toString()
        assertFalse(summaryText.contains("profile"))
        assertFalse(summaryText.contains("我叫小林"))
        assertFalse(summaryText.contains("api_key"))

        val read = profileRead(store)
        assertEquals(setOf("state", "profile"), read.keySet())
        assertEquals("ok", read.getString("state"))
        assertEquals("我叫小林；\n\t不吃辣\u2028喜欢安静", read.getString("profile"))
        assertTrue(settingsFile.isFile)
        assertFalse(tempFile.exists())
        assertEquals(listOf(false), cipher.requireExistingCalls)
        val stored = readPlaintextFile()
        assertEquals(2, stored.getInt("version"))
        assertEquals(1, stored.getLong("settings_version"))
        assertEquals("我叫小林；\n\t不吃辣\u2028喜欢安静", stored.getString("profile"))
        assertEquals(0L, stored.getJSONArray("roles").getJSONObject(0).getLong("id"))
        assertTrue(stored.getJSONArray("roles").getJSONObject(0).isNull("service_id"))
        assertNull(store.serviceSnapshot(1))

        val cleared = saveProfileOk(store, " \t\n\u3000 ")
        assertSummaryShape(cleared)
        assertEquals(2, cleared.getLong("settingsVersion"))
        assertEquals(0, cleared.getJSONArray("services").length())
        assertEquals("", profileRead(store).getString("profile"))
        assertEquals("", readPlaintextFile().getString("profile"))
        assertEquals(listOf(false, true), cipher.requireExistingCalls)
    }

    @Test
    fun saveProfilePreservesAllOtherFieldsAndSurvivesRestart() {
        val keyOfficial = "sk-official-secret-111"
        val keyCustom = "sk-custom-secret-222"
        writePlaintext(
            v2Json(
                version = 5,
                selected = 2,
                roles = listOf(
                    storedRole(0, prompt = "默认设定", serviceId = null),
                    storedRole(1, "阿禾", "moon", "甲的设定", 1, "deepseek-flash", "high"),
                    storedRole(2, "小满", "leaf", "乙的设定", 2, "custom-model", null),
                ),
                services = listOf(
                    storedService(1, "https://api.deepseek.com", keyOfficial, 2),
                    storedService(2, "https://api.example.com/v1", keyCustom, 3),
                ),
                stream = false,
            ).put("profile", "旧档案"),
        )
        val store = store()
        val beforeStored = readPlaintextFile()
        val beforeSummary = summary(store)
        val saved = saveProfileOk(store, "  新档案\n第二行  ")
        assertSummaryShape(saved)
        assertEquals(6, saved.getLong("settingsVersion"))
        assertEquals(2L, saved.getLong("selectedRoleId"))
        assertFalse(saved.getBoolean("streamEnabled"))
        assertEquals("乙的设定", saved.getString("selectedRolePrompt"))
        assertEquals(beforeSummary.getJSONArray("roles").toString(), saved.getJSONArray("roles").toString())
        assertEquals(beforeSummary.getJSONArray("services").toString(), saved.getJSONArray("services").toString())
        assertEquals("新档案\n第二行", profileRead(store).getString("profile"))
        val after = readPlaintextFile()
        assertEquals(2, after.getInt("version"))
        assertEquals(6, after.getLong("settings_version"))
        assertEquals("新档案\n第二行", after.getString("profile"))
        assertEquals(beforeStored.getJSONArray("roles").toString(), after.getJSONArray("roles").toString())
        assertEquals(beforeStored.getJSONArray("services").toString(), after.getJSONArray("services").toString())
        assertEquals(2L, after.getLong("selected_role_id"))
        assertFalse(after.getBoolean("stream_enabled"))
        assertEquals(keyOfficial, store.serviceSnapshot(1)!!.apiKey)
        assertEquals(2, store.serviceSnapshot(1)!!.credentialVersion)
        assertEquals(keyCustom, store.serviceSnapshot(2)!!.apiKey)
        assertEquals(3, store.serviceSnapshot(2)!!.credentialVersion)
        val summaryText = store.summary()
        assertFalse(summaryText.contains("新档案"))
        assertFalse(summaryText.contains("旧档案"))
        assertFalse(summaryText.contains("profile"))
        assertFalse(summaryText.contains(keyOfficial))
        assertFalse(summaryText.contains(keyCustom))

        val again = saveProfileOk(store, "新档案\n第二行")
        assertEquals(7, again.getLong("settingsVersion"))
        assertEquals("新档案\n第二行", profileRead(store).getString("profile"))
        val storedAgain = readPlaintextFile()
        assertEquals(7, storedAgain.getLong("settings_version"))
        assertEquals(after.getJSONArray("roles").toString(), storedAgain.getJSONArray("roles").toString())
        assertEquals(after.getJSONArray("services").toString(), storedAgain.getJSONArray("services").toString())
        assertEquals("新档案\n第二行", storedAgain.getString("profile"))

        val cleared = saveProfileOk(store, "")
        assertEquals(8, cleared.getLong("settingsVersion"))
        assertEquals("", profileRead(store).getString("profile"))
        val storedCleared = readPlaintextFile()
        assertEquals(8, storedCleared.getLong("settings_version"))
        assertEquals("", storedCleared.getString("profile"))
        assertEquals(2L, storedCleared.getLong("selected_role_id"))
        assertFalse(storedCleared.getBoolean("stream_enabled"))
        assertEquals(after.getJSONArray("roles").toString(), storedCleared.getJSONArray("roles").toString())
        assertEquals(after.getJSONArray("services").toString(), storedCleared.getJSONArray("services").toString())
        assertEquals(keyOfficial, store.serviceSnapshot(1)!!.apiKey)
        assertEquals(keyCustom, store.serviceSnapshot(2)!!.apiKey)

        val restarted = store()
        assertEquals("ok", profileRead(restarted).getString("state"))
        assertEquals("", profileRead(restarted).getString("profile"))
        assertEquals(8, summary(restarted).getLong("settingsVersion"))
        assertEquals(keyOfficial, restarted.serviceSnapshot(1)!!.apiKey)
    }

    @Test
    fun profileFieldToleranceReadsEmptyAndKeepsOtherFields() {
        fun seed(include: Boolean, profileValue: Any? = null): ChatSettingsStore {
            val json = v2Json(
                version = 4,
                selected = 1,
                roles = listOf(
                    storedRole(0, serviceId = 1),
                    storedRole(1, "阿禾", "moon", "甲的设定", 1, "deepseek-flash", "high"),
                ),
                services = listOf(storedService(1, "https://api.deepseek.com", "sk-official", 2)),
            )
            if (include) json.put("profile", profileValue)
            writePlaintext(json)
            return store()
        }

        val invalidProfiles = listOf(
            JSONObject.NULL,
            123,
            true,
            JSONObject().put("x", 1),
            JSONArray(listOf("a")),
            "你".repeat(ChatRules.MAX_PROFILE_CHARS + 1),
            "bad\u0000profile",
            "bad\u001Cprofile",
            "bad\u007Fprofile",
        )
        for (bad in invalidProfiles) {
            val store = seed(include = true, profileValue = bad)
            val beforeReads = settingsFile.readBytes()
            val read = profileRead(store)
            assertEquals(setOf("state", "profile"), read.keySet())
            assertEquals("ok", read.getString("state"))
            assertEquals("", read.getString("profile"))
            val summary = summary(store)
            assertSummaryShape(summary)
            assertEquals("甲的设定", summary.getString("selectedRolePrompt"))
            assertEquals("high", roleSummary(summary, 1).getString("reasoningEffort"))
            assertEquals(2, serviceSummary(summary, 1).getLong("credentialVersion"))
            assertEquals("sk-official", store.serviceSnapshot(1)!!.apiKey)
            assertTrue(beforeReads.contentEquals(settingsFile.readBytes()))
        }

        val missingStore = seed(include = false)
        val missingRead = profileRead(missingStore)
        assertEquals("ok", missingRead.getString("state"))
        assertEquals("", missingRead.getString("profile"))
        assertEquals("sk-official", missingStore.serviceSnapshot(1)!!.apiKey)

        val trimmedStore = seed(include = true, profileValue = "  合法档案  ")
        val trimmedBefore = settingsFile.readBytes()
        assertEquals("合法档案", profileRead(trimmedStore).getString("profile"))
        assertTrue(trimmedBefore.contentEquals(settingsFile.readBytes()))

        val badStore = seed(include = true, profileValue = "bad\u0000profile")
        val saved = saveOk(
            badStore,
            saveRequest(
                4,
                roleDraft(
                    id = 1,
                    name = "阿禾",
                    avatar = "moon",
                    rolePrompt = "甲的设定",
                    model = "deepseek-flash",
                    reasoningEffort = "high",
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(5, saved.getLong("settingsVersion"))
        assertEquals("阿禾", roleSummary(saved, 1).getString("name"))
        assertEquals("high", roleSummary(saved, 1).getString("reasoningEffort"))
        assertEquals(2, serviceSummary(saved, 1).getLong("credentialVersion"))
        assertEquals("", profileRead(badStore).getString("profile"))
        assertEquals("", readPlaintextFile().getString("profile"))
        assertEquals("sk-official", badStore.serviceSnapshot(1)!!.apiKey)
    }

    @Test
    fun saveProfileValidationOrderAndErrorCodes() {
        writePlaintext(
            v2Json(
                version = 3,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1, "https://api.deepseek.com", "sk-official")),
            ).put("profile", "旧档案"),
        )
        val store = store()
        val before = settingsFile.readBytes()

        for (raw in listOf("", "{", "[]", "null", "{}")) {
            assertEquals("invalid", saveProfileError(store, raw))
        }
        for (badValue in listOf<Any?>(JSONObject.NULL, 1, true, JSONObject().put("x", 1), JSONArray(listOf("a")))) {
            val json = JSONObject().put("profile", badValue).toString()
            assertEquals("invalid", saveProfileError(store, json))
        }
        assertEquals(
            "profile_too_long",
            saveProfileError(store, JSONObject().put("profile", "你".repeat(ChatRules.MAX_PROFILE_CHARS + 1)).toString()),
        )
        assertEquals(
            "profile_too_long",
            saveProfileError(store, JSONObject().put("profile", "a".repeat(ChatRules.MAX_PROFILE_CHARS) + "\u0000").toString()),
        )
        for (bad in listOf("a\u0000b", "a\u001Cb", "a\u007Fb", "a\u0085b", "a\u009Fb")) {
            assertEquals(
                "profile_invalid",
                saveProfileError(store, JSONObject().put("profile", bad).toString()),
            )
        }
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertEquals("旧档案", profileRead(store).getString("profile"))
        assertEquals(3, summary(store).getLong("settingsVersion"))

        val exact = "你".repeat(ChatRules.MAX_PROFILE_CHARS)
        val saved = saveProfileOk(store, "  $exact  ")
        assertEquals(4, saved.getLong("settingsVersion"))
        assertEquals(exact, profileRead(store).getString("profile"))
        val emoji = "😀".repeat(ChatRules.MAX_PROFILE_CHARS)
        val emojiSaved = saveProfileOk(store, emoji)
        assertEquals(5, emojiSaved.getLong("settingsVersion"))
        assertEquals(emoji, profileRead(store).getString("profile"))
        val multiline = "a\nb\rc\td\u2028e\u2029f"
        val multilineSaved = saveProfileOk(store, multiline)
        assertEquals(6, multilineSaved.getLong("settingsVersion"))
        assertEquals(multiline, profileRead(store).getString("profile"))
        val blankSaved = saveProfileOk(store, " ".repeat(ChatRules.MAX_PROFILE_CHARS + 1))
        assertEquals(7, blankSaved.getLong("settingsVersion"))
        assertEquals("", profileRead(store).getString("profile"))
        assertFalse(blankSaved.toString().contains("profile"))
    }

    @Test
    fun saveProfileOnV1MigratesAndPreservesLegacyFields() {
        writePlaintext(
            v1Json(
                baseUrl = "https://api.deepseek.com",
                model = "deepseek-flash",
                apiKey = "sk-v1-secret",
                effort = "high",
                stream = false,
                prompt = "旧设定",
            ),
        )
        val store = store()
        val initial = profileRead(store)
        assertEquals("ok", initial.getString("state"))
        assertEquals("", initial.getString("profile"))

        val saved = saveProfileOk(store, "新档案")
        assertSummaryShape(saved)
        assertEquals(1, saved.getLong("settingsVersion"))
        assertEquals(0L, saved.getLong("selectedRoleId"))
        assertFalse(saved.getBoolean("streamEnabled"))
        assertEquals("旧设定", saved.getString("selectedRolePrompt"))
        val role = roleSummary(saved, 0)
        assertEquals("https://api.deepseek.com", serviceSummary(saved, 1).getString("baseUrl"))
        assertEquals(1, serviceSummary(saved, 1).getLong("credentialVersion"))
        assertEquals(1, serviceSummary(saved, 1).getInt("roleCount"))
        assertTrue(role.getBoolean("configured"))
        assertEquals("deepseek-flash", role.getString("model"))
        assertEquals("high", role.getString("reasoningEffort"))
        assertEquals("新档案", profileRead(store).getString("profile"))
        assertEquals("sk-v1-secret", store.serviceSnapshot(1)!!.apiKey)
        assertEquals(1, store.serviceSnapshot(1)!!.credentialVersion)
        assertTrue(cipher.requireExistingCalls.last())
        val stored = readPlaintextFile()
        assertEquals(2, stored.getInt("version"))
        assertEquals(1, stored.getLong("settings_version"))
        assertEquals("新档案", stored.getString("profile"))
        val roleObj = stored.getJSONArray("roles").getJSONObject(0)
        assertEquals("旧设定", roleObj.getString("role_prompt"))
        assertEquals("high", roleObj.getString("reasoning_effort"))
        assertEquals(1L, roleObj.getLong("service_id"))
        val serviceObj = stored.getJSONArray("services").getJSONObject(0)
        assertEquals("sk-v1-secret", serviceObj.getString("api_key"))
        assertEquals(1, serviceObj.getLong("credential_version"))
        assertFalse(tempFile.exists())

        val selected = selectOk(store, 0, 1)
        assertEquals(2, selected.getLong("settingsVersion"))
        assertEquals("新档案", profileRead(store).getString("profile"))
        assertEquals("新档案", readPlaintextFile().getString("profile"))
    }

    @Test
    fun roleSaveAndSelectRolePreserveProfile() {
        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(
                    storedRole(0, serviceId = 1),
                    storedRole(1, "阿禾", "moon", "甲的设定", 1, "deepseek-flash", "high"),
                ),
                services = listOf(storedService(1, "https://api.deepseek.com", "sk-official", 2)),
            ).put("profile", "共享档案文本"),
        )
        val store = store()
        val saved = saveOk(
            store,
            saveRequest(
                1,
                roleDraft(
                    id = 0,
                    name = "小满",
                    avatar = "leaf",
                    rolePrompt = "默认设定",
                    model = "deepseek-flash",
                    reasoningEffort = JSONObject.NULL,
                    service = serviceExisting(1),
                ),
            ),
        )
        assertEquals(2, saved.getLong("settingsVersion"))
        assertEquals("小满", roleSummary(saved, 0).getString("name"))
        assertEquals("共享档案文本", profileRead(store).getString("profile"))
        assertEquals("共享档案文本", readPlaintextFile().getString("profile"))
        assertEquals("sk-official", store.serviceSnapshot(1)!!.apiKey)
        assertEquals(2, store.serviceSnapshot(1)!!.credentialVersion)
        assertFalse(saved.toString().contains("共享档案文本"))

        val selected = selectOk(store, 1, 2)
        assertEquals(3, selected.getLong("settingsVersion"))
        assertEquals(1L, selected.getLong("selectedRoleId"))
        assertEquals("甲的设定", selected.getString("selectedRolePrompt"))
        assertEquals("小满", roleSummary(selected, 0).getString("name"))
        assertEquals("共享档案文本", profileRead(store).getString("profile"))
        assertEquals("共享档案文本", readPlaintextFile().getString("profile"))
        assertEquals("sk-official", store.serviceSnapshot(1)!!.apiKey)
        assertEquals(2, store.serviceSnapshot(1)!!.credentialVersion)
        assertFalse(selected.toString().contains("共享档案文本"))
    }

    @Test
    fun saveProfileFailureClassificationAndRecheck() {
        val missingDir = File(temp.root, "profile-missing")
        val failing = ChatSettingsStore(
            dir = missingDir,
            cipher = cipher,
            writer = { _, _ -> throw IOException("write failed") },
        )
        assertEquals(
            "storage",
            saveProfileError(failing, JSONObject().put("profile", "档案").toString()),
        )
        assertFalse(File(missingDir, ChatSettingsStore.SETTINGS_FILE).exists())
        assertOnlyState(profileRead(failing), "missing")

        writePlaintext(
            v2Json(
                version = 1,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1, "https://api.deepseek.com", "sk-official")),
            ).put("profile", "旧档案"),
        )
        val before = settingsFile.readBytes()
        var failWriter = false
        var failAfterTemp = false
        var corruptWriter = false
        var failDir = false
        var failReplace = false
        val customStore = store(
            writer = { target, bytes ->
                when {
                    failWriter -> throw IOException("disk full")
                    failAfterTemp -> {
                        writeSettingsTemp(target, bytes)
                        throw IOException("after temp")
                    }
                    corruptWriter -> {
                        val broken = bytes.copyOf()
                        broken[broken.lastIndex] = (broken[broken.lastIndex].toInt() xor 1).toByte()
                        writeSettingsTemp(target, broken)
                    }
                    else -> writeSettingsTemp(target, bytes)
                }
            },
            dirSync = { dir ->
                if (failDir) throw IOException("dir sync failed")
                syncSettingsDirectory(dir)
            },
            replacer = { tempFile, target ->
                if (failReplace) throw IOException("replace failed")
                replaceSettingsFile(tempFile, target)
            },
        )
        val request = JSONObject().put("profile", "新档案").toString()

        failWriter = true
        assertEquals("storage", saveProfileError(customStore, request))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertEquals("旧档案", profileRead(customStore).getString("profile"))
        failWriter = false

        failAfterTemp = true
        assertEquals("storage", saveProfileError(customStore, request))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        failAfterTemp = false

        corruptWriter = true
        assertEquals("storage", saveProfileError(customStore, request))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        corruptWriter = false

        cipher.failNextEncrypt = true
        assertEquals("storage", saveProfileError(customStore, request))
        assertTrue(before.contentEquals(settingsFile.readBytes()))

        assertTrue(tempFile.mkdirs())
        assertEquals("storage", saveProfileError(customStore, request))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        if (tempFile.exists()) tempFile.delete()
        assertFalse(tempFile.exists())

        failReplace = true
        val replaceResult = saveProfileResult(customStore, request)
        assertFalse(replaceResult.getBoolean("ok"))
        assertEquals("unknown", replaceResult.getString("error"))
        assertTrue(before.contentEquals(settingsFile.readBytes()))
        assertFalse(tempFile.exists())
        assertEquals("旧档案", profileRead(customStore).getString("profile"))
        failReplace = false

        failDir = true
        val dirResult = saveProfileResult(customStore, request)
        assertFalse(dirResult.getBoolean("ok"))
        assertEquals("unknown", dirResult.getString("error"))
        assertFalse(tempFile.exists())
        val replaced = readPlaintextFile()
        assertEquals(2, replaced.getLong("settings_version"))
        assertEquals("新档案", replaced.getString("profile"))
        assertEquals("sk-official", replaced.getJSONArray("services").getJSONObject(0).getString("api_key"))
        assertEquals("新档案", profileRead(store()).getString("profile"))
        failDir = false
        val rechecked = JSONObject(customStore.recheckSettings())
        assertEquals("ok", rechecked.getString("state"))
        assertEquals(2, rechecked.getLong("settingsVersion"))
        assertEquals("新档案", profileRead(customStore).getString("profile"))
        assertFalse(tempFile.exists())
    }

    @Test
    fun profilePrivacyCiphertextAndReadOnlyQueries() {
        val profileMarker = "PROFILE-SECRET-MARKER-123"
        val keyMarker = "sk-KEY-SECRET-456"
        writePlaintext(
            v2Json(
                version = 4,
                selected = 0,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1, "https://api.deepseek.com", keyMarker, 2)),
            ).put("profile", profileMarker),
        )
        val store = store()
        val summaryText = store.summary()
        assertFalse(summaryText.contains(profileMarker))
        assertFalse(summaryText.contains(keyMarker))
        assertFalse(summaryText.contains("profile"))
        assertFalse(summaryText.contains("api_key"))
        assertSummaryShape(JSONObject(summaryText))
        val ciphertext = String(settingsFile.readBytes(), Charsets.ISO_8859_1)
        assertFalse(ciphertext.contains(profileMarker))
        assertFalse(ciphertext.contains(keyMarker))
        assertFalse(ciphertext.contains("deepseek-flash"))
        assertFalse(ciphertext.contains("api.deepseek.com"))

        val before = settingsFile.readBytes()
        val readOnlyStore = store(
            dirSync = { throw IOException("dir sync must not run for reads") },
            fileSync = { throw IOException("file sync must not run for reads") },
        )
        val read = profileRead(readOnlyStore)
        assertEquals("ok", read.getString("state"))
        assertEquals(profileMarker, read.getString("profile"))
        assertSummaryShape(summary(readOnlyStore))
        assertNotNull(readOnlyStore.serviceSnapshot(1))
        assertTrue(before.contentEquals(settingsFile.readBytes()))

        val updatedMarker = profileMarker + "-UPDATED"
        val saved = saveProfileOk(store, updatedMarker)
        assertFalse(saved.toString().contains(updatedMarker))
        assertFalse(saved.toString().contains(keyMarker))
        assertFalse(store.summary().contains(updatedMarker))
        assertFalse(String(settingsFile.readBytes(), Charsets.ISO_8859_1).contains(updatedMarker))
        assertEquals(updatedMarker, profileRead(store).getString("profile"))
    }

    @Test
    fun profileSaveHandlesUnreadableNewerAndInvalidMissing() {
        val store = store()
        writePlaintext(
            v2Json(
                topVersion = 3,
                roles = listOf(storedRole(0, serviceId = 1)),
                services = listOf(storedService(1)),
            ).put("profile", "不应读取"),
        )
        val beforeNewer = settingsFile.readBytes()
        assertOnlyState(profileRead(store), "newer")
        assertEquals("newer", saveProfileError(store, JSONObject().put("profile", "新").toString()))
        assertEquals("newer", saveProfileError(store, "{"))
        assertTrue(beforeNewer.contentEquals(settingsFile.readBytes()))

        settingsFile.writeBytes("corrupt".toByteArray())
        val beforeUnreadable = settingsFile.readBytes()
        assertOnlyState(profileRead(store), "unreadable")
        assertEquals("unreadable", saveProfileError(store, JSONObject().put("profile", "新").toString()))
        assertTrue(beforeUnreadable.contentEquals(settingsFile.readBytes()))

        val missingDir = File(temp.root, "profile-invalid-missing")
        val missingStore = ChatSettingsStore(missingDir, cipher)
        assertEquals("invalid", saveProfileError(missingStore, "{}"))
        assertEquals(
            "profile_invalid",
            saveProfileError(missingStore, JSONObject().put("profile", "bad\u0000profile").toString()),
        )
        assertEquals(
            "profile_too_long",
            saveProfileError(
                missingStore,
                JSONObject().put("profile", "你".repeat(ChatRules.MAX_PROFILE_CHARS + 1)).toString(),
            ),
        )
        assertFalse(File(missingDir, ChatSettingsStore.SETTINGS_FILE).exists())
    }
}

private val SETTINGS_AAD = "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8)
private val ENVELOPE_MAGIC = "MCS1".toByteArray(Charsets.US_ASCII)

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

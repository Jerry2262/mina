package com.jerry.mina.chat

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption

/** 供传输层核对锁定服务与凭据版本的只读快照。 */
internal data class ChatServiceSnapshot(
    val id: Long,
    val baseUrl: String,
    val source: String,
    val apiKey: String,
    val credentialVersion: Long,
)

internal data class ChatRole(
    val id: Long,
    val name: String,
    val avatar: String,
    val rolePrompt: String,
    val serviceId: Long?,
    val model: String,
    val reasoningEffort: String?,
)

internal data class ChatService(
    val id: Long,
    val baseUrl: String,
    val source: String,
    val apiKey: String,
    val credentialVersion: Long,
)

internal data class ChatSettings(
    val settingsVersion: Long,
    val selectedRoleId: Long,
    val roles: List<ChatRole>,
    val services: List<ChatService>,
    val streamEnabled: Boolean,
    val profile: String = "",
) {
    fun role(id: Long): ChatRole? = roles.firstOrNull { it.id == id }

    fun service(id: Long): ChatService? = services.firstOrNull { it.id == id }

    fun selectedRole(): ChatRole? = role(selectedRoleId)
}

/**
 * 设置文件 `settings.bin` 的 v2 读写。明文只在加密前的内存中存在；
 * v1 文件按旧规则读取后映射为默认角色 0 与服务 1（settings_version=0）。
 * 写入按「临时文件完整写入 + fsync → 可回读校验 → 原子替换 → 同步父目录」确认。
 */
internal class ChatSettingsStore(
    private val dir: File,
    private val cipher: SettingsCipher,
    private val writer: (File, ByteArray) -> Unit = ::writeSettingsTemp,
    private val dirSync: (File) -> Unit = ::syncSettingsDirectory,
    private val fileSync: (File) -> Unit = ::syncSettingsFile,
    private val replacer: (File, File) -> Unit = ::replaceSettingsFile,
) {
    private val lock = Any()
    private val file = File(dir, SETTINGS_FILE)
    private val temp = File(dir, SETTINGS_FILE + ".tmp")

    fun summary(): String = synchronized(lock) {
        summaryOf(readState())
    }

    fun serviceSnapshot(serviceId: Long): ChatServiceSnapshot? = synchronized(lock) {
        val state = readState()
        if (state !is State.Ok) return null
        val service = state.settings.service(serviceId) ?: return null
        ChatServiceSnapshot(
            id = service.id,
            baseUrl = service.baseUrl,
            source = service.source,
            apiKey = service.apiKey,
            credentialVersion = service.credentialVersion,
        )
    }

    fun save(requestJson: String): String = synchronized(lock) {
        saveLocked(requestJson)
    }

    /** 只读当前已保存个人档案；不写盘、不同步、不读取临时文件。 */
    fun readProfile(): String = synchronized(lock) {
        when (val state = readState()) {
            State.Missing -> summaryState("missing")
            State.Unreadable -> summaryState("unreadable")
            State.Newer -> summaryState("newer")
            is State.Ok -> JSONObject()
                .put("state", "ok")
                .put("profile", state.settings.profile)
                .toString()
        }
    }

    /** 仅更新个人档案与 settings_version，完整保留角色、服务、选中项、流式开关与密钥。 */
    fun saveProfile(requestJson: String): String = synchronized(lock) {
        val state = readState()
        when (state) {
            State.Unreadable -> return failure("unreadable")
            State.Newer -> return failure("newer")
            else -> {}
        }
        val json = try {
            JSONObject(requestJson)
        } catch (_: Throwable) {
            return failure("invalid")
        }
        if (!json.has("profile")) return failure("invalid")
        val rawProfile = json.opt("profile") as? String ?: return failure("invalid")
        val profile = when (val normalized = ChatRules.normalizeProfile(rawProfile)) {
            is ChatRules.ProfileResult.Valid -> normalized.value
            ChatRules.ProfileResult.TooLong -> return failure("profile_too_long")
            ChatRules.ProfileResult.Invalid -> return failure("profile_invalid")
        }
        return when (state) {
            State.Missing -> {
                val next = defaultSettings().copy(profile = profile, settingsVersion = 1)
                writeResult(requireExistingKey = false, settings = next)
            }
            is State.Ok -> {
                val current = state.settings
                val next = current.copy(profile = profile, settingsVersion = current.settingsVersion + 1)
                writeResult(requireExistingKey = true, settings = next)
            }
            else -> failure("unreadable")
        }
    }

    fun selectRole(roleId: Long, settingsVersion: Long): String = synchronized(lock) {
        when (val state = readState()) {
            State.Unreadable -> return failure("unreadable")
            State.Newer -> return failure("newer")
            State.Missing -> {
                if (settingsVersion != 0L) return failure("stale")
                if (roleId != 0L) return failure("role_not_found")
                return successJson(JSONObject().put("state", "missing"))
            }
            is State.Ok -> {
                val current = state.settings
                if (settingsVersion != current.settingsVersion) return failure("stale")
                if (current.role(roleId) == null) return failure("role_not_found")
                val next = current.copy(
                    settingsVersion = current.settingsVersion + 1,
                    selectedRoleId = roleId,
                )
                writeResult(requireExistingKey = true, settings = next)
            }
        }
    }

    /** 同步已有文件与目录后重新读取；同步或读取失败返回 unreadable，缺文件返回 missing。 */
    fun recheckSettings(): String = synchronized(lock) {
        if (!file.exists()) return summaryState("missing")
        return try {
            fileSync(file)
            dirSync(file.parentFile ?: dir)
            summaryOf(readState())
        } catch (_: Throwable) {
            summaryState("unreadable")
        }
    }

    private fun saveLocked(requestJson: String): String {
        val state = readState()
        when (state) {
            State.Unreadable -> return failure("unreadable")
            State.Newer -> return failure("newer")
            else -> {}
        }
        val request = parseSaveRequest(requestJson) ?: return failure("invalid")
        val current = when (state) {
            State.Missing -> defaultSettings()
            is State.Ok -> state.settings
            else -> return failure("unreadable")
        }
        if (request.settingsVersion != current.settingsVersion) return failure("stale")
        return when (val applied = applySave(current, request)) {
            is ApplyResult.Rejected -> failure(applied.code)
            is ApplyResult.Applied -> writeResult(
                requireExistingKey = state is State.Ok,
                settings = applied.settings,
            )
        }
    }

    private fun writeResult(requireExistingKey: Boolean, settings: ChatSettings): String {
        val plaintext = try {
            encodeSettings(settings)
        } catch (_: Throwable) {
            return failure("storage")
        }
        val envelope = try {
            seal(plaintext, requireExistingKey)
        } catch (_: Throwable) {
            return failure("storage")
        }
        return when (writeEnvelope(envelope, plaintext)) {
            WriteOutcome.Written -> try {
                successJson(summaryJson(settings))
            } catch (_: Throwable) {
                failure("unknown")
            }
            WriteOutcome.StorageFailure -> failure("storage")
            WriteOutcome.UnknownFailure -> failure("unknown")
        }
    }

    private fun writeEnvelope(envelope: ByteArray, plaintext: ByteArray): WriteOutcome {
        val directory = file.parentFile ?: return WriteOutcome.StorageFailure
        if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
            return WriteOutcome.StorageFailure
        }
        return try {
            writer(temp, envelope)
            val readBack = temp.readBytes()
            val decoded = open(readBack)
            if (!decoded.contentEquals(plaintext) || decodePlaintext(decoded) !is State.Ok) {
                cleanupTemp()
                return WriteOutcome.StorageFailure
            }
            try {
                replacer(temp, file)
            } catch (_: Throwable) {
                cleanupTemp()
                return WriteOutcome.UnknownFailure
            }
            try {
                dirSync(directory)
            } catch (_: Throwable) {
                return WriteOutcome.UnknownFailure
            }
            WriteOutcome.Written
        } catch (_: Throwable) {
            cleanupTemp()
            WriteOutcome.StorageFailure
        }
    }

    private fun cleanupTemp() {
        try {
            if (temp.exists()) temp.delete()
        } catch (_: Throwable) {
            // 清理失败不影响已确认的正式文件。
        }
    }

    private fun readState(): State {
        return try {
            if (!file.exists()) return State.Missing
            val plaintext = open(file.readBytes())
            decodePlaintext(plaintext)
        } catch (_: Throwable) {
            State.Unreadable
        }
    }

    private fun decodePlaintext(plaintext: ByteArray): State {
        val json = try {
            JSONObject(String(plaintext, Charsets.UTF_8))
        } catch (_: Throwable) {
            return State.Unreadable
        }
        val version = readLong(json, "version", 0) ?: return State.Unreadable
        return when {
            version == 1L -> decodeV1(json)?.let { State.Ok(it) } ?: State.Unreadable
            version == 2L -> decodeV2(json)?.let { State.Ok(it) } ?: State.Unreadable
            version > 2L -> State.Newer
            else -> State.Unreadable
        }
    }

    private fun decodeV1(json: JSONObject): ChatSettings? {
        val base = ChatRules.parseBaseUrl(json.opt("base_url") as? String ?: return null) ?: return null
        val model = ChatRules.normalizeModel(json.opt("model") as? String ?: return null) ?: return null
        val apiKey = ChatRules.normalizeApiKey(json.opt("api_key") as? String ?: return null) ?: return null
        val reasoningEffort = (json.opt("reasoning_effort") as? String)?.takeIf {
            ChatRules.isValidReasoningEffort(it) &&
                ChatRules.isReasoningEffortTarget(base.canonical, model)
        }
        val streamEnabled = (json.opt("stream_enabled") as? Boolean) ?: true
        val rolePrompt = (json.opt("role_prompt") as? String)?.let {
            when (val normalized = ChatRules.normalizeRolePrompt(it)) {
                is ChatRules.RolePromptResult.Valid -> normalized.value
                else -> ""
            }
        } ?: ""
        return ChatSettings(
            settingsVersion = 0,
            selectedRoleId = 0,
            roles = listOf(
                ChatRole(
                    id = 0,
                    name = ChatRules.DEFAULT_ROLE_NAME,
                    avatar = ChatRules.DEFAULT_AVATAR,
                    rolePrompt = rolePrompt,
                    serviceId = 1,
                    model = model,
                    reasoningEffort = reasoningEffort,
                ),
            ),
            services = listOf(
                ChatService(
                    id = 1,
                    baseUrl = base.canonical,
                    source = base.source,
                    apiKey = apiKey,
                    credentialVersion = 1,
                ),
            ),
            streamEnabled = streamEnabled,
            profile = "",
        )
    }

    private fun decodeV2(json: JSONObject): ChatSettings? {
        val settingsVersion = if (!json.has("settings_version")) {
            0L
        } else {
            readLong(json, "settings_version", 0) ?: return null
        }
        val selectedRoleId = readLong(json, "selected_role_id", 0) ?: return null
        val streamEnabled = if (!json.has("stream_enabled")) {
            true
        } else {
            json.opt("stream_enabled") as? Boolean ?: return null
        }
        val servicesArray = json.opt("services") as? JSONArray ?: return null
        val rolesArray = json.opt("roles") as? JSONArray ?: return null

        val services = ArrayList<ChatService>(servicesArray.length())
        val serviceIds = HashSet<Long>()
        val serviceBaseUrls = HashSet<String>()
        for (index in 0 until servicesArray.length()) {
            val obj = servicesArray.opt(index) as? JSONObject ?: return null
            val id = readLong(obj, "id", 1) ?: return null
            if (!serviceIds.add(id)) return null
            val rawBaseUrl = obj.opt("base_url") as? String ?: return null
            val base = ChatRules.parseBaseUrl(rawBaseUrl) ?: return null
            if (!serviceBaseUrls.add(base.canonical)) return null
            val source = if (!obj.has("source")) {
                base.source
            } else {
                val raw = obj.opt("source") as? String ?: return null
                raw
            }
            if (source != base.source) return null
            val apiKey = ChatRules.normalizeApiKey(obj.opt("api_key") as? String ?: return null) ?: return null
            val credentialVersion = if (!obj.has("credential_version")) {
                1L
            } else {
                readLong(obj, "credential_version", 1) ?: return null
            }
            services.add(ChatService(id, base.canonical, base.source, apiKey, credentialVersion))
        }

        val roles = ArrayList<ChatRole>(rolesArray.length())
        val roleIds = HashSet<Long>()
        val roleNames = HashSet<String>()
        for (index in 0 until rolesArray.length()) {
            val obj = rolesArray.opt(index) as? JSONObject ?: return null
            val id = readLong(obj, "id", 0) ?: return null
            if (!roleIds.add(id)) return null
            val rawName = obj.opt("name") as? String ?: return null
            val name = when (val normalized = ChatRules.normalizeRoleName(rawName)) {
                is ChatRules.RoleNameResult.Valid -> normalized.value
                ChatRules.RoleNameResult.Invalid -> return null
            }
            if (!roleNames.add(name)) return null
            val rawAvatar = obj.opt("avatar") as? String ?: return null
            val avatar = ChatRules.normalizeAvatar(rawAvatar) ?: return null
            val rolePrompt = if (!obj.has("role_prompt")) {
                ""
            } else {
                val raw = obj.opt("role_prompt") as? String ?: return null
                when (val normalized = ChatRules.normalizeRolePrompt(raw)) {
                    is ChatRules.RolePromptResult.Valid -> normalized.value
                    else -> return null
                }
            }
            val model = ChatRules.normalizeModel(obj.opt("model") as? String ?: return null) ?: return null
            if (!obj.has("service_id")) return null
            val serviceId = when (val parsed = parseOptionalNonNegativeLong(obj, "service_id")) {
                null -> return null
                OptionalLong.Absent -> null
                is OptionalLong.Present -> parsed.value
            }
            val reasoningEffort = if (!obj.has("reasoning_effort") || obj.isNull("reasoning_effort")) {
                null
            } else {
                val raw = obj.opt("reasoning_effort") as? String ?: return null
                if (!ChatRules.isValidReasoningEffort(raw)) return null
                raw
            }
            roles.add(ChatRole(id, name, avatar, rolePrompt, serviceId, model, reasoningEffort))
        }
        if (roles.isEmpty() || roles.none { it.id == 0L }) return null
        if (roles.none { it.id == selectedRoleId }) return null
        for (role in roles) {
            val service = role.serviceId?.let { id -> services.firstOrNull { it.id == id } }
            if (role.serviceId != null && service == null) return null
            if (role.serviceId == null && role.id != 0L) return null
            val effort = role.reasoningEffort
            if (effort != null) {
                if (service == null) return null
                if (!ChatRules.isReasoningEffortTarget(service.baseUrl, role.model)) return null
            }
        }
        val profile = (json.opt("profile") as? String)?.let { raw ->
            when (val normalized = ChatRules.normalizeProfile(raw)) {
                is ChatRules.ProfileResult.Valid -> normalized.value
                else -> ""
            }
        } ?: ""
        return ChatSettings(
            settingsVersion = settingsVersion,
            selectedRoleId = selectedRoleId,
            roles = roles,
            services = services,
            streamEnabled = streamEnabled,
            profile = profile,
        )
    }

    private fun encodeSettings(settings: ChatSettings): ByteArray {
        val roles = JSONArray()
        for (role in settings.roles) {
            roles.put(
                JSONObject()
                    .put("id", role.id)
                    .put("name", role.name)
                    .put("avatar", role.avatar)
                    .put("role_prompt", role.rolePrompt)
                    .put("service_id", role.serviceId ?: JSONObject.NULL)
                    .put("model", role.model)
                    .put("reasoning_effort", role.reasoningEffort ?: JSONObject.NULL),
            )
        }
        val services = JSONArray()
        for (service in settings.services) {
            services.put(
                JSONObject()
                    .put("id", service.id)
                    .put("base_url", service.baseUrl)
                    .put("source", service.source)
                    .put("api_key", service.apiKey)
                    .put("credential_version", service.credentialVersion),
            )
        }
        return JSONObject()
            .put("version", SETTINGS_VERSION)
            .put("settings_version", settings.settingsVersion)
            .put("selected_role_id", settings.selectedRoleId)
            .put("roles", roles)
            .put("services", services)
            .put("stream_enabled", settings.streamEnabled)
            .put("profile", settings.profile)
            .toString()
            .toByteArray(Charsets.UTF_8)
    }

    private fun summaryOf(state: State): String = when (state) {
        State.Missing -> summaryState("missing")
        State.Unreadable -> summaryState("unreadable")
        State.Newer -> summaryState("newer")
        is State.Ok -> try {
            summaryJson(state.settings).toString()
        } catch (_: Throwable) {
            summaryState("unreadable")
        }
    }

    private fun summaryJson(settings: ChatSettings): JSONObject {
        val roles = JSONArray()
        for (role in settings.roles) {
            val service = role.serviceId?.let { settings.service(it) }
            roles.put(
                JSONObject()
                    .put("id", role.id)
                    .put("name", role.name)
                    .put("avatar", role.avatar)
                    .put("model", role.model)
                    .put("reasoningEffort", role.reasoningEffort ?: JSONObject.NULL)
                    .put("serviceId", role.serviceId ?: JSONObject.NULL)
                    .put("configured", service != null && service.apiKey.isNotEmpty()),
            )
        }
        val services = JSONArray()
        for (service in settings.services) {
            services.put(
                JSONObject()
                    .put("id", service.id)
                    .put("baseUrl", service.baseUrl)
                    .put("source", service.source)
                    .put("hasKey", service.apiKey.isNotEmpty())
                    .put("credentialVersion", service.credentialVersion)
                    .put("roleCount", settings.roles.count { it.serviceId == service.id }),
            )
        }
        return JSONObject()
            .put("state", "ok")
            .put("settingsVersion", settings.settingsVersion)
            .put("selectedRoleId", settings.selectedRoleId)
            .put("streamEnabled", settings.streamEnabled)
            .put("selectedRolePrompt", settings.selectedRole()?.rolePrompt ?: "")
            .put("roles", roles)
            .put("services", services)
    }

    private fun parseSaveRequest(requestJson: String): RawSaveRequest? {
        val json = try {
            JSONObject(requestJson)
        } catch (_: Throwable) {
            return null
        }
        if (!json.has("settingsVersion")) return null
        val settingsVersion = parseNonNegativeLong(json.opt("settingsVersion")) ?: return null
        val roleObj = json.opt("role") as? JSONObject ?: return null
        val roleId = if (!roleObj.has("id") || roleObj.isNull("id")) {
            null
        } else {
            parseNonNegativeLong(roleObj.opt("id")) ?: return null
        }
        val update = if (!json.has("updateServiceKey") || json.isNull("updateServiceKey")) {
            null
        } else {
            val obj = json.opt("updateServiceKey") as? JSONObject ?: return null
            val serviceId = parseNonNegativeLong(obj.opt("serviceId")) ?: return null
            RawUpdateServiceKey(serviceId, if (obj.has("apiKey")) obj.opt("apiKey") else MISSING)
        }
        val streamEnabled = if (!json.has("streamEnabled")) {
            null
        } else {
            json.opt("streamEnabled") as? Boolean ?: return null
        }
        val service = parseRawService(roleObj) ?: return null
        return RawSaveRequest(
            settingsVersion = settingsVersion,
            role = RawRole(
                id = roleId,
                name = if (roleObj.has("name")) roleObj.opt("name") else MISSING,
                avatar = if (roleObj.has("avatar")) roleObj.opt("avatar") else MISSING,
                rolePrompt = if (roleObj.has("rolePrompt")) roleObj.opt("rolePrompt") else MISSING,
                model = if (roleObj.has("model")) roleObj.opt("model") else MISSING,
                reasoningEffort = if (roleObj.has("reasoningEffort")) {
                    roleObj.opt("reasoningEffort")
                } else {
                    MISSING
                },
                service = service,
            ),
            updateServiceKey = update,
            streamEnabled = streamEnabled,
        )
    }

    private fun parseRawService(roleObj: JSONObject): RawService? {
        val obj = roleObj.opt("service") as? JSONObject ?: return null
        return when (obj.opt("mode") as? String ?: return null) {
            "none" -> RawService.None
            "existing" -> RawService.Existing(if (obj.has("serviceId")) obj.opt("serviceId") else MISSING)
            "new" -> RawService.New(
                baseUrl = if (obj.has("baseUrl")) obj.opt("baseUrl") else MISSING,
                apiKey = if (obj.has("apiKey")) obj.opt("apiKey") else MISSING,
                reuseFromServiceId = if (obj.has("reuseFromServiceId")) {
                    obj.opt("reuseFromServiceId")
                } else {
                    MISSING
                },
            )
            else -> null
        }
    }

    private fun applySave(current: ChatSettings, request: RawSaveRequest): ApplyResult {
        val targetRole: ChatRole? = if (request.role.id == null) {
            null
        } else {
            if (request.role.id != current.selectedRoleId) return ApplyResult.Rejected("role_not_found")
            current.role(request.role.id) ?: return ApplyResult.Rejected("role_not_found")
        }

        val name = when (val raw = request.role.name) {
            is String -> when (val normalized = ChatRules.normalizeRoleName(raw)) {
                is ChatRules.RoleNameResult.Valid -> normalized.value
                ChatRules.RoleNameResult.Invalid -> return ApplyResult.Rejected("name_invalid")
            }
            else -> return ApplyResult.Rejected("name_invalid")
        }
        if (current.roles.any { it.id != targetRole?.id && it.name == name }) {
            return ApplyResult.Rejected("name_duplicate")
        }

        val avatar = (request.role.avatar as? String)?.let { ChatRules.normalizeAvatar(it) }
            ?: return ApplyResult.Rejected("invalid")

        val services = current.services.toMutableList()
        var serviceId: Long? = targetRole?.serviceId
        when (val choice = request.role.service) {
            RawService.None -> {
                if (request.role.id == null || request.role.id != 0L || targetRole?.serviceId != null) {
                    return ApplyResult.Rejected("service_required")
                }
                serviceId = null
            }
            is RawService.Existing -> {
                val id = parseNonNegativeLong(choice.serviceId) ?: return ApplyResult.Rejected("invalid")
                if (current.service(id) == null) return ApplyResult.Rejected("service_not_found")
                serviceId = id
            }
            is RawService.New -> {
                val rawBaseUrl = choice.baseUrl as? String ?: return ApplyResult.Rejected("invalid")
                val base = ChatRules.parseBaseUrl(rawBaseUrl) ?: return ApplyResult.Rejected("invalid")
                if (current.services.any { it.baseUrl == base.canonical }) {
                    return ApplyResult.Rejected("service_duplicate")
                }
                val apiKey = when (val input = parseKeyInput(choice.apiKey)) {
                    KeyInput.Invalid -> return ApplyResult.Rejected("invalid")
                    is KeyInput.Value -> input.value
                    KeyInput.None -> {
                        val reuseId = when {
                            choice.reuseFromServiceId === MISSING ||
                                choice.reuseFromServiceId == JSONObject.NULL -> null
                            else -> parseNonNegativeLong(choice.reuseFromServiceId)
                                ?: return ApplyResult.Rejected("invalid")
                        } ?: return ApplyResult.Rejected("key_required")
                        val reuseService = current.service(reuseId)
                            ?: return ApplyResult.Rejected("key_required")
                        if (reuseService.source != base.source) {
                            return ApplyResult.Rejected("key_required")
                        }
                        reuseService.apiKey
                    }
                }
                val newId = (current.services.maxOfOrNull { it.id } ?: 0L) + 1
                services.add(ChatService(newId, base.canonical, base.source, apiKey, 1))
                serviceId = newId
            }
        }

        if (request.updateServiceKey != null) {
            val serviceIdToUpdate = request.updateServiceKey.serviceId
            if (current.service(serviceIdToUpdate) == null) {
                return ApplyResult.Rejected("service_not_found")
            }
            val rawKey = request.updateServiceKey.apiKey
            val key = when {
                rawKey === MISSING || rawKey == JSONObject.NULL -> return ApplyResult.Rejected("key_required")
                rawKey !is String -> return ApplyResult.Rejected("invalid")
                rawKey.isBlank() -> return ApplyResult.Rejected("key_required")
                else -> ChatRules.normalizeApiKey(rawKey) ?: return ApplyResult.Rejected("invalid")
            }
            val index = services.indexOfFirst { it.id == serviceIdToUpdate }
            services[index] = services[index].copy(
                apiKey = key,
                credentialVersion = services[index].credentialVersion + 1,
            )
        }

        val model = (request.role.model as? String)?.let { ChatRules.normalizeModel(it) }
            ?: return ApplyResult.Rejected("invalid")

        val reasoningEffort = when (val raw = request.role.reasoningEffort) {
            MISSING -> return ApplyResult.Rejected("invalid")
            JSONObject.NULL -> null
            is String -> raw
            else -> return ApplyResult.Rejected("invalid")
        }
        if (reasoningEffort != null) {
            if (!ChatRules.isValidReasoningEffort(reasoningEffort)) {
                return ApplyResult.Rejected("invalid")
            }
            val baseUrl = serviceId?.let { id -> services.firstOrNull { it.id == id }?.baseUrl }
                ?: return ApplyResult.Rejected("invalid")
            if (!ChatRules.isReasoningEffortTarget(baseUrl, model)) {
                return ApplyResult.Rejected("invalid")
            }
        }

        val streamEnabled = request.streamEnabled ?: current.streamEnabled

        val rolePrompt = when (val raw = request.role.rolePrompt) {
            is String -> when (val normalized = ChatRules.normalizeRolePrompt(raw)) {
                is ChatRules.RolePromptResult.Valid -> normalized.value
                ChatRules.RolePromptResult.TooLong -> return ApplyResult.Rejected("role_too_long")
                ChatRules.RolePromptResult.Invalid -> return ApplyResult.Rejected("role_invalid")
            }
            else -> return ApplyResult.Rejected("role_invalid")
        }

        val roles = current.roles.toMutableList()
        if (request.role.id == null) {
            val newId = (current.roles.maxOfOrNull { it.id } ?: 0L) + 1
            roles.add(ChatRole(newId, name, avatar, rolePrompt, serviceId, model, reasoningEffort))
        } else {
            val target = targetRole ?: return ApplyResult.Rejected("role_not_found")
            val index = roles.indexOfFirst { it.id == target.id }
            roles[index] = target.copy(
                name = name,
                avatar = avatar,
                rolePrompt = rolePrompt,
                serviceId = serviceId,
                model = model,
                reasoningEffort = reasoningEffort,
            )
        }
        val selectedRoleId = if (request.role.id == null) roles.last().id else current.selectedRoleId
        return ApplyResult.Applied(
            ChatSettings(
                settingsVersion = current.settingsVersion + 1,
                selectedRoleId = selectedRoleId,
                roles = roles,
                services = services,
                streamEnabled = streamEnabled,
                profile = current.profile,
            ),
        )
    }

    private fun parseKeyInput(raw: Any?): KeyInput {
        if (raw == null || raw === MISSING || raw == JSONObject.NULL) return KeyInput.None
        if (raw !is String) return KeyInput.Invalid
        if (raw.isBlank()) return KeyInput.None
        val normalized = ChatRules.normalizeApiKey(raw) ?: return KeyInput.Invalid
        return KeyInput.Value(normalized)
    }

    private fun parseNonNegativeLong(raw: Any?): Long? {
        val value = when (raw) {
            is Int -> raw.toLong()
            is Long -> raw
            else -> return null
        }
        return value.takeIf { it >= 0 }
    }

    private fun parseOptionalNonNegativeLong(json: JSONObject, key: String): OptionalLong? {
        if (!json.has(key) || json.isNull(key)) return OptionalLong.Absent
        val value = parseNonNegativeLong(json.opt(key)) ?: return null
        return OptionalLong.Present(value)
    }

    private fun readLong(json: JSONObject, key: String, min: Long): Long? {
        if (!json.has(key) || json.isNull(key)) return null
        val value = parseNonNegativeLong(json.opt(key)) ?: return null
        return value.takeIf { it >= min }
    }

    private fun seal(plaintext: ByteArray, requireExistingKey: Boolean): ByteArray {
        val sealed = cipher.encrypt(plaintext, AAD, requireExistingKey)
        if (sealed.size < SETTINGS_IV_LENGTH + SETTINGS_TAG_LENGTH) throw IOException("sealed settings too short")
        val envelope = ByteArray(MAGIC.size + 1 + sealed.size)
        System.arraycopy(MAGIC, 0, envelope, 0, MAGIC.size)
        envelope[MAGIC.size] = ENVELOPE_VERSION.toByte()
        System.arraycopy(sealed, 0, envelope, MAGIC.size + 1, sealed.size)
        return envelope
    }

    private fun open(envelope: ByteArray): ByteArray {
        if (envelope.size < MAGIC.size + 1 + SETTINGS_IV_LENGTH + SETTINGS_TAG_LENGTH) {
            throw IOException("settings too short")
        }
        for (i in MAGIC.indices) {
            if (envelope[i] != MAGIC[i]) throw IOException("bad settings magic")
        }
        val version = envelope[MAGIC.size].toInt() and 0xFF
        if (version != ENVELOPE_VERSION) throw IOException("unsupported settings version")
        val sealed = envelope.copyOfRange(MAGIC.size + 1, envelope.size)
        return cipher.decrypt(sealed, AAD)
    }

    private fun failure(code: String): String = "{\"ok\":false,\"error\":\"$code\"}"

    private fun successJson(summary: JSONObject): String =
        JSONObject().put("ok", true).put("summary", summary).toString()

    private fun summaryState(state: String): String = JSONObject().put("state", state).toString()

    private fun defaultSettings(): ChatSettings = ChatSettings(
        settingsVersion = 0,
        selectedRoleId = 0,
        roles = listOf(
            ChatRole(
                id = 0,
                name = ChatRules.DEFAULT_ROLE_NAME,
                avatar = ChatRules.DEFAULT_AVATAR,
                rolePrompt = "",
                serviceId = null,
                model = ChatRules.DEFAULT_MODEL,
                reasoningEffort = null,
            ),
        ),
        services = emptyList(),
        streamEnabled = true,
        profile = "",
    )

    private sealed interface ApplyResult {
        data class Applied(val settings: ChatSettings) : ApplyResult
        data class Rejected(val code: String) : ApplyResult
    }

    private sealed interface RawService {
        data object None : RawService
        data class Existing(val serviceId: Any?) : RawService
        data class New(
            val baseUrl: Any?,
            val apiKey: Any?,
            val reuseFromServiceId: Any?,
        ) : RawService
    }

    private data class RawRole(
        val id: Long?,
        val name: Any?,
        val avatar: Any?,
        val rolePrompt: Any?,
        val model: Any?,
        val reasoningEffort: Any?,
        val service: RawService,
    )

    private data class RawUpdateServiceKey(
        val serviceId: Long,
        val apiKey: Any?,
    )

    private data class RawSaveRequest(
        val settingsVersion: Long,
        val role: RawRole,
        val updateServiceKey: RawUpdateServiceKey?,
        val streamEnabled: Boolean?,
    )

    private sealed interface KeyInput {
        data object None : KeyInput
        data class Value(val value: String) : KeyInput
        data object Invalid : KeyInput
    }

    private sealed interface OptionalLong {
        data object Absent : OptionalLong
        data class Present(val value: Long) : OptionalLong
    }

    private sealed interface State {
        data object Missing : State
        data object Unreadable : State
        data object Newer : State
        data class Ok(val settings: ChatSettings) : State
    }

    private enum class WriteOutcome { Written, StorageFailure, UnknownFailure }

    companion object {
        const val SETTINGS_FILE = "settings.bin"
        private const val SETTINGS_VERSION = 2
        private const val ENVELOPE_VERSION = 1
        private val MAGIC = "MCS1".toByteArray(Charsets.US_ASCII)
        private val AAD = "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8)
        private val MISSING = Any()
    }
}

/** 临时文件完整写入并 fsync；不触碰正式文件。 */
internal fun writeSettingsTemp(target: File, bytes: ByteArray) {
    val directory = target.parentFile ?: throw IOException("settings path has no directory")
    if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
        throw IOException("cannot create settings directory")
    }
    FileOutputStream(target).use { output ->
        output.write(bytes)
        output.flush()
        output.fd.sync()
    }
}

/** 原子替换正式文件；不支持原子移动时退回同目录替换。失败时无法确认旧文件状态。 */
internal fun replaceSettingsFile(temp: File, target: File) {
    try {
        Files.move(temp.toPath(), target.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
    } catch (_: AtomicMoveNotSupportedException) {
        Files.move(temp.toPath(), target.toPath(), StandardCopyOption.REPLACE_EXISTING)
    }
}

/** 同步父目录项，确保替换持久化。 */
internal fun syncSettingsDirectory(directory: File) {
    FileChannel.open(directory.toPath(), StandardOpenOption.READ).use { channel ->
        channel.force(true)
    }
}

/** 同步已有设置文件内容，用于重新检查。 */
internal fun syncSettingsFile(file: File) {
    FileInputStream(file).use { input ->
        input.fd.sync()
    }
}

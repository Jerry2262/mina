package com.jerry.mina.chat

import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.StandardCopyOption

internal data class ChatSettings(
    val baseUrl: String,
    val model: String,
    val apiKey: String,
    val source: String,
    val rolePrompt: String = "",
)

/**
 * 设置文件 `settings.bin` 的读写。明文只在加密前的内存中存在；
 * 旧配置可读时复用已有密钥，写入失败保留旧文件。
 */
internal class ChatSettingsStore(
    private val dir: File,
    private val cipher: SettingsCipher,
    private val writer: (File, ByteArray) -> Unit = ::writeSettingsAtomically,
) {
    private val lock = Any()
    private val file = File(dir, SETTINGS_FILE)

    fun summary(): String = synchronized(lock) {
        when (val state = readState()) {
            State.Missing -> "{\"state\":\"missing\"}"
            State.Unreadable -> "{\"state\":\"unreadable\"}"
            is State.Ok -> summaryJson(state.settings).toString()
        }
    }

    fun snapshot(): ChatSettings? = synchronized(lock) {
        (readState() as? State.Ok)?.settings
    }

    fun save(requestJson: String): String {
        val request = parseSaveRequest(requestJson) ?: return failure("invalid")
        return synchronized(lock) { saveLocked(request) }
    }

    private fun saveLocked(request: SaveRequest): String {
        return try {
            val current = (readState() as? State.Ok)?.settings
            val sourceChanged = current != null && current.source != request.baseUrl.source
            val key = when {
                request.apiKey != null -> request.apiKey
                current == null || sourceChanged -> return failure("key_required")
                else -> current.apiKey
            }
            val rolePrompt = when (val update = request.rolePrompt) {
                RolePromptUpdate.Omitted -> current?.rolePrompt ?: ""
                RolePromptUpdate.Clear -> ""
                RolePromptUpdate.Invalid -> return failure("invalid")
                is RolePromptUpdate.Value -> when (val normalized = ChatRules.normalizeRolePrompt(update.value)) {
                    is ChatRules.RolePromptResult.Valid -> normalized.value
                    ChatRules.RolePromptResult.TooLong -> return failure("role_too_long")
                    ChatRules.RolePromptResult.Invalid -> return failure("role_invalid")
                }
            }
            val settings = ChatSettings(
                request.baseUrl.canonical,
                request.model,
                key,
                request.baseUrl.source,
                rolePrompt,
            )
            val plaintext = encodeSettings(settings)
            writer(file, seal(plaintext, requireExistingKey = current != null))
            JSONObject()
                .put("ok", true)
                .put("summary", summaryJson(settings))
                .toString()
        } catch (_: Exception) {
            failure("storage")
        }
    }

    private fun readState(): State {
        return try {
            if (!file.exists()) return State.Missing
            val plaintext = open(file.readBytes())
            val settings = decodeSettings(plaintext) ?: return State.Unreadable
            State.Ok(settings)
        } catch (_: Exception) {
            State.Unreadable
        }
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

    private fun encodeSettings(settings: ChatSettings): ByteArray = JSONObject()
        .put("version", SETTINGS_VERSION)
        .put("base_url", settings.baseUrl)
        .put("model", settings.model)
        .put("api_key", settings.apiKey)
        .put("role_prompt", settings.rolePrompt)
        .toString()
        .toByteArray(Charsets.UTF_8)

    private fun decodeSettings(plaintext: ByteArray): ChatSettings? {
        return try {
            val json = JSONObject(String(plaintext, Charsets.UTF_8))
            val version = json.opt("version")
            if (version !is Int || version != SETTINGS_VERSION) return null
            val base = ChatRules.parseBaseUrl(json.opt("base_url") as? String ?: return null) ?: return null
            val model = ChatRules.normalizeModel(json.opt("model") as? String ?: return null) ?: return null
            val apiKey = ChatRules.normalizeApiKey(json.opt("api_key") as? String ?: return null) ?: return null
            val rolePrompt = (json.opt("role_prompt") as? String)?.let {
                when (val normalized = ChatRules.normalizeRolePrompt(it)) {
                    is ChatRules.RolePromptResult.Valid -> normalized.value
                    else -> ""
                }
            } ?: ""
            ChatSettings(base.canonical, model, apiKey, base.source, rolePrompt)
        } catch (_: Exception) {
            null
        }
    }

    private fun summaryJson(settings: ChatSettings): JSONObject = JSONObject()
        .put("state", "ok")
        .put("baseUrl", settings.baseUrl)
        .put("model", settings.model)
        .put("hasKey", settings.apiKey.isNotEmpty())
        .put("rolePrompt", settings.rolePrompt)

    private fun parseSaveRequest(requestJson: String): SaveRequest? {
        return try {
            val json = JSONObject(requestJson)
            val base = ChatRules.parseBaseUrl(json.opt("baseUrl") as? String ?: return null) ?: return null
            val model = ChatRules.normalizeModel(json.opt("model") as? String ?: return null) ?: return null
            val rawKey = when {
                !json.has("apiKey") || json.isNull("apiKey") -> null
                else -> json.opt("apiKey") as? String ?: return null
            }
            val apiKey = if (rawKey == null || rawKey.isBlank()) null else ChatRules.normalizeApiKey(rawKey) ?: return null
            val rolePrompt = parseRolePromptUpdate(json)
            SaveRequest(base, model, apiKey, rolePrompt)
        } catch (_: Exception) {
            null
        }
    }

    private fun parseRolePromptUpdate(json: JSONObject): RolePromptUpdate {
        if (!json.has("rolePrompt")) return RolePromptUpdate.Omitted
        if (json.isNull("rolePrompt")) return RolePromptUpdate.Clear
        val value = json.opt("rolePrompt") as? String ?: return RolePromptUpdate.Invalid
        return if (value.isEmpty()) RolePromptUpdate.Clear else RolePromptUpdate.Value(value)
    }

    private fun failure(code: String): String = "{\"ok\":false,\"error\":\"$code\"}"

    private sealed interface RolePromptUpdate {
        data object Omitted : RolePromptUpdate
        data object Clear : RolePromptUpdate
        data object Invalid : RolePromptUpdate
        data class Value(val value: String) : RolePromptUpdate
    }

    private data class SaveRequest(
        val baseUrl: ChatRules.BaseUrl,
        val model: String,
        val apiKey: String?,
        val rolePrompt: RolePromptUpdate,
    )

    private sealed interface State {
        data object Missing : State
        data object Unreadable : State
        data class Ok(val settings: ChatSettings) : State
    }

    companion object {
        const val SETTINGS_FILE = "settings.bin"
        private const val SETTINGS_VERSION = 1
        private const val ENVELOPE_VERSION = 1
        private val MAGIC = "MCS1".toByteArray(Charsets.US_ASCII)
        private val AAD = "com.jerry.mina.chat.settings:v1".toByteArray(Charsets.UTF_8)
    }
}

/** 同目录临时文件完整写入并落盘后原子替换；失败时旧文件保持原样。 */
internal fun writeSettingsAtomically(target: File, bytes: ByteArray) {
    val directory = target.parentFile ?: throw IOException("settings path has no directory")
    if (!directory.isDirectory && !directory.mkdirs()) throw IOException("cannot create settings directory")
    val temp = File(directory, target.name + ".tmp")
    try {
        FileOutputStream(temp).use { output ->
            output.write(bytes)
            output.flush()
            output.fd.sync()
        }
        try {
            Files.move(temp.toPath(), target.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
        } catch (_: AtomicMoveNotSupportedException) {
            Files.move(temp.toPath(), target.toPath(), StandardCopyOption.REPLACE_EXISTING)
        }
    } catch (e: Throwable) {
        temp.delete()
        throw e
    }
}

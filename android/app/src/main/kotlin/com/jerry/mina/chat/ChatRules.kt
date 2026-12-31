package com.jerry.mina.chat

import java.net.URI
import java.net.URISyntaxException
import java.util.Locale

/**
 * 基础地址、模型名和密钥的校验与规范化规则。
 * 保存时以这里的结果为准；地址只接受能稳定规范化的 HTTPS 形式。
 */
internal object ChatRules {
    const val MAX_BASE_URL_LENGTH = 2048
    const val MAX_MODEL_LENGTH = 200
    const val MAX_API_KEY_LENGTH = 4096
    const val MAX_ROLE_CHARS = 2000
    const val MAX_PROFILE_CHARS = 1000
    const val MAX_ROLE_NAME_SCALARS = 20
    const val ENDPOINT_SUFFIX = "/chat/completions"
    const val REASONING_EFFORT_BASE_URL = "https://api.deepseek.com"
    const val REASONING_EFFORT_MODEL = "deepseek-flash"
    const val DEFAULT_ROLE_NAME = "mina"
    const val DEFAULT_AVATAR = "sun"
    const val DEFAULT_MODEL = "deepseek-flash"
    val AVATARS = setOf("sun", "moon", "leaf", "star")
    private val REASONING_EFFORTS = setOf("low", "high", "max")

    data class BaseUrl(val canonical: String, val source: String)

    fun parseBaseUrl(raw: String): BaseUrl? {
        val parsed = parseHttps(raw, MAX_BASE_URL_LENGTH, stripTrailingSlashes = true) ?: return null
        if (parsed.path.endsWith(ENDPOINT_SUFFIX)) return null
        return BaseUrl(parsed.canonical, parsed.source)
    }

    /** 端点必须正好是已保存基础地址追加 `/chat/completions` 后的地址。 */
    fun matchesEndpoint(endpointUrl: String, baseUrl: String): Boolean {
        val expected = endpointFor(baseUrl) ?: return false
        val endpoint = parseHttps(
            endpointUrl,
            MAX_BASE_URL_LENGTH + ENDPOINT_SUFFIX.length,
            stripTrailingSlashes = false,
        ) ?: return false
        return endpoint.canonical == expected
    }

    /** 用已保存基础地址的规范形式构造唯一允许请求的端点。 */
    fun endpointFor(baseUrl: String): String? =
        parseBaseUrl(baseUrl)?.let { it.canonical + ENDPOINT_SUFFIX }

    /** 端点 URL 的来源（scheme+规范主机+有效端口）；与基础地址解析不同，允许 `/chat/completions` 路径。 */
    fun endpointSource(endpointUrl: String): String? =
        parseHttps(
            endpointUrl,
            MAX_BASE_URL_LENGTH + ENDPOINT_SUFFIX.length,
            stripTrailingSlashes = false,
        )?.source

    fun matchesEndpointSource(endpointUrl: String, source: String): Boolean =
        endpointSource(endpointUrl) == source

    fun normalizeModel(raw: String): String? {
        val value = trimWhitespace(raw)
        if (value.isEmpty() || value.codePointCount(0, value.length) > MAX_MODEL_LENGTH) return null
        if (value.any { Character.isISOControl(it) }) return null
        return value
    }

    fun normalizeApiKey(raw: String): String? {
        val value = trimWhitespace(raw)
        if (value.isEmpty() || value.codePointCount(0, value.length) > MAX_API_KEY_LENGTH) return null
        if (value.any { Character.isISOControl(it) }) return null
        return value
    }

    sealed interface RoleNameResult {
        data class Valid(val value: String) : RoleNameResult
        data object Invalid : RoleNameResult
    }

    /**
     * 角色名：裁剪首尾 Unicode 空白后 1–20 个 Unicode 标量；
     * 拒绝换行、控制符（含 \n\r\t）及双向覆盖/嵌入/隔离符。
     */
    fun normalizeRoleName(raw: String): RoleNameResult {
        val value = raw.trim { isRoleTrimWhitespace(it) }
        if (value.isEmpty() || value.codePointCount(0, value.length) > MAX_ROLE_NAME_SCALARS) {
            return RoleNameResult.Invalid
        }
        var index = 0
        while (index < value.length) {
            val codePoint = value.codePointAt(index)
            if (Character.isISOControl(codePoint)) return RoleNameResult.Invalid
            val type = Character.getType(codePoint)
            if (type == Character.LINE_SEPARATOR.toInt() || type == Character.PARAGRAPH_SEPARATOR.toInt()) {
                return RoleNameResult.Invalid
            }
            if (
                codePoint in 0x202A..0x202E ||
                codePoint in 0x2066..0x2069 ||
                codePoint == 0x200E ||
                codePoint == 0x200F ||
                codePoint == 0x061C
            ) {
                return RoleNameResult.Invalid
            }
            index += Character.charCount(codePoint)
        }
        return RoleNameResult.Valid(value)
    }

    fun normalizeAvatar(raw: String): String? = raw.takeIf { it in AVATARS }

    sealed interface RolePromptResult {
        data class Valid(val value: String) : RolePromptResult
        data object TooLong : RolePromptResult
        data object Invalid : RolePromptResult
    }

    /**
     * 角色校验顺序：裁剪首尾空白 → 全空白清空 → 2000 个 Unicode 标量上限 → 控制字符。
     * 允许 LF/CR/制表符；长度错误优先于控制字符错误；不静默截断。
     */
    fun normalizeRolePrompt(raw: String): RolePromptResult {
        val value = raw.trim { isRoleTrimWhitespace(it) }
        if (value.isEmpty()) return RolePromptResult.Valid("")
        if (value.codePointCount(0, value.length) > MAX_ROLE_CHARS) return RolePromptResult.TooLong
        if (value.any { Character.isISOControl(it) && it != '\n' && it != '\r' && it != '\t' }) {
            return RolePromptResult.Invalid
        }
        return RolePromptResult.Valid(value)
    }

    sealed interface ProfileResult {
        data class Valid(val value: String) : ProfileResult
        data object TooLong : ProfileResult
        data object Invalid : ProfileResult
    }

    /**
     * 个人档案校验顺序：裁剪首尾空白 → 全空白清空 → 1000 个 Unicode 标量上限 → 控制字符。
     * 允许 LF/CR/制表符与 U+2028/U+2029；长度错误优先于控制字符错误；不截断。
     */
    fun normalizeProfile(raw: String): ProfileResult {
        val value = raw.trim { isRoleTrimWhitespace(it) }
        if (value.isEmpty()) return ProfileResult.Valid("")
        if (value.codePointCount(0, value.length) > MAX_PROFILE_CHARS) return ProfileResult.TooLong
        if (value.any { Character.isISOControl(it) && it != '\n' && it != '\r' && it != '\t' }) {
            return ProfileResult.Invalid
        }
        return ProfileResult.Valid(value)
    }

    /** 与 Rust `str::trim()` 的 Unicode White_Space 集合对齐。 */
    private fun isRoleTrimWhitespace(c: Char): Boolean =
        c == ' ' ||
            c in '\t'..'\r' ||
            c == '\u0085' ||
            c == '\u00A0' ||
            c == '\u1680' ||
            c in '\u2000'..'\u200A' ||
            c == '\u2028' ||
            c == '\u2029' ||
            c == '\u202F' ||
            c == '\u205F' ||
            c == '\u3000'

    /** 只有官方 DeepSeek Flash 配置才接受思考强度；按现有规范化规则精确匹配。 */
    fun isReasoningEffortTarget(baseUrl: String, model: String): Boolean {
        val parsed = parseBaseUrl(baseUrl) ?: return false
        val normalizedModel = normalizeModel(model) ?: return false
        return parsed.canonical == REASONING_EFFORT_BASE_URL && normalizedModel == REASONING_EFFORT_MODEL
    }

    fun isValidReasoningEffort(value: String): Boolean = value in REASONING_EFFORTS

    private data class ParsedHttps(val canonical: String, val source: String, val path: String)

    private fun parseHttps(raw: String, maxLength: Int, stripTrailingSlashes: Boolean): ParsedHttps? {
        val value = trimWhitespace(raw)
        if (value.isEmpty() || value.length > maxLength) return null
        // 只接受可打印 ASCII；非 ASCII、空白和控制字符会让两端解析器产生分歧。
        if (value.any { it.code <= 0x20 || it.code > 0x7E }) return null
        val uri = try {
            URI(value)
        } catch (_: URISyntaxException) {
            return null
        }
        if (!uri.isAbsolute || !uri.scheme.equals("https", ignoreCase = true)) return null
        if (uri.rawUserInfo != null || uri.rawQuery != null || uri.rawFragment != null) return null
        val authority = uri.rawAuthority ?: return null
        if (authority.endsWith(":")) return null // 显式空端口，解析器处理不一致
        val host = uri.host?.lowercase(Locale.ROOT) ?: return null
        if (!validHost(host)) return null
        val port = uri.port
        if (port != -1 && port !in 1..65535) return null
        val rawPath = uri.rawPath ?: ""
        if (!validPath(rawPath)) return null
        if (hasDotSegment(rawPath)) return null
        val path = if (stripTrailingSlashes) rawPath.trimEnd('/') else rawPath
        val effectivePort = if (port == -1) 443 else port
        val authorityCanonical = host + if (effectivePort != 443) ":$effectivePort" else ""
        val canonical = "https://$authorityCanonical$path"
        if (canonical.length > maxLength) return null
        return ParsedHttps(canonical, "https://$authorityCanonical", path)
    }

    private fun validHost(host: String): Boolean {
        if (host.isEmpty()) return false
        if (host.startsWith("[")) {
            if (!host.endsWith("]")) return false
            val inner = host.substring(1, host.length - 1)
            return inner.isNotEmpty() && inner.all { it in '0'..'9' || it in 'a'..'f' || it == ':' || it == '.' }
        }
        if (host.startsWith(".") || host.endsWith(".") || host.contains("..")) return false
        if (!host.all { it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '.' }) return false
        // 数字结尾的主机会被 WHATWG 解析器当作 IPv4 归一化，只接受标准点分四段。
        val labels = host.split('.')
        if (labels.any { it.startsWith('-') || it.endsWith('-') }) return false
        // punycode 与 IDN 同属解析器容易产生分歧的主机，统一拒绝。
        if (labels.any { it.startsWith("xn--") }) return false
        val last = labels.last()
        val lastNumeric = last.all { it in '0'..'9' } ||
            (last.startsWith("0x") && last.length > 2 && last.drop(2).all { it in '0'..'9' || it in 'a'..'f' })
        if (lastNumeric) {
            if (labels.size != 4) return false
            return labels.all { label ->
                label.isNotEmpty() &&
                    label.all { it in '0'..'9' } &&
                    (label == "0" || !label.startsWith("0")) &&
                    label.toIntOrNull() in 0..255
            }
        }
        return true
    }

    private fun validPath(path: String): Boolean {
        var i = 0
        while (i < path.length) {
            val c = path[i]
            when {
                c == '/' -> i++
                c == '%' -> {
                    if (i + 2 >= path.length || !isHex(path[i + 1]) || !isHex(path[i + 2])) return false
                    i += 3
                }
                c in 'A'..'Z' || c in 'a'..'z' || c in '0'..'9' -> i++
                c in "-._~!$&'()*+,;=:@" -> i++
                else -> return false
            }
        }
        return true
    }

    private fun isHex(c: Char): Boolean = c in '0'..'9' || c in 'a'..'f' || c in 'A'..'F'

    private fun hasDotSegment(path: String): Boolean {
        for (segment in path.split('/')) {
            val decoded = segment.replace("%2e", ".", ignoreCase = true)
            if (decoded == "." || decoded == "..") return true
        }
        return false
    }

    private fun trimWhitespace(value: String): String =
        value.trim { it.isWhitespace() || Character.isSpaceChar(it) }
}

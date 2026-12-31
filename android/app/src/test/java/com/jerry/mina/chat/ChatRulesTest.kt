package com.jerry.mina.chat

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatRulesTest {
    @Test
    fun canonicalizesBaseUrlAndCredentialSource() {
        fun parsed(raw: String) = ChatRules.parseBaseUrl(raw)

        assertEquals("https://api.example.com", parsed("https://api.example.com")!!.canonical)
        assertEquals("https://api.example.com", parsed("https://api.example.com")!!.source)

        val upper = parsed("  https://API.Example.COM:443/v1/  ")
        assertNotNull(upper)
        assertEquals("https://api.example.com/v1", upper!!.canonical)
        assertEquals("https://api.example.com", upper.source)

        val customPort = parsed("https://api.example.com:8443/v1///")
        assertEquals("https://api.example.com:8443/v1", customPort!!.canonical)
        assertEquals("https://api.example.com:8443", customPort.source)

        val ipv6 = parsed("https://[2001:DB8::1]:8443/v1/")
        assertEquals("https://[2001:db8::1]:8443/v1", ipv6!!.canonical)
        assertEquals("https://[2001:db8::1]:8443", ipv6.source)

        val ipv6Default = parsed("https://[2001:db8::1]:443/v1")
        assertEquals("https://[2001:db8::1]/v1", ipv6Default!!.canonical)
        assertEquals("https://[2001:db8::1]", ipv6Default.source)

        val encodedPath = parsed("https://api.example.com/openai%2Fv1")
        assertEquals("https://api.example.com/openai%2Fv1", encodedPath!!.canonical)
        assertEquals("https://api.example.com", encodedPath.source)

        val ipv4 = parsed("https://127.0.0.1:8443/v1")
        assertEquals("https://127.0.0.1:8443/v1", ipv4!!.canonical)
        assertEquals("https://127.0.0.1:8443", ipv4.source)
    }

    @Test
    fun rejectsUnsupportedOrAmbiguousBaseUrls() {
        val prefix = "https://api.example.com/"
        val exactLimit = prefix + "a".repeat(ChatRules.MAX_BASE_URL_LENGTH - prefix.length)
        assertEquals(ChatRules.MAX_BASE_URL_LENGTH, ChatRules.parseBaseUrl(exactLimit)!!.canonical.length)
        val rejected = listOf(
            "http://api.example.com/v1",
            "ftp://api.example.com/v1",
            "api.example.com/v1",
            "https://",
            "https:///v1",
            "https://user:pass@api.example.com/v1",
            "https://user@api.example.com/v1",
            "https://api.example.com@evil.example/v1",
            "https://api.example.com%40evil.example/v1",
            "https://api.example.com/v1?x=1",
            "https://api.example.com/v1?",
            "https://api.example.com/v1#frag",
            "https://api.example.com/v1#",
            "https://api.example.com/./v1",
            "https://api.example.com/v1/../v2",
            "https://api.example.com/v1/%2e%2e/v2",
            "https://api.example.com/v1/%2E/v2",
            "https://api.example.com/chat/completions",
            "https://api.example.com/v1/chat/completions",
            "https://api.example.com/v1/chat/completions/",
            "https://api.example.com:0/v1",
            "https://api.example.com:65536/v1",
            "https://api.example.com:/v1",
            "https://api.example.com:abc/v1",
            "https://api_example.com/v1",
            "https://-api.example.com/v1",
            "https://api-.example.com/v1",
            "https://例え.テスト/v1",
            "https://api.example.com/v1/路径",
            "https://xn--fsqu00a.xn--0zwm56d/v1",
            "https://api.xn--example.com/v1",
            "https://api.example.com/v1 bad",
            "https://api.example.com/v1\\evil",
            "https://api.example.com/v1/\"x\"",
            "https://127.1/v1",
            "https://0x7f.0.0.1/v1",
            "https://127.0.0.1.0/v1",
            "https://example.123/v1",
            "https://api.example.com./v1",
            "https://api.example.com..",
            "https://api.example.com/v1/chat/completions?x=1",
            exactLimit + "a",
        )
        for (raw in rejected) {
            assertNull(raw, ChatRules.parseBaseUrl(raw))
        }
    }

    @Test
    fun endpointMustBeSavedBaseUrlPlusChatCompletions() {
        val base = "https://api.example.com/v1"
        assertTrue(ChatRules.matchesEndpoint("https://api.example.com/v1/chat/completions", base))
        assertTrue(ChatRules.matchesEndpoint("https://API.Example.COM:443/v1/chat/completions", base))
        assertTrue(ChatRules.matchesEndpoint("https://api.example.com/chat/completions", "https://api.example.com"))
        assertTrue(
            ChatRules.matchesEndpoint(
                "https://api.example.com/openai%2Fv1/chat/completions",
                "https://api.example.com/openai%2Fv1",
            ),
        )

        val rejected = listOf(
            "http://api.example.com/v1/chat/completions",
            "https://api.example.com/v2/chat/completions",
            "https://evil.example/v1/chat/completions",
            "https://api.example.com/v1/chat/completions/",
            "https://api.example.com/v1/chat/completions?x=1",
            "https://api.example.com/v1/chat/completions#f",
            "https://user@api.example.com/v1/chat/completions",
            "https://api.example.com/v1/./chat/completions",
            "https://api.example.com/v1/../chat/completions",
            "https://api.example.com:8443/v1/chat/completions",
            "https://api.example.com/v1/chat/completions%2F",
            "https://api.example.com/v1/x/chat/completions",
            "https://api.example.com/v1",
            "not a url",
        )
        for (endpoint in rejected) {
            assertFalse(endpoint, ChatRules.matchesEndpoint(endpoint, base))
        }
        assertNull(ChatRules.endpointFor("http://api.example.com/v1"))
        assertEquals(
            "https://api.example.com/v1/chat/completions",
            ChatRules.endpointFor("https://API.Example.COM:443/v1/"),
        )
    }

    @Test
    fun normalizesModelAndApiKey() {
        assertEquals("gpt-4o-mini", ChatRules.normalizeModel("  gpt-4o-mini  "))
        assertEquals("org/model:latest.v1-beta_2", ChatRules.normalizeModel("org/model:latest.v1-beta_2"))
        assertEquals("m".repeat(200), ChatRules.normalizeModel("m".repeat(200)))
        assertNull(ChatRules.normalizeModel(""))
        assertNull(ChatRules.normalizeModel("   "))
        assertNull(ChatRules.normalizeModel("m".repeat(201)))
        assertNull(ChatRules.normalizeModel("m1\nm2"))
        assertNull(ChatRules.normalizeModel("m1\u0000"))
        assertNull(ChatRules.normalizeModel("m1\u007f"))

        assertEquals("sk-key", ChatRules.normalizeApiKey("  sk-key  "))
        assertEquals("k".repeat(4096), ChatRules.normalizeApiKey("k".repeat(4096)))
        assertNull(ChatRules.normalizeApiKey(""))
        assertNull(ChatRules.normalizeApiKey("   "))
        assertNull(ChatRules.normalizeApiKey("k".repeat(4097)))
        assertNull(ChatRules.normalizeApiKey("sk\nkey"))
        assertNull(ChatRules.normalizeApiKey("sk\u0000key"))
        assertNull(ChatRules.normalizeApiKey("sk\rkey"))
    }

    @Test
    fun rolePromptValidationOrderAndUnicodeBoundaries() {
        assertEquals(2000, ChatRules.MAX_ROLE_CHARS)
        val empty = ChatRules.RolePromptResult.Valid("")
        assertEquals(empty, ChatRules.normalizeRolePrompt(""))
        assertEquals(empty, ChatRules.normalizeRolePrompt(" \t\r\n "))
        assertEquals(empty, ChatRules.normalizeRolePrompt("\u3000\n"))
        assertEquals(empty, ChatRules.normalizeRolePrompt("\u0085\u00A0\u3000"))

        assertEquals(
            ChatRules.RolePromptResult.Valid("line1\nline2\tindented"),
            ChatRules.normalizeRolePrompt("  line1\nline2\tindented  "),
        )
        assertEquals(
            ChatRules.RolePromptResult.Valid("line1\n  line2"),
            ChatRules.normalizeRolePrompt("\n  line1\n  line2\n"),
        )

        val exact = "你".repeat(ChatRules.MAX_ROLE_CHARS)
        assertEquals(
            ChatRules.RolePromptResult.Valid(exact),
            ChatRules.normalizeRolePrompt("  $exact  "),
        )
        assertEquals(
            ChatRules.RolePromptResult.TooLong,
            ChatRules.normalizeRolePrompt("你".repeat(ChatRules.MAX_ROLE_CHARS + 1)),
        )
        assertEquals(
            ChatRules.RolePromptResult.TooLong,
            ChatRules.normalizeRolePrompt("a".repeat(ChatRules.MAX_ROLE_CHARS + 1)),
        )
        assertEquals(
            empty,
            ChatRules.normalizeRolePrompt(" ".repeat(ChatRules.MAX_ROLE_CHARS + 1)),
        )
        assertEquals(
            ChatRules.RolePromptResult.Valid("a" + "b".repeat(ChatRules.MAX_ROLE_CHARS - 1)),
            ChatRules.normalizeRolePrompt(
                " ".repeat(10) + "a" + "b".repeat(ChatRules.MAX_ROLE_CHARS - 1),
            ),
        )

        val emoji = "😀".repeat(ChatRules.MAX_ROLE_CHARS)
        assertEquals(4000, emoji.length)
        assertEquals(ChatRules.RolePromptResult.Valid(emoji), ChatRules.normalizeRolePrompt(emoji))
        assertEquals(
            ChatRules.RolePromptResult.TooLong,
            ChatRules.normalizeRolePrompt(emoji + "😀"),
        )

        assertEquals(
            ChatRules.RolePromptResult.Valid("line1\r\n\tline2"),
            ChatRules.normalizeRolePrompt("line1\r\n\tline2"),
        )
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
            assertEquals(bad, ChatRules.RolePromptResult.Invalid, ChatRules.normalizeRolePrompt(bad))
        }

        // 长度错误优先于控制字符错误。
        assertEquals(
            ChatRules.RolePromptResult.TooLong,
            ChatRules.normalizeRolePrompt("a".repeat(ChatRules.MAX_ROLE_CHARS) + "\u0000"),
        )
        assertEquals(
            ChatRules.RolePromptResult.Invalid,
            ChatRules.normalizeRolePrompt("a".repeat(ChatRules.MAX_ROLE_CHARS - 1) + "\u0000"),
        )
        // U+001C–U+001F 不是 Rust trim 的空白，不被裁剪，按控制字符拒绝。
        assertEquals(
            ChatRules.RolePromptResult.Invalid,
            ChatRules.normalizeRolePrompt("\u001Cabc"),
        )
    }

    @Test
    fun onlyOfficialDeepSeekFlashIsAReasoningEffortTarget() {
        val targets = listOf(
            "https://api.deepseek.com" to "deepseek-flash",
            "https://api.deepseek.com/" to "deepseek-flash",
            "  https://API.DeepSeek.COM:443/  " to "  deepseek-flash  ",
            "https://api.deepseek.com:443" to "deepseek-flash",
        )
        for ((base, model) in targets) {
            assertTrue("$base / $model", ChatRules.isReasoningEffortTarget(base, model))
        }

        val others = listOf(
            "https://api.deepseek.com/v1" to "deepseek-flash",
            "https://api.deepseek.com/openai" to "deepseek-flash",
            "https://api.deepseek.com:8443" to "deepseek-flash",
            "https://api.deepseek.com" to "deepseek-v4-flash",
            "https://api.deepseek.com" to "deepseek-v4-pro",
            "https://api.deepseek.com" to "DeepSeek-Flash",
            "https://api.deepseek.com" to "deepseek-flash-v2",
            "https://api.deepseek.com" to "deepseek\nflash",
            "https://api.example.com" to "deepseek-flash",
            "https://proxy.example/v1" to "deepseek-flash",
            "http://api.deepseek.com" to "deepseek-flash",
            "https://api.deepseek.com./" to "deepseek-flash",
            "https://api.deepseek.com/chat/completions" to "deepseek-flash",
            "not a url" to "deepseek-flash",
            "" to "deepseek-flash",
        )
        for ((base, model) in others) {
            assertFalse("$base / $model", ChatRules.isReasoningEffortTarget(base, model))
        }
    }

    @Test
    fun reasoningEffortValuesAreStrict() {
        for (value in listOf("low", "high", "max")) {
            assertTrue(value, ChatRules.isValidReasoningEffort(value))
        }
        for (value in listOf(
            "",
            "none",
            "medium",
            "minimal",
            "xhigh",
            "default",
            "LOW",
            "High",
            "Max",
            " low",
            "high ",
            "max\n",
            "null",
        )) {
            assertFalse(value, ChatRules.isValidReasoningEffort(value))
        }
    }

    @Test
    fun roleNameTrimsUnicodeWhitespaceAndCountsScalars() {
        fun valid(raw: String): String {
            val result = ChatRules.normalizeRoleName(raw)
            assertTrue("expected valid: <$raw>", result is ChatRules.RoleNameResult.Valid)
            return (result as ChatRules.RoleNameResult.Valid).value
        }

        fun invalid(raw: String) {
            assertTrue("expected invalid: <$raw>", ChatRules.normalizeRoleName(raw) is ChatRules.RoleNameResult.Invalid)
        }

        assertEquals("阿禾", valid(" \u3000阿禾\u00A0 "))
        assertEquals("a b", valid("a b"))
        assertEquals("😀".repeat(20), valid("😀".repeat(20)))
        assertEquals("미나", valid("미나"))
        invalid("")
        invalid(" \u3000 ")
        invalid("a".repeat(21))
        invalid("😀".repeat(21))
        invalid("a\nb")
        invalid("a\rb")
        invalid("a\tb")
        invalid("a\u0000b")
        invalid("a\u0085b")
        invalid("a\u2028b")
        invalid("a\u2029b")
        invalid("a\u202Ab")
        invalid("a\u202Bb")
        invalid("a\u202Cb")
        invalid("a\u202Db")
        invalid("a\u202Eb")
        invalid("a\u2066b")
        invalid("a\u2067b")
        invalid("a\u2068b")
        invalid("a\u2069b")
        invalid("a\u200Eb")
        invalid("a\u200Fb")
        invalid("a\u061Cb")
    }

    @Test
    fun avatarsAreStrictlySunMoonLeafStar() {
        for (avatar in listOf("sun", "moon", "leaf", "star")) {
            assertEquals(avatar, ChatRules.normalizeAvatar(avatar))
        }
        for (bad in listOf("", "Sun", "MOON", "dog", " sun", "sun ")) {
            assertNull(bad, ChatRules.normalizeAvatar(bad))
        }
    }

    @Test
    fun endpointSourceMatchesBaseSourceForFullEndpoint() {
        assertEquals("https://api.example.com", ChatRules.endpointSource("https://api.example.com/v1/chat/completions"))
        assertEquals(
            "https://api.example.com",
            ChatRules.endpointSource("https://API.Example.COM:443/v1/chat/completions"),
        )
        assertEquals(
            "https://api.example.com:8443",
            ChatRules.endpointSource("https://api.example.com:8443/v1/chat/completions"),
        )
        assertNull(ChatRules.endpointSource("http://api.example.com/v1/chat/completions"))
        assertNull(ChatRules.endpointSource("https://api.example.com/v1/chat/completions?x=1"))
        assertNull(ChatRules.endpointSource("https://user@api.example.com/v1/chat/completions"))
        assertNull(ChatRules.endpointSource("not a url"))

        assertTrue(
            ChatRules.matchesEndpointSource(
                "https://API.Example.COM:443/v1/chat/completions",
                "https://api.example.com",
            ),
        )
        assertFalse(
            ChatRules.matchesEndpointSource(
                "https://api.example.com:8443/v1/chat/completions",
                "https://api.example.com",
            ),
        )
        assertFalse(
            ChatRules.matchesEndpointSource(
                "https://other.example.com/v1/chat/completions",
                "https://api.example.com",
            ),
        )
        assertTrue(ChatRules.matchesEndpoint("https://api.example.com/v1/chat/completions", "https://api.example.com/v1"))
        assertFalse(ChatRules.matchesEndpoint("https://api.example.com/v2/chat/completions", "https://api.example.com/v1"))
    }

    @Test
    fun profileNormalizationMatchesTrimScalarAndControlRules() {
        assertEquals(1000, ChatRules.MAX_PROFILE_CHARS)

        fun valid(raw: String, expected: String) {
            assertEquals(ChatRules.ProfileResult.Valid(expected), ChatRules.normalizeProfile(raw))
        }

        fun assertTooLong(raw: String) {
            assertEquals(ChatRules.ProfileResult.TooLong, ChatRules.normalizeProfile(raw))
        }

        fun assertInvalid(raw: String) {
            assertEquals(ChatRules.ProfileResult.Invalid, ChatRules.normalizeProfile(raw))
        }

        valid("", "")
        valid(" \t\r\n ", "")
        valid("\u0085\u00A0\u3000", "")
        valid(" ".repeat(ChatRules.MAX_PROFILE_CHARS + 1), "")
        valid("  line1\nline2\tindented  ", "line1\nline2\tindented")
        valid("\n  line1\n  line2\n", "line1\n  line2")
        valid("a\nb\rc\td", "a\nb\rc\td")
        valid("a\u2028b\u2029c\r\n\td", "a\u2028b\u2029c\r\n\td")
        valid("  \u2028line\u2029  ", "line")

        val exact = "你".repeat(ChatRules.MAX_PROFILE_CHARS)
        valid("  $exact  ", exact)
        valid("😀".repeat(ChatRules.MAX_PROFILE_CHARS), "😀".repeat(ChatRules.MAX_PROFILE_CHARS))
        assertTooLong("你".repeat(ChatRules.MAX_PROFILE_CHARS + 1))
        assertTooLong("a".repeat(ChatRules.MAX_PROFILE_CHARS + 1))
        assertTooLong("😀".repeat(ChatRules.MAX_PROFILE_CHARS + 1))
        assertTooLong("a".repeat(ChatRules.MAX_PROFILE_CHARS) + "\u0000")

        assertInvalid("a".repeat(ChatRules.MAX_PROFILE_CHARS - 1) + "\u0000")
        for (bad in listOf(
            "a\u0000b",
            "a\u0001b",
            "a\u0008b",
            "a\u000Bb",
            "a\u001Cb",
            "a\u007Fb",
            "a\u0085b",
            "a\u009Fb",
        )) {
            assertInvalid(bad)
        }
    }
}

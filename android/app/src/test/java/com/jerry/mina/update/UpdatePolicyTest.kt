package com.jerry.mina.update

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.OutputStream
import java.net.URI

class UpdatePolicyTest {
    // SHA-256 of the three bytes "abc".
    private val release = Update("0.1.1", 101, 3,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    private val installed = ApkIdentity("com.jerry.mina", "0.1.0", 100, setOf("signer"))
    private val apk = installed.copy(versionName = "0.1.1", versionCode = 101)

    @Test fun requiresCanonicalVersionAndBoundedMetadata() {
        assertEquals("https://github.com/Jerry2262/mina/releases/download/v0.1.1/mina-0.1.1.apk",
            release.apkUri.toString())
        for (version in listOf("0.1.01", "0.1.1-rc1", "0.1.1/../apk", "0.1.1\n", "0.0.101", "0.100.0")) {
            assertThrows(IllegalArgumentException::class.java) { release.copy(versionName = version) }
        }
        assertThrows(IllegalArgumentException::class.java) { release.copy(versionCode = 102) }
        assertThrows(IllegalArgumentException::class.java) { release.copy(size = 0) }
        assertThrows(IllegalArgumentException::class.java) { release.copy(size = 128L * 1024 * 1024 + 1) }
        assertThrows(IllegalArgumentException::class.java) { release.copy(sha256 = "g".repeat(64)) }
    }

    @Test fun verifiesActualApkAndRejectsDowngradeOrMismatchedSigners() {
        assertTrue(release.accepts(installed, apk))
        assertFalse(release.accepts(apk, apk))
        assertFalse(release.accepts(installed.copy(versionCode = 102), apk))
        assertFalse(release.accepts(installed, apk.copy(packageName = "other")))
        assertFalse(release.accepts(installed, apk.copy(versionCode = 102)))
        assertFalse(release.accepts(installed, apk.copy(versionName = "0.1.2")))
        assertFalse(release.accepts(installed, apk.copy(signers = setOf("another"))))
        assertFalse(release.accepts(installed, apk.copy(signers = setOf("signer", "extra"))))
        assertFalse(release.accepts(installed.copy(signers = emptySet()), apk.copy(signers = emptySet())))
    }

    @Test fun onlyFollowsHttpsReleaseRedirects() {
        assertTrue(isReleaseUri(release.apkUri))
        assertTrue(isReleaseUri(URI("https://release-assets.githubusercontent.com/id?sig=abc")))
        for (url in listOf("http://release-assets.githubusercontent.com/id", "https://evil.example/id",
            "https://github.com.evil.example/id", "https://github.com@evil.example/id",
            "https://evil.example@github.com/Jerry2262/mina/releases/download/id",
            "https://github.com:8443/Jerry2262/mina/releases/download/id", "https://github.com/other/repo")) {
            assertFalse(url, isReleaseUri(URI(url)))
        }
    }

    @Test fun rejectsTruncatedOversizedAndCorruptedStreams() {
        val output = ByteArrayOutputStream()
        release.copyVerified("abc".byteInputStream(), output)
        assertEquals("abc", output.toString("UTF-8"))
        output.reset()
        assertThrows(DownloadInterrupted::class.java) {
            release.copyVerified("ab".byteInputStream(), output)
        }
        assertTrue(output.size() <= release.size)
        output.reset()
        assertThrows(PayloadTooLarge::class.java) {
            release.copyVerified("abcd".byteInputStream(), output)
        }
        assertTrue(output.size() <= release.size)
        output.reset()
        assertThrows(VerificationFailed::class.java) {
            release.copyVerified("xyz".byteInputStream(), output)
        }
        assertTrue(output.size() <= release.size)
    }

    @Test fun reportsActualProgressThenVerificationBeforeCheckingHash() {
        val events = mutableListOf<String>()
        val output = ByteArrayOutputStream()
        release.copyVerified(
            "abc".byteInputStream(),
            output,
            onProgress = { events += "progress:$it" },
            onVerifying = { events += "verifying" },
        )
        assertEquals("abc", output.toString("UTF-8"))
        assertEquals(listOf("progress:3", "verifying"), events)

        val failedEvents = mutableListOf<String>()
        assertThrows(VerificationFailed::class.java) {
            release.copyVerified(
                "xyz".byteInputStream(),
                ByteArrayOutputStream(),
                onProgress = { failedEvents += "progress:$it" },
                onVerifying = { failedEvents += "verifying" },
            )
        }
        assertEquals(listOf("progress:3", "verifying"), failedEvents)

        // 未收满声明大小就结束属于下载中断，不进入校验阶段。
        val truncatedEvents = mutableListOf<String>()
        assertThrows(DownloadInterrupted::class.java) {
            release.copyVerified(
                "ab".byteInputStream(),
                ByteArrayOutputStream(),
                onProgress = { truncatedEvents += "progress:$it" },
                onVerifying = { truncatedEvents += "verifying" },
            )
        }
        assertEquals(listOf("progress:2"), truncatedEvents)
    }

    @Test fun boundedCopyReportsActualBytesAndStopsBeforeWritingPastLimit() {
        val data = ByteArray(70_000) { 1 }
        val progress = mutableListOf<Long>()
        val output = ByteArrayOutputStream()
        assertEquals(70_000L, copyBounded(data.inputStream(), output, 70_000) { progress += it })
        assertEquals(listOf(32_768L, 65_536L, 70_000L), progress)
        assertEquals(70_000, output.size())

        val oversized = ByteArray(70_001) { 1 }
        val limited = ByteArrayOutputStream()
        val limitedProgress = mutableListOf<Long>()
        assertThrows(PayloadTooLarge::class.java) {
            copyBounded(oversized.inputStream(), limited, 70_000) { limitedProgress += it }
        }
        assertTrue(limited.size() <= 70_000)
        assertTrue(limitedProgress.all { it <= 70_000 })
    }

    @Test fun storageOutputWrapsWriteFailuresSoTheyAreNotClassifiedAsNetworkErrors() {
        val full = StorageOutputStream(object : OutputStream() {
            override fun write(b: Int) = throw IOException("write failed: ENOSPC (No space left on device)")
        })
        val error = assertThrows(StorageWriteFailed::class.java) { full.write(byteArrayOf(1)) }
        assertEquals(
            FailureCause.STORAGE_INSUFFICIENT,
            UpdateFailures.download(error, receiving = true, packageSize = release.size).cause,
        )

        val denied = StorageOutputStream(object : OutputStream() {
            override fun write(b: Int) = throw IOException("Permission denied")
        })
        val deniedError = assertThrows(StorageWriteFailed::class.java) { denied.write(byteArrayOf(1)) }
        assertEquals(
            FailureCause.STORAGE_WRITE,
            UpdateFailures.download(deniedError, receiving = true, packageSize = release.size).cause,
        )
        assertTrue(UpdateFailures.download(deniedError, receiving = true, packageSize = release.size).packageSize == null)
    }
}

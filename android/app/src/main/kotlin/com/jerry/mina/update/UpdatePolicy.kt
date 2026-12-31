package com.jerry.mina.update

import java.io.IOException
import java.io.InputStream
import java.io.InterruptedIOException
import java.io.OutputStream
import java.net.URI
import java.security.DigestOutputStream
import java.security.MessageDigest

internal const val RELEASES = "https://github.com/Jerry2262/mina/releases"

// GitHub 将 Release 附件重定向到带时效签名的下载域名；每跳都要先检查再连接。
internal fun isReleaseUri(uri: URI): Boolean {
    if (uri.scheme != "https" || uri.userInfo != null || uri.port !in listOf(-1, 443)) return false
    return when (uri.host) {
        "github.com" -> uri.normalize().path.startsWith("/Jerry2262/mina/releases/")
        "release-assets.githubusercontent.com", "objects.githubusercontent.com" -> true
        else -> false
    }
}

internal data class ApkIdentity(
    val packageName: String,
    val versionName: String?,
    val versionCode: Long,
    val signers: Set<String>,
)

internal data class Update(val versionName: String, val versionCode: Long, val size: Long, val sha256: String) {
    init {
        require(versionName.matches(Regex("(0|[1-9][0-9]{0,5})(\\.(0|[1-9][0-9]?)){2}")))
        val (major, minor, patch) = versionName.split('.').map { it.toLong() }
        require(versionCode in 1..2_100_000_000L && versionCode == major * 10000 + minor * 100 + patch)
        require(size in 1..128L * 1024 * 1024)
        require(sha256.matches(Regex("[0-9a-f]{64}")))
    }

    val apkUri: URI = URI("$RELEASES/download/v$versionName/mina-$versionName.apk")

    fun accepts(installed: ApkIdentity, archive: ApkIdentity): Boolean =
        archive.packageName == installed.packageName && archive.versionName == versionName &&
            archive.versionCode == versionCode && versionCode > installed.versionCode &&
            installed.signers.isNotEmpty() && archive.signers == installed.signers

    fun copyVerified(
        input: InputStream,
        output: OutputStream,
        onProgress: (Long) -> Unit = {},
        onVerifying: () -> Unit = {},
    ) {
        val hash = MessageDigest.getInstance("SHA-256")
        val total = copyBounded(input, DigestOutputStream(output, hash), size, onProgress)
        // 收满声明大小才进入校验；此前连接结束一律按下载中断处理，不显示校验阶段。
        if (total < size) throw DownloadInterrupted()
        onVerifying()
        if (hash.digest().joinToString("") { "%02x".format(it) } != sha256) throw VerificationFailed()
    }
}

// 本地文件写入失败单独记录，避免把存储错误当作网络错误；ENOSPC 由 storageIsFull 识别。
internal class StorageOutputStream(private val delegate: OutputStream) : OutputStream() {
    override fun write(b: Int) = guard { delegate.write(b) }

    override fun write(b: ByteArray, off: Int, len: Int) = guard { delegate.write(b, off, len) }

    override fun flush() = guard { delegate.flush() }

    override fun close() = guard { delegate.close() }

    private fun guard(block: () -> Unit) {
        try {
            block()
        } catch (error: IOException) {
            throw StorageWriteFailed(error)
        }
    }
}

// 不依赖 Content-Length：分块传输、声明长度错误和用户离开页面都必须安全终止。
internal fun copyBounded(
    input: InputStream,
    output: OutputStream,
    limit: Long,
    onProgress: (Long) -> Unit = {},
): Long {
    val buffer = ByteArray(32 * 1024)
    var total = 0L
    while (true) {
        if (Thread.currentThread().isInterrupted) throw InterruptedIOException()
        val count = input.read(buffer)
        if (count < 0) return total
        total += count
        // 超过清单大小按校验不通过处理，不再写入超出的字节。
        if (total > limit) throw PayloadTooLarge()
        output.write(buffer, 0, count)
        onProgress(total)
    }
}

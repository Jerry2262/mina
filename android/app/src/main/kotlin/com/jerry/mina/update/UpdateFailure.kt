package com.jerry.mina.update

import org.json.JSONException
import java.io.IOException
import java.security.cert.CertificateException
import javax.net.ssl.SSLException

internal enum class UpdateStage { CHECK, DOWNLOAD, VERIFY, INSTALL }

internal enum class FailureCause {
    NETWORK,
    ADDRESS_UNSAFE,
    TLS,
    HTTP,
    NOT_FOUND,
    INVALID_INFO,
    DOWNLOAD_INTERRUPTED,
    STORAGE_INSUFFICIENT,
    STORAGE_WRITE,
    VERIFY,
    PERMISSION_NOT_GRANTED,
    INSTALLER_NOT_COMPLETED,
    SETTINGS_OPEN_FAILED,
    INSTALLER_OPEN_FAILED,
    PACKAGE_UNAVAILABLE,
    UNKNOWN,
}

/**
 * 失败说明的结构化结果：阶段、实际原因、主按钮动作与仅在存储不足时附带的安装包大小。
 * 固定文案由 UpdateText 渲染，不携带异常原文、状态码、地址或摘要。
 */
internal data class UpdateFailure(
    val stage: UpdateStage,
    val cause: FailureCause,
    val action: RetryAction,
    val packageSize: Long? = null,
)

// 在实际发生位置抛出的类型化错误，分类不依赖异常文本或笼统的异常类型。
internal class UnsafeAddress : Exception()
internal class ReleaseNotFound : Exception()
internal class HttpFailure : Exception()
internal class InvalidUpdateInfo : Exception()
internal class DownloadInterrupted : Exception()
internal class PayloadTooLarge : Exception()
internal class VerificationFailed : Exception()
internal class UnknownUpdateFailure : Exception()
internal class StorageWriteFailed(cause: Throwable) : Exception(cause)

// 下载流程在记录“是否已收到 200 响应”后给出的已分类结果。
internal class FailedUpdate(val failure: UpdateFailure) : Exception()

internal object UpdateFailures {
    private fun actionFor(stage: UpdateStage): RetryAction = when (stage) {
        UpdateStage.CHECK -> RetryAction.CHECK
        UpdateStage.DOWNLOAD, UpdateStage.VERIFY -> RetryAction.DOWNLOAD
        UpdateStage.INSTALL -> RetryAction.INSTALL
    }

    fun unknown(stage: UpdateStage): UpdateFailure =
        UpdateFailure(stage, FailureCause.UNKNOWN, actionFor(stage))

    /** 安装准备回退：更新信息仍在时可重新下载，否则只能重新检查。 */
    fun packageUnavailable(updateInfoAvailable: Boolean): UpdateFailure = UpdateFailure(
        UpdateStage.INSTALL,
        FailureCause.PACKAGE_UNAVAILABLE,
        if (updateInfoAvailable) RetryAction.DOWNLOAD else RetryAction.CHECK,
    )

    /** 显示安装准备失败说明前核实已验证安装包与更新信息；任一缺失进入回退状态。 */
    fun install(cause: FailureCause, packageAvailable: Boolean, updateInfoAvailable: Boolean): UpdateFailure =
        if (packageAvailable && updateInfoAvailable) {
            UpdateFailure(UpdateStage.INSTALL, cause, RetryAction.INSTALL)
        } else {
            packageUnavailable(updateInfoAvailable)
        }

    fun check(error: Throwable): UpdateFailure = when {
        error is UnsafeAddress -> failure(UpdateStage.CHECK, FailureCause.ADDRESS_UNSAFE)
        error.isTls() -> failure(UpdateStage.CHECK, FailureCause.TLS)
        error is ReleaseNotFound -> failure(UpdateStage.CHECK, FailureCause.NOT_FOUND)
        error is HttpFailure -> failure(UpdateStage.CHECK, FailureCause.HTTP)
        error is InvalidUpdateInfo || error is PayloadTooLarge || error is JSONException ||
            error is IllegalArgumentException -> failure(UpdateStage.CHECK, FailureCause.INVALID_INFO)
        error is IOException -> failure(UpdateStage.CHECK, FailureCause.NETWORK)
        else -> unknown(UpdateStage.CHECK)
    }

    fun download(error: Throwable, receiving: Boolean, packageSize: Long): UpdateFailure = when {
        error is UnsafeAddress -> failure(UpdateStage.DOWNLOAD, FailureCause.ADDRESS_UNSAFE)
        error.isTls() -> failure(UpdateStage.DOWNLOAD, FailureCause.TLS)
        error is ReleaseNotFound -> failure(UpdateStage.DOWNLOAD, FailureCause.NOT_FOUND)
        error is HttpFailure -> failure(UpdateStage.DOWNLOAD, FailureCause.HTTP)
        error is PayloadTooLarge || error is VerificationFailed -> UpdateFailure(
            UpdateStage.VERIFY,
            FailureCause.VERIFY,
            RetryAction.DOWNLOAD,
        )
        error is StorageWriteFailed -> {
            val insufficient = storageIsFull(error)
            UpdateFailure(
                UpdateStage.DOWNLOAD,
                if (insufficient) FailureCause.STORAGE_INSUFFICIENT else FailureCause.STORAGE_WRITE,
                RetryAction.DOWNLOAD,
                packageSize = if (insufficient) packageSize else null,
            )
        }
        error is DownloadInterrupted -> failure(UpdateStage.DOWNLOAD, FailureCause.DOWNLOAD_INTERRUPTED)
        error is IOException -> failure(
            UpdateStage.DOWNLOAD,
            if (receiving) FailureCause.DOWNLOAD_INTERRUPTED else FailureCause.NETWORK,
        )
        else -> unknown(UpdateStage.DOWNLOAD)
    }

    private fun failure(stage: UpdateStage, cause: FailureCause): UpdateFailure =
        UpdateFailure(stage, cause, actionFor(stage))
}

private fun Throwable.isTls(): Boolean {
    var current: Throwable? = this
    var depth = 0
    while (current != null && depth < 8) {
        if (current is SSLException || current is CertificateException) return true
        val next = current.cause
        if (next === current) break
        current = next
        depth++
    }
    return false
}

// “No space left on device”/ENOSPC 是 Linux/Android 写满时的事实；ErrnoException 的 errno=28 为 ENOSPC。
internal fun storageIsFull(error: Throwable): Boolean {
    var current: Throwable? = error
    var depth = 0
    while (current != null && depth < 16) {
        val message = current.message
        if (message != null &&
            (message.contains("ENOSPC") || message.contains("No space left on device", ignoreCase = true))
        ) {
            return true
        }
        if (current.javaClass.name == "android.system.ErrnoException") {
            val errno = runCatching { current.javaClass.getField("errno").getInt(current) }.getOrNull()
            if (errno == ENOSPC) return true
        }
        val next = current.cause
        if (next === current) break
        current = next
        depth++
    }
    return false
}

private const val ENOSPC = 28

internal sealed interface RetryOutcome {
    data object Check : RetryOutcome
    data object Download : RetryOutcome
    data object Install : RetryOutcome
    data class Unavailable(val failure: UpdateFailure) : RetryOutcome
}

internal object RetryPolicy {
    /**
     * 只有用户点击失败状态的主按钮才调用；任何分支都不会自动开始检查、下载或安装。
     * 更新信息或已验证安装包缺失时返回回退说明，等待用户再点击明确的主按钮。
     */
    fun resolve(
        failure: UpdateFailure,
        hasUpdateInfo: Boolean,
        hasVerifiedPackage: Boolean,
    ): RetryOutcome = when (failure.action) {
        RetryAction.CHECK -> RetryOutcome.Check
        RetryAction.DOWNLOAD -> if (hasUpdateInfo) {
            RetryOutcome.Download
        } else {
            RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(false))
        }
        RetryAction.INSTALL -> if (hasUpdateInfo && hasVerifiedPackage) {
            RetryOutcome.Install
        } else {
            RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(hasUpdateInfo))
        }
    }
}

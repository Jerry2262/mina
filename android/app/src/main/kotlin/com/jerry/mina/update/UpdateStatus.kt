package com.jerry.mina.update

import java.util.Locale

internal enum class CheckStep { CHECKING, CONNECTING, READING }

internal enum class RetryAction { CHECK, DOWNLOAD, INSTALL }

internal sealed interface UpdateStatus {
    data object Idle : UpdateStatus
    data class Checking(val step: CheckStep) : UpdateStatus
    data object UpToDate : UpdateStatus
    data class Available(val update: Update) : UpdateStatus
    data class Downloading(val update: Update, val progress: DownloadProgress?) : UpdateStatus
    data class Verifying(val update: Update) : UpdateStatus
    data class Ready(val update: Update) : UpdateStatus
    data class AwaitingPermission(val update: Update) : UpdateStatus
    data class Installing(val update: Update) : UpdateStatus
    data class Failed(val failure: UpdateFailure) : UpdateStatus
}

internal val UpdateStatus.canCheck: Boolean
    get() = when (this) {
        UpdateStatus.Idle, UpdateStatus.UpToDate, is UpdateStatus.Available,
        is UpdateStatus.Failed, is UpdateStatus.Installing -> true
        else -> false
    }

internal val UpdateStatus.canDownload: Boolean get() = this is UpdateStatus.Available

internal val UpdateStatus.canRetry: Boolean get() = this is UpdateStatus.Failed

internal val UpdateStatus.retryAction: RetryAction? get() = (this as? UpdateStatus.Failed)?.failure?.action

internal val UpdateStatus.isWorking: Boolean
    get() = this is UpdateStatus.Checking || this is UpdateStatus.Downloading || this is UpdateStatus.Verifying

internal val UpdateStatus.indeterminate: Boolean
    get() = this is UpdateStatus.Checking || this is UpdateStatus.Verifying ||
        (this is UpdateStatus.Downloading && progress == null)

internal data class FailureCopy(
    val title: String,
    val description: String,
    val primaryLabel: String,
    val showCheck: Boolean,
)

internal object UpdateText {
    const val CHECK = "检查更新"
    const val DOWNLOAD = "下载"
    const val RECHECK = "重新检查"
    const val REDOWNLOAD = "重新下载"
    const val CONTINUE_INSTALL = "继续安装"
    const val INITIAL = "尚未检查更新"
    const val CHECKING = "正在检查更新…"
    const val CONNECTING_SOURCE = "正在连接更新源…"
    const val READING_INFO = "正在读取更新信息…"
    const val UP_TO_DATE = "当前已是最新版本"
    const val CONNECTING_DOWNLOAD = "正在连接下载地址…"
    const val VERIFYING = "正在校验安装包…"
    const val READY = "安装包验证通过，等待确认安装"
    const val AWAITING_PERMISSION = "请在系统设置中允许 mina 安装应用，返回后继续"
    const val INSTALLER_OPENED = "已打开系统安装器，请按系统提示确认安装"
    const val READY_DIALOG_TITLE = "安装包验证通过"
    const val READY_DIALOG_MESSAGE_INSTALL = "即将打开系统安装器。"
    const val READY_DIALOG_MESSAGE_PERMISSION = "请先在系统设置中允许 mina 安装应用，返回后继续。"
    const val BUTTON_INSTALL = "安装"
    const val BUTTON_SETTINGS = "去设置"
    const val BUTTON_CANCEL = "取消"

    private const val UNKNOWN_TITLE = "更新未完成"
    private const val CHECK_FAILED_TITLE = "检查更新未完成"
    private const val DOWNLOAD_FAILED_TITLE = "下载未完成"
    private const val VERIFY_FAILED_TITLE = "安装包校验未通过"
    private const val INSTALL_FAILED_TITLE = "安装未完成"

    private const val CHECK_RETENTION = "未安装新版本，当前版本仍可使用；没有已验证的安装包。"
    private const val DOWNLOAD_RETENTION = "未安装新版本，当前版本仍可使用；没有保留下载进度或已验证的安装包。"
    private const val VERIFY_RETENTION = "已拒绝安装，未安装任何内容，当前版本仍可使用；没有已验证的安装包。"
    private const val INSTALL_RETENTION = "未安装新版本，当前版本仍可使用；已验证的安装包仍保留，无需重新下载。"
    private const val INSTALL_UNAVAILABLE_RETENTION =
        "未安装新版本，当前版本仍可使用；没有可用于继续安装的已验证安装包。"

    private data class CauseCopy(val reason: String, val next: String)

    fun status(status: UpdateStatus): String = when (status) {
        UpdateStatus.Idle -> INITIAL
        is UpdateStatus.Checking -> when (status.step) {
            CheckStep.CHECKING -> CHECKING
            CheckStep.CONNECTING -> CONNECTING_SOURCE
            CheckStep.READING -> READING_INFO
        }
        UpdateStatus.UpToDate -> UP_TO_DATE
        is UpdateStatus.Available -> "发现新版本 ${status.update.versionName}（约 ${formatBytes(status.update.size)}）"
        is UpdateStatus.Downloading -> status.progress?.let(::downloading) ?: CONNECTING_DOWNLOAD
        is UpdateStatus.Verifying -> VERIFYING
        is UpdateStatus.Ready -> READY
        is UpdateStatus.AwaitingPermission -> AWAITING_PERMISSION
        is UpdateStatus.Installing -> INSTALLER_OPENED
        is UpdateStatus.Failed -> failure(status.failure).let { "${it.title}\n${it.description}" }
    }

    fun downloading(progress: DownloadProgress): String =
        "正在下载 ${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}（${progress.percent}%）"

    /**
     * 失败说明：标题、原因句、保留句、下一步句和一个主按钮；标题与说明一起渲染在
     * 同一个状态节点中，供读屏一次播报。无法确认的阶段/原因组合按未知原因处理。
     */
    fun failure(result: UpdateFailure): FailureCopy {
        val known = if (result.cause == FailureCause.UNKNOWN) null else knownCopy(result)
        val title: String
        val reason: String
        val next: String
        if (known == null) {
            title = UNKNOWN_TITLE
            val (stageName, stageNext) = unknownStage(result.stage)
            reason = "在${stageName}时遇到未知问题。"
            next = stageNext
        } else {
            title = stageTitle(result.stage)
            reason = known.reason
            next = known.next
        }
        return FailureCopy(
            title = title,
            description = reason + retention(result.stage, result.cause) + next,
            primaryLabel = when (result.action) {
                RetryAction.CHECK -> RECHECK
                RetryAction.DOWNLOAD -> REDOWNLOAD
                RetryAction.INSTALL -> CONTINUE_INSTALL
            },
            showCheck = result.stage == UpdateStage.DOWNLOAD || result.stage == UpdateStage.VERIFY,
        )
    }

    private fun knownCopy(result: UpdateFailure): CauseCopy? = when (result.stage) {
        UpdateStage.CHECK -> when (result.cause) {
            FailureCause.NETWORK -> CauseCopy("无法连接更新服务或连接超时。", "请检查网络后重新检查。")
            FailureCause.ADDRESS_UNSAFE -> CauseCopy("更新地址未通过安全校验，已停止更新。", "请稍后重新检查。")
            FailureCause.TLS -> CauseCopy("无法与更新服务建立安全连接。", "请稍后重新检查。")
            FailureCause.HTTP -> CauseCopy("更新服务暂时不可用。", "请稍后重新检查。")
            FailureCause.NOT_FOUND -> CauseCopy("暂未找到已发布的更新文件。", "请稍后重新检查。")
            FailureCause.INVALID_INFO -> CauseCopy("更新信息无效，未开始下载。", "请稍后重新检查。")
            else -> null
        }
        UpdateStage.DOWNLOAD -> when (result.cause) {
            FailureCause.NETWORK -> CauseCopy("无法连接下载地址或连接超时。", "请检查网络后重新下载。")
            FailureCause.DOWNLOAD_INTERRUPTED -> CauseCopy("连接中断或超时。", "请检查网络后重新下载。")
            FailureCause.STORAGE_INSUFFICIENT -> result.packageSize?.let {
                CauseCopy(
                    "设备存储空间不足，无法写入安装包。",
                    "请清理设备存储空间，至少腾出约 ${formatBytes(it)} 后重新下载。",
                )
            }
            FailureCause.STORAGE_WRITE -> CauseCopy("无法写入安装包。", "请稍后重新下载。")
            FailureCause.ADDRESS_UNSAFE -> CauseCopy("更新地址未通过安全校验，已停止更新。", "请稍后重新下载。")
            FailureCause.TLS -> CauseCopy("无法与更新服务建立安全连接。", "请稍后重新下载。")
            FailureCause.HTTP -> CauseCopy("更新服务暂时不可用。", "请稍后重新下载。")
            FailureCause.NOT_FOUND -> CauseCopy("暂未找到已发布的更新文件。", "请稍后重新下载。")
            else -> null
        }
        UpdateStage.VERIFY -> when (result.cause) {
            FailureCause.VERIFY -> CauseCopy(
                "安装包未通过大小、完整性、版本或签名校验。",
                "请重新下载。",
            )
            else -> null
        }
        UpdateStage.INSTALL -> when (result.cause) {
            FailureCause.PERMISSION_NOT_GRANTED -> CauseCopy(
                "安装权限尚未授予。",
                "点「继续安装」后按提示前往系统设置授权。",
            )
            FailureCause.INSTALLER_NOT_COMPLETED -> CauseCopy(
                "系统安装器已返回，安装尚未完成。",
                "点「继续安装」重新确认安装。",
            )
            FailureCause.SETTINGS_OPEN_FAILED -> CauseCopy(
                "无法打开系统设置。",
                "请手动允许 mina 安装应用后点「继续安装」。",
            )
            FailureCause.INSTALLER_OPEN_FAILED -> CauseCopy(
                "无法打开系统安装器。",
                "请稍后点「继续安装」重试。",
            )
            FailureCause.PACKAGE_UNAVAILABLE -> when (result.action) {
                RetryAction.DOWNLOAD -> CauseCopy("已验证的安装包已不可用。", "请重新下载。")
                RetryAction.CHECK -> CauseCopy("已验证的安装包已不可用。", "请重新检查。")
                RetryAction.INSTALL -> null
            }
            else -> null
        }
    }

    private fun stageTitle(stage: UpdateStage): String = when (stage) {
        UpdateStage.CHECK -> CHECK_FAILED_TITLE
        UpdateStage.DOWNLOAD -> DOWNLOAD_FAILED_TITLE
        UpdateStage.VERIFY -> VERIFY_FAILED_TITLE
        UpdateStage.INSTALL -> INSTALL_FAILED_TITLE
    }

    private fun retention(stage: UpdateStage, cause: FailureCause): String = when (stage) {
        UpdateStage.CHECK -> CHECK_RETENTION
        UpdateStage.DOWNLOAD -> DOWNLOAD_RETENTION
        UpdateStage.VERIFY -> VERIFY_RETENTION
        UpdateStage.INSTALL -> if (cause == FailureCause.PACKAGE_UNAVAILABLE) {
            INSTALL_UNAVAILABLE_RETENTION
        } else {
            INSTALL_RETENTION
        }
    }

    private fun unknownStage(stage: UpdateStage): Pair<String, String> = when (stage) {
        UpdateStage.CHECK -> "检查更新" to "可稍后重新检查。"
        UpdateStage.DOWNLOAD -> "下载安装包" to "可稍后重新下载。"
        UpdateStage.VERIFY -> "校验安装包" to "可稍后重新下载。"
        UpdateStage.INSTALL -> "安装准备" to "可稍后继续安装。"
    }

    fun formatBytes(bytes: Long): String {
        require(bytes >= 0) { "bytes must not be negative" }
        return when {
            bytes >= 1024L * 1024L -> String.format(Locale.ROOT, "%.1f MB", bytes / (1024.0 * 1024.0))
            bytes >= 1024L -> String.format(Locale.ROOT, "%.1f KB", bytes / 1024.0)
            else -> "$bytes B"
        }
    }
}

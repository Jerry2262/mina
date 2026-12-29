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
    data class Failed(val message: String, val retry: RetryAction) : UpdateStatus
}

internal val UpdateStatus.canCheck: Boolean
    get() = when (this) {
        UpdateStatus.Idle, UpdateStatus.UpToDate, is UpdateStatus.Available,
        is UpdateStatus.Failed, is UpdateStatus.Installing -> true
        else -> false
    }

internal val UpdateStatus.canDownload: Boolean get() = this is UpdateStatus.Available

internal val UpdateStatus.canRetry: Boolean get() = this is UpdateStatus.Failed

internal val UpdateStatus.retryAction: RetryAction? get() = (this as? UpdateStatus.Failed)?.retry

internal val UpdateStatus.isWorking: Boolean
    get() = this is UpdateStatus.Checking || this is UpdateStatus.Downloading || this is UpdateStatus.Verifying

internal val UpdateStatus.indeterminate: Boolean
    get() = this is UpdateStatus.Checking || this is UpdateStatus.Verifying ||
        (this is UpdateStatus.Downloading && progress == null)

internal object UpdateText {
    const val CHECK = "检查更新"
    const val DOWNLOAD = "下载"
    const val RETRY = "重试"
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
    const val PERMISSION_DENIED = "未授权安装，可重新授权后继续"
    const val INSTALL_NOT_COMPLETED = "安装尚未完成，可重新确认安装"
    const val SETTINGS_OPEN_FAILED = "无法打开系统设置，请手动允许 mina 安装应用后重试"
    const val INSTALLER_OPEN_FAILED = "无法打开系统安装器，请检查安装权限后重试"
    const val READY_DIALOG_TITLE = "安装包验证通过"
    const val READY_DIALOG_MESSAGE_INSTALL = "即将打开系统安装器。"
    const val READY_DIALOG_MESSAGE_PERMISSION = "请先在系统设置中允许 mina 安装应用，返回后继续。"
    const val BUTTON_INSTALL = "安装"
    const val BUTTON_SETTINGS = "去设置"
    const val BUTTON_CANCEL = "取消"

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
        is UpdateStatus.Failed -> status.message
    }

    fun downloading(progress: DownloadProgress): String =
        "正在下载 ${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}（${progress.percent}%）"

    fun formatBytes(bytes: Long): String {
        require(bytes >= 0) { "bytes must not be negative" }
        return when {
            bytes >= 1024L * 1024L -> String.format(Locale.ROOT, "%.1f MB", bytes / (1024.0 * 1024.0))
            bytes >= 1024L -> String.format(Locale.ROOT, "%.1f KB", bytes / 1024.0)
            else -> "$bytes B"
        }
    }
}

package com.jerry.mina.update

import org.json.JSONException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException

class UpdateStatusTest {
    private val update = Update("0.1.3", 103, 2L * 1024 * 1024, "a".repeat(64))

    @Test fun statusTextCoversEveryStageAndControls() {
        assertEquals("尚未检查更新", UpdateText.status(UpdateStatus.Idle))
        assertEquals(
            "正在检查更新…",
            UpdateText.status(UpdateStatus.Checking(CheckStep.CHECKING)),
        )
        assertEquals(
            "正在连接更新源…",
            UpdateText.status(UpdateStatus.Checking(CheckStep.CONNECTING)),
        )
        assertEquals(
            "正在读取更新信息…",
            UpdateText.status(UpdateStatus.Checking(CheckStep.READING)),
        )
        assertEquals("当前已是最新版本", UpdateText.status(UpdateStatus.UpToDate))
        assertEquals("发现新版本 0.1.3（约 2.0 MB）", UpdateText.status(UpdateStatus.Available(update)))
        assertEquals(
            "正在连接下载地址…",
            UpdateText.status(UpdateStatus.Downloading(update, progress = null)),
        )
        assertEquals(
            "正在下载 1.0 MB / 2.0 MB（50%）",
            UpdateText.status(
                UpdateStatus.Downloading(update, DownloadProgress(1024L * 1024, 2L * 1024 * 1024)),
            ),
        )
        assertEquals("正在校验安装包…", UpdateText.status(UpdateStatus.Verifying(update)))
        assertEquals("安装包验证通过，等待确认安装", UpdateText.status(UpdateStatus.Ready(update)))
        assertEquals(
            "请在系统设置中允许 mina 安装应用，返回后继续",
            UpdateText.status(UpdateStatus.AwaitingPermission(update)),
        )
        assertEquals(
            "已打开系统安装器，请按系统提示确认安装",
            UpdateText.status(UpdateStatus.Installing(update)),
        )
        assertEquals(
            "固定失败原因",
            UpdateText.status(UpdateStatus.Failed("固定失败原因", RetryAction.DOWNLOAD)),
        )
    }

    @Test fun dialogAndButtonTextsStayStable() {
        assertEquals("检查更新", UpdateText.CHECK)
        assertEquals("下载", UpdateText.DOWNLOAD)
        assertEquals("重试", UpdateText.RETRY)
        assertEquals("安装包验证通过", UpdateText.READY_DIALOG_TITLE)
        assertEquals("即将打开系统安装器。", UpdateText.READY_DIALOG_MESSAGE_INSTALL)
        assertEquals(
            "请先在系统设置中允许 mina 安装应用，返回后继续。",
            UpdateText.READY_DIALOG_MESSAGE_PERMISSION,
        )
        assertEquals("安装", UpdateText.BUTTON_INSTALL)
        assertEquals("去设置", UpdateText.BUTTON_SETTINGS)
        assertEquals("取消", UpdateText.BUTTON_CANCEL)
        assertEquals("未授权安装，可重新授权后继续", UpdateText.PERMISSION_DENIED)
        assertEquals("安装尚未完成，可重新确认安装", UpdateText.INSTALL_NOT_COMPLETED)
        assertEquals(
            "无法打开系统设置，请手动允许 mina 安装应用后重试",
            UpdateText.SETTINGS_OPEN_FAILED,
        )
        assertEquals(
            "无法打开系统安装器，请检查安装权限后重试",
            UpdateText.INSTALLER_OPEN_FAILED,
        )
    }

    @Test fun formatBytesUsesReadableUnits() {
        assertEquals("0 B", UpdateText.formatBytes(0))
        assertEquals("512 B", UpdateText.formatBytes(512))
        assertEquals("1.0 KB", UpdateText.formatBytes(1024))
        assertEquals("1.5 KB", UpdateText.formatBytes(1536))
        assertEquals("1.0 MB", UpdateText.formatBytes(1024L * 1024))
        assertEquals("2.5 MB", UpdateText.formatBytes(2_621_440))
    }

    @Test fun controlsFollowStateAndSingleTaskRules() {
        val idle = UpdateStatus.Idle
        assertTrue(idle.canCheck)
        assertFalse(idle.canDownload)
        assertFalse(idle.canRetry)
        assertFalse(idle.isWorking)
        assertFalse(idle.indeterminate)
        assertNull(idle.retryAction)

        val checking = UpdateStatus.Checking(CheckStep.CONNECTING)
        assertFalse(checking.canCheck)
        assertFalse(checking.canDownload)
        assertFalse(checking.canRetry)
        assertTrue(checking.isWorking)
        assertTrue(checking.indeterminate)

        val available = UpdateStatus.Available(update)
        assertTrue(available.canCheck)
        assertTrue(available.canDownload)
        assertFalse(available.canRetry)
        assertFalse(available.isWorking)

        val connecting = UpdateStatus.Downloading(update, progress = null)
        assertFalse(connecting.canCheck)
        assertFalse(connecting.canDownload)
        assertTrue(connecting.isWorking)
        assertTrue(connecting.indeterminate)

        val downloading = UpdateStatus.Downloading(update, DownloadProgress(1, 2))
        assertFalse(downloading.canCheck)
        assertTrue(downloading.isWorking)
        assertFalse(downloading.indeterminate)

        val verifying = UpdateStatus.Verifying(update)
        assertFalse(verifying.canCheck)
        assertTrue(verifying.isWorking)
        assertTrue(verifying.indeterminate)

        val ready = UpdateStatus.Ready(update)
        assertFalse(ready.canCheck)
        assertFalse(ready.isWorking)
        assertFalse(ready.indeterminate)

        val awaiting = UpdateStatus.AwaitingPermission(update)
        assertFalse(awaiting.canCheck)
        assertFalse(awaiting.isWorking)

        val installing = UpdateStatus.Installing(update)
        assertTrue(installing.canCheck)
        assertFalse(installing.isWorking)

        val failed = UpdateStatus.Failed("固定失败原因", RetryAction.DOWNLOAD)
        assertTrue(failed.canCheck)
        assertTrue(failed.canRetry)
        assertFalse(failed.canDownload)
        assertEquals(RetryAction.DOWNLOAD, failed.retryAction)
    }

    @Test fun failureMessagesUseFixedCategories() {
        assertEquals("暂未找到已发布的更新文件", UpdateFailure.message(NoRelease()))
        assertEquals(
            "更新信息或安装包校验失败，已停止更新",
            UpdateFailure.message(IllegalArgumentException()),
        )
        assertEquals(
            "更新信息或安装包校验失败，已停止更新",
            UpdateFailure.message(JSONException("bad json")),
        )
        assertEquals(
            "更新失败，请检查网络和剩余存储空间后重试",
            UpdateFailure.message(IOException("network")),
        )
        assertEquals(
            "更新失败，请检查网络和剩余存储空间后重试",
            UpdateFailure.message(RuntimeException("unexpected")),
        )
    }

    @Test fun returnedInstallStatesStayActionableWithoutRedownload() {
        val permissionDenied = UpdateStatus.Failed(UpdateText.PERMISSION_DENIED, RetryAction.INSTALL)
        assertTrue(permissionDenied.canCheck)
        assertTrue(permissionDenied.canRetry)
        assertEquals(RetryAction.INSTALL, permissionDenied.retryAction)
        assertEquals("未授权安装，可重新授权后继续", UpdateText.status(permissionDenied))

        val installNotCompleted = UpdateStatus.Failed(UpdateText.INSTALL_NOT_COMPLETED, RetryAction.INSTALL)
        assertTrue(installNotCompleted.canCheck)
        assertTrue(installNotCompleted.canRetry)
        assertEquals(RetryAction.INSTALL, installNotCompleted.retryAction)
        assertEquals("安装尚未完成，可重新确认安装", UpdateText.status(installNotCompleted))
    }
}

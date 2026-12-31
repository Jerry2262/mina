package com.jerry.mina.update

import org.json.JSONException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.IOException
import java.net.SocketTimeoutException
import javax.net.ssl.SSLException
import javax.net.ssl.SSLHandshakeException

class UpdateFailureTest {
    private val size = 2L * 1024 * 1024

    private val checkRetention = "未安装新版本，当前版本仍可使用；没有已验证的安装包。"
    private val downloadRetention = "未安装新版本，当前版本仍可使用；没有保留下载进度或已验证的安装包。"
    private val verifyRetention = "已拒绝安装，未安装任何内容，当前版本仍可使用；没有已验证的安装包。"
    private val installRetention = "未安装新版本，当前版本仍可使用；已验证的安装包仍保留，无需重新下载。"
    private val unavailableRetention = "未安装新版本，当前版本仍可使用；没有可用于继续安装的已验证安装包。"

    private data class CheckRow(
        val name: String,
        val error: Throwable,
        val cause: FailureCause,
        val title: String,
        val reason: String,
        val next: String,
    )

    private data class DownloadRow(
        val name: String,
        val error: Throwable,
        val receiving: Boolean,
        val expected: UpdateFailure,
        val title: String,
        val reason: String,
        val next: String,
    )

    private fun assertCopy(
        failure: UpdateFailure,
        title: String,
        reason: String,
        retention: String,
        next: String,
        primary: String,
        showCheck: Boolean,
    ) {
        val copy = UpdateText.failure(failure)
        assertEquals(title, copy.title)
        assertEquals(reason + retention + next, copy.description)
        assertEquals(primary, copy.primaryLabel)
        assertEquals(showCheck, copy.showCheck)
    }

    @Test fun checkFailuresMapByActualCause() {
        val rows = listOf(
            CheckRow(
                "地址未通过安全校验", UnsafeAddress(), FailureCause.ADDRESS_UNSAFE,
                "检查更新未完成", "更新地址未通过安全校验，已停止更新。", "请稍后重新检查。",
            ),
            CheckRow(
                "TLS 证书失败", SSLHandshakeException("bad cert"), FailureCause.TLS,
                "检查更新未完成", "无法与更新服务建立安全连接。", "请稍后重新检查。",
            ),
            CheckRow(
                "服务端 HTTP 错误", HttpFailure(), FailureCause.HTTP,
                "检查更新未完成", "更新服务暂时不可用。", "请稍后重新检查。",
            ),
            CheckRow(
                "404", ReleaseNotFound(), FailureCause.NOT_FOUND,
                "检查更新未完成", "暂未找到已发布的更新文件。", "请稍后重新检查。",
            ),
            CheckRow(
                "更新信息无效", InvalidUpdateInfo(), FailureCause.INVALID_INFO,
                "检查更新未完成", "更新信息无效，未开始下载。", "请稍后重新检查。",
            ),
            CheckRow(
                "非法 JSON", JSONException("bad json"), FailureCause.INVALID_INFO,
                "检查更新未完成", "更新信息无效，未开始下载。", "请稍后重新检查。",
            ),
            CheckRow(
                "版本、大小或摘要非法", IllegalArgumentException("bad field"), FailureCause.INVALID_INFO,
                "检查更新未完成", "更新信息无效，未开始下载。", "请稍后重新检查。",
            ),
            CheckRow(
                "更新信息超长", PayloadTooLarge(), FailureCause.INVALID_INFO,
                "检查更新未完成", "更新信息无效，未开始下载。", "请稍后重新检查。",
            ),
            CheckRow(
                "连接或读取超时", SocketTimeoutException("timeout"), FailureCause.NETWORK,
                "检查更新未完成", "无法连接更新服务或连接超时。", "请检查网络后重新检查。",
            ),
            CheckRow(
                "网络不可达", IOException("connect refused"), FailureCause.NETWORK,
                "检查更新未完成", "无法连接更新服务或连接超时。", "请检查网络后重新检查。",
            ),
            CheckRow(
                "未知协议问题", UnknownUpdateFailure(), FailureCause.UNKNOWN,
                "更新未完成", "在检查更新时遇到未知问题。", "可稍后重新检查。",
            ),
            CheckRow(
                "未知运行时错误", RuntimeException("boom"), FailureCause.UNKNOWN,
                "更新未完成", "在检查更新时遇到未知问题。", "可稍后重新检查。",
            ),
        )
        for (row in rows) {
            val failure = UpdateFailures.check(row.error)
            assertEquals(row.name, UpdateFailure(UpdateStage.CHECK, row.cause, RetryAction.CHECK), failure)
            assertCopy(failure, row.title, row.reason, checkRetention, row.next, "重新检查", false)
        }
    }

    @Test fun downloadFailuresMapByActualCauseAndReceivingPhase() {
        val rows = listOf(
            DownloadRow(
                "地址未通过安全校验", UnsafeAddress(), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.ADDRESS_UNSAFE, RetryAction.DOWNLOAD),
                "下载未完成", "更新地址未通过安全校验，已停止更新。", "请稍后重新下载。",
            ),
            DownloadRow(
                "TLS 证书失败", SSLHandshakeException("bad cert"), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.TLS, RetryAction.DOWNLOAD),
                "下载未完成", "无法与更新服务建立安全连接。", "请稍后重新下载。",
            ),
            DownloadRow(
                "服务端 HTTP 错误", HttpFailure(), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.HTTP, RetryAction.DOWNLOAD),
                "下载未完成", "更新服务暂时不可用。", "请稍后重新下载。",
            ),
            DownloadRow(
                "404", ReleaseNotFound(), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.NOT_FOUND, RetryAction.DOWNLOAD),
                "下载未完成", "暂未找到已发布的更新文件。", "请稍后重新下载。",
            ),
            DownloadRow(
                "尚未收到数据时网络不可达", IOException("refused"), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.NETWORK, RetryAction.DOWNLOAD),
                "下载未完成", "无法连接下载地址或连接超时。", "请检查网络后重新下载。",
            ),
            DownloadRow(
                "开始接收后连接中断", IOException("reset"), true,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.DOWNLOAD_INTERRUPTED, RetryAction.DOWNLOAD),
                "下载未完成", "连接中断或超时。", "请检查网络后重新下载。",
            ),
            DownloadRow(
                "提前结束", DownloadInterrupted(), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.DOWNLOAD_INTERRUPTED, RetryAction.DOWNLOAD),
                "下载未完成", "连接中断或超时。", "请检查网络后重新下载。",
            ),
            DownloadRow(
                "写入因空间耗尽失败",
                StorageWriteFailed(IOException("write failed: ENOSPC (No space left on device)")), true,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.STORAGE_INSUFFICIENT, RetryAction.DOWNLOAD, size),
                "下载未完成", "设备存储空间不足，无法写入安装包。",
                "请清理设备存储空间，至少腾出约 2.0 MB 后重新下载。",
            ),
            DownloadRow(
                "存储写入失败但不是空间不足",
                StorageWriteFailed(IOException("write failed: EACCES (Permission denied)")), true,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.STORAGE_WRITE, RetryAction.DOWNLOAD),
                "下载未完成", "无法写入安装包。", "请稍后重新下载。",
            ),
            DownloadRow(
                "响应声明长度超过清单大小", PayloadTooLarge(), false,
                UpdateFailure(UpdateStage.VERIFY, FailureCause.VERIFY, RetryAction.DOWNLOAD),
                "安装包校验未通过", "安装包未通过大小、完整性、版本或签名校验。", "请重新下载。",
            ),
            DownloadRow(
                "收到的字节超过清单大小", PayloadTooLarge(), true,
                UpdateFailure(UpdateStage.VERIFY, FailureCause.VERIFY, RetryAction.DOWNLOAD),
                "安装包校验未通过", "安装包未通过大小、完整性、版本或签名校验。", "请重新下载。",
            ),
            DownloadRow(
                "摘要、包名、版本或签名不通过", VerificationFailed(), true,
                UpdateFailure(UpdateStage.VERIFY, FailureCause.VERIFY, RetryAction.DOWNLOAD),
                "安装包校验未通过", "安装包未通过大小、完整性、版本或签名校验。", "请重新下载。",
            ),
            DownloadRow(
                "未知协议问题", UnknownUpdateFailure(), true,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.UNKNOWN, RetryAction.DOWNLOAD),
                "更新未完成", "在下载安装包时遇到未知问题。", "可稍后重新下载。",
            ),
            DownloadRow(
                "未知运行时错误", RuntimeException("boom"), false,
                UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.UNKNOWN, RetryAction.DOWNLOAD),
                "更新未完成", "在下载安装包时遇到未知问题。", "可稍后重新下载。",
            ),
        )
        for (row in rows) {
            val failure = UpdateFailures.download(row.error, row.receiving, size)
            assertEquals(row.name, row.expected, failure)
            val retained = if (failure.stage == UpdateStage.VERIFY) verifyRetention else downloadRetention
            assertCopy(failure, row.title, row.reason, retained, row.next, "重新下载", true)
        }
    }

    @Test fun verifyFailuresRejectInstallAndOfferRedownload() {
        val failure = UpdateFailure(UpdateStage.VERIFY, FailureCause.VERIFY, RetryAction.DOWNLOAD)
        assertCopy(
            failure,
            "安装包校验未通过",
            "安装包未通过大小、完整性、版本或签名校验。",
            verifyRetention,
            "请重新下载。",
            "重新下载",
            true,
        )
    }

    @Test fun installFailuresKeepVerifiedPackageAndOfferContinueInstall() {
        val rows = listOf(
            FailureCause.PERMISSION_NOT_GRANTED to (
                "安装权限尚未授予。" to "点「继续安装」后按提示前往系统设置授权。"
            ),
            FailureCause.INSTALLER_NOT_COMPLETED to (
                "系统安装器已返回，安装尚未完成。" to "点「继续安装」重新确认安装。"
            ),
            FailureCause.SETTINGS_OPEN_FAILED to (
                "无法打开系统设置。" to "请手动允许 mina 安装应用后点「继续安装」。"
            ),
            FailureCause.INSTALLER_OPEN_FAILED to (
                "无法打开系统安装器。" to "请稍后点「继续安装」重试。"
            ),
        )
        for ((cause, copy) in rows) {
            val failure = UpdateFailures.install(
                cause,
                packageAvailable = true,
                updateInfoAvailable = true,
            )
            assertEquals(UpdateFailure(UpdateStage.INSTALL, cause, RetryAction.INSTALL), failure)
            assertCopy(failure, "安装未完成", copy.first, installRetention, copy.second, "继续安装", false)
        }
    }

    @Test fun unknownFailuresUseStageReasonAndStageNextStep() {
        assertCopy(
            UpdateFailures.unknown(UpdateStage.CHECK),
            "更新未完成", "在检查更新时遇到未知问题。", checkRetention, "可稍后重新检查。", "重新检查", false,
        )
        assertCopy(
            UpdateFailures.unknown(UpdateStage.DOWNLOAD),
            "更新未完成", "在下载安装包时遇到未知问题。", downloadRetention, "可稍后重新下载。", "重新下载", true,
        )
        assertCopy(
            UpdateFailures.unknown(UpdateStage.VERIFY),
            "更新未完成", "在校验安装包时遇到未知问题。", verifyRetention, "可稍后重新下载。", "重新下载", true,
        )
        assertCopy(
            UpdateFailures.unknown(UpdateStage.INSTALL),
            "更新未完成", "在安装准备时遇到未知问题。", installRetention, "可稍后继续安装。", "继续安装", false,
        )
        // 安装准备阶段未知失败且保留包不可用时，按回退状态显示。
        assertEquals(
            UpdateFailures.packageUnavailable(true),
            UpdateFailures.install(FailureCause.UNKNOWN, packageAvailable = false, updateInfoAvailable = true),
        )
    }

    @Test fun installPreparationFallsBackWhenPackageOrUpdateInfoIsMissing() {
        val noPackage = UpdateFailures.install(
            FailureCause.PERMISSION_NOT_GRANTED,
            packageAvailable = false,
            updateInfoAvailable = true,
        )
        assertEquals(
            UpdateFailure(UpdateStage.INSTALL, FailureCause.PACKAGE_UNAVAILABLE, RetryAction.DOWNLOAD),
            noPackage,
        )
        assertCopy(
            noPackage, "安装未完成", "已验证的安装包已不可用。", unavailableRetention,
            "请重新下载。", "重新下载", false,
        )

        for (packageAvailable in listOf(false, true)) {
            val noInfo = UpdateFailures.install(
                FailureCause.INSTALLER_NOT_COMPLETED,
                packageAvailable = packageAvailable,
                updateInfoAvailable = false,
            )
            assertEquals(
                UpdateFailure(UpdateStage.INSTALL, FailureCause.PACKAGE_UNAVAILABLE, RetryAction.CHECK),
                noInfo,
            )
            assertCopy(
                noInfo, "安装未完成", "已验证的安装包已不可用。", unavailableRetention,
                "请重新检查。", "重新检查", false,
            )
        }
    }

    @Test fun retryNeverFallsBackToAutomaticCheckOrDownload() {
        val check = UpdateFailure(UpdateStage.CHECK, FailureCause.NETWORK, RetryAction.CHECK)
        assertEquals(
            RetryOutcome.Check,
            RetryPolicy.resolve(check, hasUpdateInfo = false, hasVerifiedPackage = false),
        )

        val download = UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.NETWORK, RetryAction.DOWNLOAD)
        assertEquals(
            RetryOutcome.Download,
            RetryPolicy.resolve(download, hasUpdateInfo = true, hasVerifiedPackage = false),
        )
        val downloadMissing = RetryPolicy.resolve(download, hasUpdateInfo = false, hasVerifiedPackage = false)
        assertEquals(RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(false)), downloadMissing)

        val install = UpdateFailure(UpdateStage.INSTALL, FailureCause.PERMISSION_NOT_GRANTED, RetryAction.INSTALL)
        assertEquals(
            RetryOutcome.Install,
            RetryPolicy.resolve(install, hasUpdateInfo = true, hasVerifiedPackage = true),
        )
        val packageMissing = RetryPolicy.resolve(install, hasUpdateInfo = true, hasVerifiedPackage = false)
        assertEquals(RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(true)), packageMissing)
        assertEquals(RetryAction.DOWNLOAD, (packageMissing as RetryOutcome.Unavailable).failure.action)
        val infoMissing = RetryPolicy.resolve(install, hasUpdateInfo = false, hasVerifiedPackage = true)
        assertEquals(RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(false)), infoMissing)
        val bothMissing = RetryPolicy.resolve(install, hasUpdateInfo = false, hasVerifiedPackage = false)
        assertEquals(RetryOutcome.Unavailable(UpdateFailures.packageUnavailable(false)), bothMissing)
        assertEquals(RetryAction.CHECK, (bothMissing as RetryOutcome.Unavailable).failure.action)

        for (outcome in listOf(downloadMissing, packageMissing, infoMissing, bothMissing)) {
            val unavailable = outcome as RetryOutcome.Unavailable
            assertEquals(FailureCause.PACKAGE_UNAVAILABLE, unavailable.failure.cause)
            assertEquals(UpdateStage.INSTALL, unavailable.failure.stage)
            assertFalse(unavailable.failure.action == RetryAction.INSTALL)
        }
    }

    @Test fun repeatedTapsCannotStartASecondUpdateTask() {
        val gate = UpdateGate()
        assertFalse(gate.busy)
        assertTrue(gate.begin())
        assertTrue(gate.busy)
        repeat(5) { assertFalse(gate.begin()) }
        gate.end()
        assertFalse(gate.busy)
        assertTrue(gate.begin())
        gate.end()
    }

    @Test fun storageFullRecognizesActualNoSpaceErrors() {
        assertTrue(storageIsFull(IOException("write failed: ENOSPC (No space left on device)")))
        assertTrue(storageIsFull(IOException("blocked", IllegalArgumentException("No space left on device"))))
        assertTrue(storageIsFull(StorageWriteFailed(IOException("write failed: ENOSPC"))))
        assertFalse(storageIsFull(IOException("Permission denied")))
        assertFalse(storageIsFull(IOException("network timeout")))
    }

    @Test fun failureCopyNeverLeaksErrorTextOrSensitiveFacts() {
        val secret = "password=hunter2 https://evil.example/a?token=abc sha256=${"f".repeat(64)} HTTP 503 body=secret"
        val errors: List<Throwable> = listOf(
            IOException(secret),
            SSLException(secret),
            IllegalArgumentException(secret),
            RuntimeException(secret),
            StorageWriteFailed(IOException(secret)),
            UnknownUpdateFailure(),
        )
        val failures = errors.map { UpdateFailures.check(it) } +
            errors.map { UpdateFailures.download(it, receiving = true, packageSize = size) }
        val hidden = listOf(
            "password", "hunter2", "evil.example", "token", "sha256", "503", "body", "secret",
            "IOException", "Exception", "http",
        )
        for (failure in failures) {
            val copy = UpdateText.failure(failure)
            for (part in listOf(copy.title, copy.description, copy.primaryLabel)) {
                for (token in hidden) {
                    assertFalse("失败文案不应包含 $token：$part", part.contains(token, ignoreCase = true))
                }
            }
        }
    }

    @Test fun everyFailureStatesTheOldVersionStillWorks() {
        val failures = listOf(
            UpdateFailure(UpdateStage.CHECK, FailureCause.NETWORK, RetryAction.CHECK),
            UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.NETWORK, RetryAction.DOWNLOAD),
            UpdateFailure(UpdateStage.DOWNLOAD, FailureCause.STORAGE_INSUFFICIENT, RetryAction.DOWNLOAD, size),
            UpdateFailure(UpdateStage.VERIFY, FailureCause.VERIFY, RetryAction.DOWNLOAD),
            UpdateFailures.install(FailureCause.PERMISSION_NOT_GRANTED, true, true),
            UpdateFailures.packageUnavailable(true),
            UpdateFailures.packageUnavailable(false),
            UpdateFailures.unknown(UpdateStage.CHECK),
            UpdateFailures.unknown(UpdateStage.DOWNLOAD),
            UpdateFailures.unknown(UpdateStage.VERIFY),
            UpdateFailures.unknown(UpdateStage.INSTALL),
        )
        for (failure in failures) {
            val text = UpdateText.failure(failure).description
            assertTrue(text, text.contains("当前版本仍可使用"))
            assertTrue(text, text.contains("未安装新版本") || text.contains("未安装任何内容"))
        }
    }
}

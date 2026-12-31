package com.jerry.mina.update

import org.junit.Assert.assertEquals
import org.junit.Test

class UpdateResumeTest {
    private val update = Update("0.1.3", 103, 2L * 1024 * 1024, "a".repeat(64))
    private val permissionFailure = UpdateFailure(
        UpdateStage.INSTALL,
        FailureCause.PERMISSION_NOT_GRANTED,
        RetryAction.INSTALL,
    )
    private val installNotCompleted = UpdateFailure(
        UpdateStage.INSTALL,
        FailureCause.INSTALLER_NOT_COMPLETED,
        RetryAction.INSTALL,
    )

    @Test
    fun grantedPermissionLaunchesInstallerOnceThenReturnIsNotCompleted() {
        val launching = InstallResumePolicy.action(
            awaitingPermission = true,
            permissionGranted = true,
            status = UpdateStatus.AwaitingPermission(update),
        )
        assertEquals(InstallResumeAction.LAUNCH_INSTALLER, launching)

        // 授权后的同一次 onResume 只启动安装器；下一次 onResume 来自系统安装器返回。
        val returned = InstallResumePolicy.action(
            awaitingPermission = false,
            permissionGranted = true,
            status = UpdateStatus.Installing(update),
        )
        assertEquals(InstallResumeAction.INSTALL_NOT_COMPLETED, returned)

        // 转为“安装尚未完成”后再次 onResume 不再自动循环。
        val settled = InstallResumePolicy.action(
            awaitingPermission = false,
            permissionGranted = true,
            status = UpdateStatus.Failed(installNotCompleted),
        )
        assertEquals(InstallResumeAction.NONE, settled)
    }

    @Test
    fun deniedPermissionReturnsToRetryableInstallWithoutRedownload() {
        val denied = InstallResumePolicy.action(
            awaitingPermission = true,
            permissionGranted = false,
            status = UpdateStatus.AwaitingPermission(update),
        )
        assertEquals(InstallResumeAction.PERMISSION_DENIED, denied)

        val settled = InstallResumePolicy.action(
            awaitingPermission = false,
            permissionGranted = false,
            status = UpdateStatus.Failed(permissionFailure),
        )
        assertEquals(InstallResumeAction.NONE, settled)
    }

    @Test
    fun installerReturnIsActionableAndOtherResumesDoNothing() {
        val returned = InstallResumePolicy.action(
            awaitingPermission = false,
            permissionGranted = true,
            status = UpdateStatus.Installing(update),
        )
        assertEquals(InstallResumeAction.INSTALL_NOT_COMPLETED, returned)

        assertEquals(InstallResumeAction.NONE, InstallResumePolicy.action(false, true, UpdateStatus.Idle))
        assertEquals(InstallResumeAction.NONE, InstallResumePolicy.action(false, true, UpdateStatus.UpToDate))
        assertEquals(
            InstallResumeAction.NONE,
            InstallResumePolicy.action(false, true, UpdateStatus.Available(update)),
        )
        assertEquals(
            InstallResumeAction.NONE,
            InstallResumePolicy.action(false, true, UpdateStatus.Ready(update)),
        )
        assertEquals(
            InstallResumeAction.NONE,
            InstallResumePolicy.action(false, true, UpdateStatus.Failed(installNotCompleted)),
        )
    }

    @Test
    fun awaitingPermissionTakesPrecedenceInSameResume() {
        assertEquals(
            InstallResumeAction.LAUNCH_INSTALLER,
            InstallResumePolicy.action(true, true, UpdateStatus.Installing(update)),
        )
        assertEquals(
            InstallResumeAction.PERMISSION_DENIED,
            InstallResumePolicy.action(true, false, UpdateStatus.Installing(update)),
        )
    }
}

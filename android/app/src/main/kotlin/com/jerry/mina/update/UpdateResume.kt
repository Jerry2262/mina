package com.jerry.mina.update

internal enum class InstallResumeAction {
    NONE,
    LAUNCH_INSTALLER,
    PERMISSION_DENIED,
    INSTALL_NOT_COMPLETED,
}

internal object InstallResumePolicy {
    /**
     * 授权设置或系统安装器返回时的动作。授权通过时只启动一次系统安装器，
     * 不在同一次 onResume 继续处理 Installing；下一次 onResume 才按安装器返回处理。
     */
    fun action(
        awaitingPermission: Boolean,
        permissionGranted: Boolean,
        status: UpdateStatus,
    ): InstallResumeAction = when {
        awaitingPermission && permissionGranted -> InstallResumeAction.LAUNCH_INSTALLER
        awaitingPermission -> InstallResumeAction.PERMISSION_DENIED
        status is UpdateStatus.Installing -> InstallResumeAction.INSTALL_NOT_COMPLETED
        else -> InstallResumeAction.NONE
    }

    /** 返回状态的重试都复用已验证 APK 重新确认安装，不重新下载。 */
    fun retryAction(action: InstallResumeAction): RetryAction? = when (action) {
        InstallResumeAction.PERMISSION_DENIED,
        InstallResumeAction.INSTALL_NOT_COMPLETED,
        -> RetryAction.INSTALL
        else -> null
    }
}

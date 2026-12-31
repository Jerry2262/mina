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
}

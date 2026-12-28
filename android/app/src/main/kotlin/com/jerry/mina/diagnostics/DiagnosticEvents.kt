package com.jerry.mina.diagnostics

/**
 * 诊断事件白名单。事件名是 Rust 平台层与 Android 宿主的契约，
 * 只记录操作与故障类别，不记录异常文本、路径、logcat 或用户内容。
 */
internal object DiagnosticEvents {
    const val START = "start"
    const val DEMO_OPEN = "demo_open"
    const val DEMO_SAVE_FAILED = "demo_save_failed"
    const val MAINTENANCE_OPEN = "maintenance_open"
    const val UPDATE_CHECK = "update_check"
    const val UPDATE_READY = "update_ready"
    const val UPDATE_FAILED = "update_failed"
    const val RUST_PANIC = "rust_panic"
    const val JVM_CRASH = "jvm_crash"
    const val NATIVE_CRASH = "native_crash"
    const val ANR = "anr"

    val allowed: Set<String> = setOf(
        START, DEMO_OPEN, DEMO_SAVE_FAILED, MAINTENANCE_OPEN,
        UPDATE_CHECK, UPDATE_READY, UPDATE_FAILED,
        RUST_PANIC, JVM_CRASH, NATIVE_CRASH, ANR,
    )
}

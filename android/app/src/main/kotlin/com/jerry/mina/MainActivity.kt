package com.jerry.mina

import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import androidx.activity.OnBackPressedCallback
import com.jerry.mina.chat.ChatBridge
import com.jerry.mina.diagnostics.DiagnosticEvents
import com.jerry.mina.diagnostics.Diagnostics
import dev.dioxus.main.WryActivity

class MainActivity : WryActivity() {
    private var chatBridge: ChatBridge? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        // WryActivity.onCreate 会启动 Rust 线程，先初始化私有目录和崩溃记录。
        Diagnostics.install(this)
        nativeInit(filesDir.absolutePath, noBackupFilesDir.absolutePath)
        val bridge = ChatBridge(applicationContext)
        chatBridge = bridge
        nativeRegisterChatBridge(bridge)
        super.onCreate(savedInstanceState)
        if (!isFinishing && !isDestroyed && Diagnostics.takePendingReminder()) showCrashReminder()

        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    if (!nativeOnBack()) {
                        // 根页面返回桌面，保留 Wry 的事件循环。主动 finish 会触发 native
                        // exit，在 API 34 模拟器的 EGL 析构阶段会导致 SIGABRT。
                        moveTaskToBack(true)
                    }
                }
            }
        )
    }

    private fun showCrashReminder() {
        if (isFinishing || isDestroyed) return
        AlertDialog.Builder(this)
            .setTitle("上次运行异常退出")
            .setMessage("诊断记录只保存在本机。打开「更新与诊断」可以手动导出。")
            .setPositiveButton("打开诊断页") { _, _ ->
                startActivity(Intent(this, MaintenanceActivity::class.java))
            }
            .setNegativeButton("暂不处理", null)
            .show()
    }

    // 由 Rust UI 线程通过 JNI 调用，不让 Android Activity 的生命周期依赖 WebView。
    private fun onMinaEvent(event: String) {
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            Diagnostics.record(this, event)
            if (event == DiagnosticEvents.MAINTENANCE_OPEN) {
                startActivity(Intent(this, MaintenanceActivity::class.java))
            }
        }
    }

    override fun onDestroy() {
        val configRecreate = isChangingConfigurations
        super.onDestroy()
        if (configRecreate) {
            // tao/wry 的 EventLoop 在同一进程内只能创建一次。若遇到 configChanges 无法拦截的系统强制重建
            // （例如开机初期的资源覆盖层 assetsPaths 更新），不能在同进程再调 create()，
            // 这里显式请求启动一个新任务并在其后结束旧进程，由新进程干净地拉起界面。
            val restartIntent = Intent(applicationContext, MainActivity::class.java).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
            }
            applicationContext.startActivity(restartIntent)
            android.os.Process.killProcess(android.os.Process.myPid())
        }
    }

    private external fun nativeInit(dataDir: String, noBackupDir: String)
    private external fun nativeRegisterChatBridge(bridge: ChatBridge)
    private external fun nativeOnBack(): Boolean
}

package com.jerry.mina

import android.app.Activity
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import com.jerry.mina.diagnostics.Diagnostics
import com.jerry.mina.update.Updates

/** 系统安装和诊断记录导出均在原生界面完成。 */
class MaintenanceActivity : Activity() {
    private val updates = Updates(this)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val padding = (20 * resources.displayMetrics.density).toInt()
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(padding, padding, padding, padding)
        }
        fun label(value: String, heading: Boolean = false) {
            column.addView(TextView(this).apply {
                text = value
                textSize = if (heading) 23f else 15f
                if (heading) setTypeface(typeface, Typeface.BOLD)
                setTextColor(Color.rgb(96, 84, 75))
                setPadding(0, if (heading) padding else padding / 2, 0, padding / 2)
            })
        }
        fun button(value: String, action: () -> Unit) {
            column.addView(Button(this).apply {
                text = value
                isAllCaps = false
                setOnClickListener { action() }
            })
        }

        label("更新与诊断", heading = true)
        label("mina ${BuildConfig.VERSION_NAME}  ·  版本号 ${BuildConfig.VERSION_CODE}")
        button("检查更新", updates::check)
        label("运行日志", heading = true)
        label("最近的运行事件只保存在本机。可导出 JSON 文件后手动传递。")
        button("导出诊断记录") { startExport() }
        button("返回首页") { finish() }
        setContentView(ScrollView(this).apply { addView(column) })
    }

    private fun startExport() {
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "application/json"
            putExtra(Intent.EXTRA_TITLE, "mina-diagnostics-${BuildConfig.VERSION_NAME}.json")
        }
        try {
            startActivityForResult(intent, REQUEST_EXPORT)
        } catch (_: RuntimeException) {
            Toast.makeText(this, "无法打开系统文件选择器，请稍后重试", Toast.LENGTH_LONG).show()
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_EXPORT || resultCode != RESULT_OK) return
        val uri = data?.data ?: return
        runCatching { Diagnostics.export(this, uri) }.onSuccess {
            Toast.makeText(this, "诊断记录已导出", Toast.LENGTH_SHORT).show()
        }.onFailure {
            Toast.makeText(this, "导出失败，请重新选择保存位置", Toast.LENGTH_LONG).show()
        }
    }

    override fun onResume() {
        super.onResume()
        updates.onResume()
    }

    override fun onDestroy() {
        updates.close()
        super.onDestroy()
    }

    private companion object {
        const val REQUEST_EXPORT = 1001
    }
}

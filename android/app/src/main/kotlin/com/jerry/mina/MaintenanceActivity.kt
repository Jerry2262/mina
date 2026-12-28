package com.jerry.mina

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/** 仅由首页打开。系统安装和诊断预览均在原生界面完成，凭据不经过 WebView。 */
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
        label("最近的运行事件只保存在本机。你可以先预览，确认后再发送给自己的服务器。")
        button("预览诊断报告") { Reports.preview(this) }
        button("设置接收服务器") { Reports.configure(this) }
        button("返回首页") { finish() }
        setContentView(ScrollView(this).apply { addView(column) })
    }

    override fun onResume() {
        super.onResume()
        updates.onResume()
    }

    override fun onDestroy() {
        updates.close()
        super.onDestroy()
    }
}

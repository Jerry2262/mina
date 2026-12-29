package com.jerry.mina

import android.app.Activity
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import com.jerry.mina.diagnostics.Diagnostics
import com.jerry.mina.update.UpdateStatus
import com.jerry.mina.update.UpdateText
import com.jerry.mina.update.Updates
import com.jerry.mina.update.canCheck
import com.jerry.mina.update.canDownload
import com.jerry.mina.update.canRetry
import com.jerry.mina.update.indeterminate

/** 系统安装和诊断记录导出均在原生界面完成。 */
class MaintenanceActivity : Activity() {
    private lateinit var updates: Updates
    private lateinit var statusView: TextView
    private lateinit var progressBar: ProgressBar
    private lateinit var checkButton: Button
    private lateinit var downloadButton: Button
    private lateinit var retryButton: Button

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        updates = Updates(this, ::render)
        val padding = (20 * resources.displayMetrics.density).toInt()
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(padding, padding, padding, padding)
        }
        fun label(value: String, heading: Boolean = false): TextView {
            val view = TextView(this).apply {
                text = value
                textSize = if (heading) 23f else 15f
                if (heading) setTypeface(typeface, Typeface.BOLD)
                setTextColor(Color.rgb(96, 84, 75))
                setPadding(0, if (heading) padding else padding / 2, 0, padding / 2)
            }
            column.addView(view)
            return view
        }
        fun button(value: String, action: () -> Unit): Button {
            val view = Button(this).apply {
                text = value
                isAllCaps = false
                setOnClickListener { action() }
            }
            column.addView(view)
            return view
        }

        label("更新与诊断", heading = true)
        label("mina ${BuildConfig.VERSION_NAME}  ·  版本号 ${BuildConfig.VERSION_CODE}")
        statusView = TextView(this).apply {
            contentDescription = "更新状态"
            textSize = 15f
            setTextColor(Color.rgb(96, 84, 75))
            setPadding(0, padding / 2, 0, padding / 4)
            setLineSpacing(0f, 1.15f)
        }
        column.addView(statusView)
        progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            contentDescription = "更新进度"
            max = 100
            isIndeterminate = false
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply {
                topMargin = padding / 4
                bottomMargin = padding / 4
            }
        }
        column.addView(progressBar)
        checkButton = button(UpdateText.CHECK) { updates.check() }
        downloadButton = button(UpdateText.DOWNLOAD) { updates.download() }.apply { visibility = View.GONE }
        retryButton = button(UpdateText.RETRY) { updates.retry() }.apply { visibility = View.GONE }
        label("运行日志", heading = true)
        label("最近的运行事件只保存在本机。可导出 JSON 文件后手动传递。")
        button("导出诊断记录") { startExport() }
        button("返回首页") { finish() }
        setContentView(ScrollView(this).apply { addView(column) })
        render(updates.status)
    }

    private fun render(status: UpdateStatus) {
        if (!::statusView.isInitialized) return
        statusView.text = UpdateText.status(status)
        when {
            status.indeterminate -> {
                progressBar.visibility = View.VISIBLE
                progressBar.isIndeterminate = true
            }
            status is UpdateStatus.Downloading && status.progress != null -> {
                progressBar.visibility = View.VISIBLE
                progressBar.isIndeterminate = false
                progressBar.max = 100
                progressBar.progress = status.progress.percent
            }
            else -> progressBar.visibility = View.GONE
        }
        checkButton.isEnabled = status.canCheck
        downloadButton.visibility = if (status.canDownload) View.VISIBLE else View.GONE
        downloadButton.isEnabled = status.canDownload
        retryButton.visibility = if (status.canRetry) View.VISIBLE else View.GONE
        retryButton.isEnabled = status.canRetry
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
        if (::updates.isInitialized) updates.onResume()
    }

    override fun onDestroy() {
        if (::updates.isInitialized) updates.close()
        super.onDestroy()
    }

    private companion object {
        const val REQUEST_EXPORT = 1001
    }
}

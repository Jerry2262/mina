package com.jerry.mina

import android.app.Activity
import android.content.Intent
import android.graphics.Typeface
import android.os.Bundle
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.text.style.StyleSpan
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import com.jerry.mina.diagnostics.Diagnostics
import com.jerry.mina.update.FailureCopy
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
    private lateinit var failureButton: Button
    private lateinit var exportFeedback: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        updates = Updates(this, ::render)
        val horizontalPadding = dp(if (resources.configuration.screenWidthDp < 360) 12 else 16)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(getColor(R.color.mina_paper))
        }

        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = dp(56)
            setPadding(dp(8), dp(4), dp(16), dp(4))
        }
        val backButton = ImageButton(this).apply {
            contentDescription = getString(R.string.back_to_chat)
            setImageResource(R.drawable.ic_back)
            background = getDrawable(R.drawable.bg_icon_button)
            backgroundTintList = null
            scaleType = ImageView.ScaleType.CENTER_INSIDE
            setPadding(dp(12), dp(12), dp(12), dp(12))
            setOnClickListener { finish() }
        }
        topBar.addView(backButton, LinearLayout.LayoutParams(dp(48), dp(48)))
        val titleView = TextView(this).apply {
            text = getString(R.string.maintenance_title)
            styleText(this, R.style.MinaTextPageTitle, 1.4f)
        }
        topBar.addView(
            titleView,
            LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = dp(4)
            },
        )
        root.addView(topBar)

        val scroll = ScrollView(this).apply {
            isFillViewport = true
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(horizontalPadding, dp(16), horizontalPadding, dp(24))
        }

        val versionView = TextView(this).apply {
            text = getString(R.string.maintenance_version, BuildConfig.VERSION_NAME, BuildConfig.VERSION_CODE)
            styleText(this, R.style.MinaTextHelper, 20f / 13f)
        }
        content.addView(versionView)

        statusView = TextView(this).apply {
            styleText(this, R.style.MinaTextBody, 26f / 16f)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            setPadding(0, dp(8), 0, 0)
        }
        content.addView(statusView)

        progressBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            contentDescription = getString(R.string.update_progress_description)
            progressDrawable = getDrawable(R.drawable.progress_update)
            indeterminateDrawable = getDrawable(R.drawable.progress_update_indeterminate)
            progressTintList = null
            progressBackgroundTintList = null
            indeterminateTintList = null
            max = 100
            isIndeterminate = false
            visibility = View.GONE
            minimumHeight = dp(6)
            setPadding(0, 0, 0, 0)
        }
        content.addView(
            progressBar,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(6)).apply {
                topMargin = dp(12)
            },
        )

        downloadButton = actionButton(UpdateText.DOWNLOAD) { updates.download() }.apply {
            visibility = View.GONE
        }
        content.addView(downloadButton, actionButtonParams(topMargin = 16))
        failureButton = actionButton(UpdateText.RECHECK) { updates.retry() }.apply {
            visibility = View.GONE
        }
        content.addView(failureButton, actionButtonParams(topMargin = 16))
        checkButton = actionButton(UpdateText.CHECK) { updates.check() }
        content.addView(checkButton, actionButtonParams(topMargin = 16))

        val sectionTitle = TextView(this).apply {
            text = getString(R.string.diagnostics_section_title)
            styleText(this, R.style.MinaTextSection, 24f / 17f)
        }
        content.addView(
            sectionTitle,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(24)
            },
        )
        val sectionDescription = TextView(this).apply {
            text = getString(R.string.diagnostics_section_description)
            styleText(this, R.style.MinaTextHelper, 20f / 13f)
            setPadding(0, dp(8), 0, 0)
        }
        content.addView(sectionDescription)

        val exportButton = actionButton(getString(R.string.export_diagnostics), ButtonStyle.SECONDARY) {
            startExport()
        }
        content.addView(exportButton, actionButtonParams(topMargin = 16))

        exportFeedback = TextView(this).apply {
            visibility = View.GONE
            styleText(this, R.style.MinaTextHint, 20f / 14f)
            setPadding(dp(16), dp(12), dp(16), dp(12))
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        content.addView(exportFeedback, actionButtonParams(topMargin = 12))

        val backToChat = Button(this).apply {
            text = getString(R.string.back_to_chat)
            isAllCaps = false
            gravity = Gravity.CENTER
            minimumHeight = dp(48)
            minWidth = dp(48)
            setPadding(dp(20), dp(12), dp(20), dp(12))
            stateListAnimator = null
            elevation = 0f
            setTextAppearance(R.style.MinaTextButton)
            setLineSpacing(0f, 1.5f)
            styleButton(this, ButtonStyle.TEXT)
            setOnClickListener { finish() }
        }
        content.addView(backToChat, actionButtonParams(topMargin = 24))

        scroll.addView(content)
        root.addView(scroll)
        setContentView(root)
        render(updates.status)
    }

    private fun render(status: UpdateStatus) {
        if (!::statusView.isInitialized) return
        val copy = (status as? UpdateStatus.Failed)?.failure?.let(UpdateText::failure)
        if (copy != null) {
            renderFailure(copy)
            failureButton.text = copy.primaryLabel
        } else {
            statusView.text = UpdateText.status(status)
            statusView.setTextColor(getColor(R.color.mina_ink))
        }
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
        val download = status.canDownload
        val failed = status.canRetry
        val check = status.canCheck
        // 非失败状态沿用既有按钮显示规则（进行中仍显示禁用的“检查更新”）；失败状态按设计显示或隐藏。
        val showCheck = if (copy != null) copy.showCheck else true
        downloadButton.visibility = if (download) View.VISIBLE else View.GONE
        failureButton.visibility = if (failed) View.VISIBLE else View.GONE
        checkButton.visibility = if (showCheck) View.VISIBLE else View.GONE
        setButtonEnabled(downloadButton, download)
        setButtonEnabled(failureButton, failed)
        setButtonEnabled(checkButton, check)
        styleButton(downloadButton, ButtonStyle.PRIMARY)
        styleButton(failureButton, ButtonStyle.PRIMARY)
        styleButton(checkButton, if (check && !download && !failed) ButtonStyle.PRIMARY else ButtonStyle.SECONDARY)
        (checkButton.layoutParams as? LinearLayout.LayoutParams)?.let {
            it.topMargin = dp(if (download || failed) 12 else 16)
        }
    }

    private fun renderFailure(copy: FailureCopy) {
        // 标题与说明在同一个状态节点中：一个 live region 节点只播报一次，标题单独用错误色。
        val text = SpannableStringBuilder()
        val titleStart = text.length
        text.append(copy.title)
        text.setSpan(
            ForegroundColorSpan(getColor(R.color.mina_error)),
            titleStart,
            text.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        text.setSpan(StyleSpan(Typeface.BOLD), titleStart, text.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        text.append("\n")
        val descriptionStart = text.length
        text.append(copy.description)
        text.setSpan(
            ForegroundColorSpan(getColor(R.color.mina_ink)),
            descriptionStart,
            text.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        statusView.text = text
        statusView.setTextColor(getColor(R.color.mina_ink))
    }

    private fun actionButton(label: String, style: ButtonStyle = ButtonStyle.PRIMARY, action: () -> Unit): Button =
        Button(this).apply {
            text = label
            isAllCaps = false
            gravity = Gravity.CENTER
            minimumHeight = dp(48)
            minHeight = dp(48)
            minWidth = dp(48)
            setPadding(dp(20), dp(12), dp(20), dp(12))
            stateListAnimator = null
            elevation = 0f
            setTextAppearance(R.style.MinaTextButton)
            setLineSpacing(0f, 1.5f)
            styleButton(this, style)
            setOnClickListener {
                clearExportFeedback()
                action()
            }
        }

    private fun actionButtonParams(topMargin: Int): LinearLayout.LayoutParams =
        LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply {
            this.topMargin = dp(topMargin)
        }

    private fun styleButton(button: Button, style: ButtonStyle) {
        val backgroundRes = when (style) {
            ButtonStyle.PRIMARY -> R.drawable.bg_button_primary
            ButtonStyle.SECONDARY -> R.drawable.bg_button_secondary
            ButtonStyle.TEXT -> R.drawable.bg_button_text
        }
        val colorRes = if (style == ButtonStyle.PRIMARY) {
            R.color.mina_button_primary_text
        } else {
            R.color.mina_button_text
        }
        button.background = getDrawable(backgroundRes)
        button.backgroundTintList = null
        button.setTextColor(getColorStateList(colorRes))
    }

    private fun setButtonEnabled(button: Button, enabled: Boolean) {
        button.isEnabled = enabled
        button.isClickable = enabled
        button.isFocusable = enabled
    }

    private fun styleText(view: TextView, styleRes: Int, lineSpacingMultiplier: Float) {
        view.setTextAppearance(styleRes)
        view.setLineSpacing(0f, lineSpacingMultiplier)
    }

    private fun showExportFeedback(messageRes: Int, success: Boolean) {
        val message = getString(messageRes)
        exportFeedback.text = message
        exportFeedback.contentDescription = message
        exportFeedback.setTextColor(getColor(if (success) R.color.mina_success else R.color.mina_error))
        exportFeedback.background = getDrawable(
            if (success) R.drawable.bg_feedback_success else R.drawable.bg_feedback_error,
        )
        exportFeedback.visibility = View.VISIBLE
    }

    private fun clearExportFeedback() {
        if (!::exportFeedback.isInitialized) return
        exportFeedback.visibility = View.GONE
        exportFeedback.text = ""
        exportFeedback.contentDescription = null
    }

    private fun startExport() {
        clearExportFeedback()
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "application/json"
            putExtra(Intent.EXTRA_TITLE, "mina-diagnostics-${BuildConfig.VERSION_NAME}.json")
        }
        try {
            startActivityForResult(intent, REQUEST_EXPORT)
        } catch (_: RuntimeException) {
            showExportFeedback(R.string.export_picker_failed, success = false)
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_EXPORT || resultCode != RESULT_OK) return
        val uri = data?.data ?: return
        runCatching { Diagnostics.export(this, uri) }.onSuccess {
            showExportFeedback(R.string.export_success, success = true)
        }.onFailure {
            showExportFeedback(R.string.export_failed, success = false)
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

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density + 0.5f).toInt()

    private enum class ButtonStyle { PRIMARY, SECONDARY, TEXT }

    private companion object {
        const val REQUEST_EXPORT = 1001
    }
}

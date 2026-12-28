package com.jerry.mina

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.text.InputType
import android.util.AtomicFile
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** No network access until the user confirms the exact snapshot shown in preview(). */
internal object Reports {
    private val sending = AtomicBoolean()
    private val tokenPattern = Regex("[A-Za-z0-9_-]{32,128}")
    private class Destination(val url: URL, val token: String)

    private fun config(context: Context) = AtomicFile(File(context.noBackupFilesDir, "reports.json"))

    private fun endpoint(text: String): URL {
        require(text.length <= 512)
        val uri = URI(text)
        require(!uri.host.isNullOrBlank() && uri.userInfo == null && uri.query == null && uri.fragment == null)
        require(uri.port == -1 || uri.port in 1..65535)
        // Local integration only: adb reverse can reach the host's loopback receiver.
        require(uri.scheme == "https" || (uri.scheme == "http" && uri.host == "127.0.0.1"))
        return uri.toURL()
    }

    private fun load(context: Context): Destination? = runCatching {
        val obj = JSONObject(config(context).readFully().decodeToString())
        val token = obj.getString("token")
        require(tokenPattern.matches(token))
        Destination(endpoint(obj.getString("address")), token)
    }.getOrNull()

    private fun save(context: Context, url: URL, token: String) {
        val data = JSONObject().put("address", url.toString()).put("token", token).toString()
        val file = config(context)
        val out = file.startWrite()
        try {
            out.write(data.toByteArray())
            file.finishWrite(out)
        } catch (e: IOException) {
            file.failWrite(out)
            throw e
        }
    }

    fun configure(activity: Activity) {
        val existing = load(activity)
        val fields = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val padding = (20 * resources.displayMetrics.density).toInt()
            setPadding(padding, 0, padding, 0)
        }
        val address = EditText(activity).apply {
            hint = "接收地址"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setSingleLine()
            setText(existing?.url?.toString())
            setSelectAllOnFocus(true)
        }
        val secret = EditText(activity).apply {
            hint = "写入令牌"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            setSingleLine()
        }
        fields.addView(address)
        fields.addView(secret)
        val dialog = AlertDialog.Builder(activity)
            .setTitle("配置诊断接收端")
            .setMessage("填写完整 HTTPS 地址（含 /reports）和写入令牌。更改配置时需要重新输入令牌。")
            .setView(fields)
            .setPositiveButton("保存", null)
            .setNegativeButton("取消", null)
        if (existing != null) {
            dialog.setNeutralButton("清除配置") { _, _ -> config(activity).delete() }
        }
        val window = dialog.show()
        window.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val url = runCatching { endpoint(address.text.toString().trim()) }.getOrNull()
            val token = secret.text.toString().trim()
            when {
                url == null -> address.error = "请填写 HTTPS 地址，不含用户名、查询参数或片段"
                !tokenPattern.matches(token) -> secret.error = "令牌需为 32–128 位字母、数字、下划线或短横线"
                else -> try {
                    save(activity, url, token)
                    window.dismiss()
                    Toast.makeText(activity, "已保存诊断接收端", Toast.LENGTH_SHORT).show()
                } catch (e: IOException) {
                    address.error = "配置保存失败，请检查本机可用空间"
                }
            }
        }
    }

    fun preview(activity: Activity) {
        val destination = load(activity)
        val snapshot = Diagnostics.snapshot(activity)
        val dialog = AlertDialog.Builder(activity)
            .setTitle("预览诊断记录")
            .setNegativeButton("取消", null)
        if (destination == null) {
            dialog.setMessage("仅保存在本机。请先配置接收端，再预览并确认发送。\n\n$snapshot")
                .setPositiveButton("配置接收端") { _, _ -> configure(activity) }
        } else {
            dialog.setMessage("发送到 ${destination.url}\n仅发送以下版本、系统级别和最近事件：\n\n$snapshot")
                .setPositiveButton("确认发送") { _, _ -> send(activity, destination, snapshot) }
        }
        dialog.show()
    }

    private fun send(activity: Activity, destination: Destination, snapshot: String) {
        if (!sending.compareAndSet(false, true)) {
            Toast.makeText(activity, "正在发送上一次报告", Toast.LENGTH_SHORT).show()
            return
        }
        Toast.makeText(activity, "正在发送诊断记录", Toast.LENGTH_SHORT).show()
        thread(name = "mina-reports") {
            val result = runCatching { upload(destination, snapshot.toByteArray()) }
            sending.set(false)
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                val id = result.getOrNull()
                val message = when (val error = result.exceptionOrNull()) {
                    null -> "报告编号：$id"
                    is Rejected -> "接收端返回 HTTP ${error.status}，请核对地址和令牌。"
                    else -> "未收到报告编号，请检查网络、证书和接收端后重试。"
                }
                val window = AlertDialog.Builder(activity)
                    .setTitle(if (id != null) "发送成功" else "发送失败")
                    .setMessage(message)
                    .setPositiveButton("知道了", null)
                    .show()
                window.findViewById<TextView>(android.R.id.message)?.setTextIsSelectable(true)
            }
        }
    }

    private class Rejected(val status: Int) : IOException()

    private fun upload(destination: Destination, body: ByteArray): String {
        val connection = destination.url.openConnection() as HttpURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = 8_000
            connection.readTimeout = 10_000
            connection.requestMethod = "POST"
            connection.doOutput = true
            connection.setRequestProperty("Authorization", "Bearer ${destination.token}")
            connection.setRequestProperty("Content-Type", "application/json; charset=utf-8")
            connection.setFixedLengthStreamingMode(body.size)
            connection.outputStream.use { it.write(body) }
            val status = connection.responseCode
            if (status != 201) throw Rejected(status)
            val reply = ByteArray(1025)
            var size = 0
            connection.inputStream.use { input ->
                while (size < reply.size) {
                    val n = input.read(reply, size, reply.size - size)
                    if (n < 0) break
                    size += n
                }
            }
            require(size < reply.size)
            val id = JSONObject(reply.decodeToString(0, size)).getString("id")
            require(id.matches(Regex("[0-9a-f]{24}")))
            return id
        } finally {
            connection.disconnect()
        }
    }
}

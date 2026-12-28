# Mina 私有诊断接收端

手机仅在用户预览后点「确认发送」时上传该份快照。发生可识别的异常后，下次启动提醒一次，可直接关闭。普通强制停止、内存回收不会触发提醒。Android 8–10 依赖 JVM、Rust 留下的标记；Android 11 起还检查本应用主进程最近的系统退出记录。进程未能留下标记、系统无记录或应用无法重新启动时，可能取不到报告。

报告包含当前应用版本、Android API 等级，以及最多 **64 条**事件（记录时间 `at`，单位毫秒；记录时应用版本号 `code`；白名单事件 `event`）。崩溃事件在下次启动检测到时记入，时间和版本表示**检测时**。报告不含输入内容、存档、设备标识、异常原文、堆栈、系统日志或写入令牌。接收地址和令牌保存在应用私有的免备份目录；在「配置诊断接收端」可清除，卸载后需要重新配置。

## 本机联调

在仓库根目录运行。接收端只用 Python 3.10+ 标准库。

```bash
source scripts/env.sh
export UV_CACHE_DIR="$PWD/.tools/uv-cache"
uv run --offline --no-project python -B -m unittest discover -s server -v
```

用密码管理器生成 **32–128 位**的随机写入令牌，字符限英文字母、数字、`_`、`-`。本地测试使用独立的临时令牌，不能沿用公网令牌。交互式启动示例（令牌由本人在本机输入，不粘贴到聊天、脚本或命令行参数）：

```bash
read -rs -p '临时令牌：' MINA_REPORT_TOKEN
MINA_REPORT_TOKEN="$MINA_REPORT_TOKEN" uv run --offline --no-project python -B server/receiver.py --directory .secrets/reports-test
```

另开终端，执行 `source scripts/env.sh`，使用项目模拟器的实际序列号。`adb -s emulator-5554 reverse tcp:8765 tcp:8765` 将设备回环请求转到宿主机。在手机「更新与诊断 → 设置接收服务器」中填写 `http://127.0.0.1:8765/reports` 和临时令牌。仅此回环地址允许 HTTP，公网地址须用 HTTPS。点「保存 → 预览诊断报告 → 确认发送」，核对「发送成功」里的 24 位编号与 `.secrets/reports-test/<编号>.json`，文件内容应和预览一致。改用错误令牌应返回 401，目录中无新增报告。

结束后在手机清除该配置，执行 `adb -s emulator-5554 reverse --remove tcp:8765`；在服务终端按 Ctrl+C 并执行 `unset MINA_REPORT_TOKEN`。

## 公网部署（需先配置域名、受信任证书和服务器访问权限）

1. 将 `receiver.py` 安装到服务器应用目录，例如 `/opt/mina/receiver.py`。以独立的非特权用户运行，使用该用户拥有的专用 `0700` 数据目录，放在网站根目录以外。每个报告文件权限为 `0600`，本机仅保留最近 100 份。接收端只写入，不提供网络读取接口；按编号登录服务器查询。定期检查磁盘和权限。
2. 由进程管理器从受限的环境文件提供 `MINA_REPORT_TOKEN`，不要把令牌编进 APK 或写到仓库。建议使用 32 个随机字节生成的无填充 URL-safe Base64。启动命令示例：

   ```bash
   python3 -B /opt/mina/receiver.py --directory /var/lib/mina/reports
   ```

3. 接收端只监听 `127.0.0.1:8765`，保持此端口对公网关闭。在已有 HTTPS 站点仅代理 `POST /reports`，限制请求体为 16 KiB、每分钟 10 次左右，启用客户端超时和请求缓冲。保留 `Authorization` 与 `Content-Length`，禁止记录请求体或认证头。Nginx 示例，`limit_req_zone` 位于 `http` 块，`location` 放入对应的 TLS `server` 块：

   ```nginx
   limit_req_zone $binary_remote_addr zone=mina_reports:1m rate=10r/m;

   location = /reports {
       limit_except POST { deny all; }
       limit_req zone=mina_reports burst=3 nodelay;
       client_max_body_size 16k;
       client_body_timeout 10s;
       proxy_request_buffering on;
       proxy_pass http://127.0.0.1:8765;
       access_log off;
   }
   ```

4. 在手机填最终地址 `https://<域名>/reports`，不能带用户名、密码、查询参数或片段，客户端拒绝重定向。验收一次错误令牌和一次成功上传，并按编号核对。轮换时更新服务端环境文件、重启服务，再在手机重填令牌。停用时撤下代理并清除客户端配置。

协议：`POST /reports`、`Content-Type: application/json`、`Authorization: Bearer <令牌>`，成功为 HTTP 201 和 `{"id":"<24位小写十六进制编号>"}`。400 表示结构或字段不合法，401 表示鉴权失败，413 表示请求过大，415 表示媒体类型不正确，503 表示写入或清理失败。若网络中断未收到编号，服务器可能已落盘，手动重试会创建新的报告。

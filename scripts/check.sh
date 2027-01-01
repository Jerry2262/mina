#!/usr/bin/env bash
# 一次只构建一个候选；冻结后释放构建锁，设备验收期间允许下一轮编辑和编译。
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/env.sh

# 证据与冻结副本根固定为 .local/artifacts，由 env.sh 导出给子脚本。
out=$MINA_ARTIFACTS

usage() {
    cat <<'EOF'
用法: bash scripts/check.sh <命令>

命令:
  fast              主机快速测试（cargo test --locked），不构建、不进设备
  apk               构建、校验并冻结 release APK 到 .local/artifacts/candidate-*/dist/
  device            同 apk，再在自动化 AVD 上运行 tests/device/smoke.py <APK>
  chat              构建调试包（testDebugUnitTest + assembleDebug），再在自动化 AVD 上运行
                    tests/device/roles_29.py <APK>（v0.1.7 多角色调试基线，本地 HTTPS 假服务，需 Node.js 22+）
  run               同 apk，再在 PC 可见窗口模拟器安装并启动同一份签名包（保留数据）
  -h, --help        显示本帮助

  chat 不冻结为发布候选，使用调试签名包，与 release 包不能互相覆盖；切换时在专用
  自动化 AVD 上显式卸载同名包。发布候选不跑假服务聊天，也不含测试 CA。
  聊天验收所需测试 CA/服务器证书只在本地忽略目录 .local/test-chat/，私钥不入库；
  首次或缺失时运行 bash tests/device/setup_test_chat.sh 生成（公开 CA 证书写入
  android/app/src/debug/res/raw/mina_test_ca.pem）。

环境变量:
  MINA_AVD / ANDROID_SERIAL              自动化 AVD / 序列号（默认 mina_api34 / emulator-5554）
  MINA_MANUAL_AVD / MINA_MANUAL_SERIAL   人工 AVD / 序列号（默认 mina_manual / emulator-5556）
  MINA_BOOT_TIMEOUT                      等待模拟器启动完成秒数（默认 180）
  MINA_TEST_CHAT                         测试 CA/服务器证书目录（默认 .local/test-chat）

设备相关命令需要可访问 /dev/kvm 的宿主环境；run 还需要图形显示。
EOF
}

if (( $# == 0 )); then usage; exit 0; fi
mode=$1
case $mode in
    -h|--help)
        (( $# == 1 )) || { usage >&2; exit 2; }
        usage
        exit 0 ;;
    fast)
        (( $# == 1 )) || { echo 'fast 不接受参数' >&2; usage >&2; exit 2; }
        cargo test --locked
        exit 0 ;;
    apk|device|chat|run)
        (( $# == 1 )) || { echo "$mode 不接受参数" >&2; usage >&2; exit 2; } ;;
    *)
        echo "未知命令：$1" >&2
        usage >&2
        exit 2 ;;
esac

case $mode in
    device|chat|run) mina_require_avd_isolation || exit 2 ;;
esac

if [[ $mode == chat ]]; then
    for material in ca.pem server.pem server.key; do
        if [[ ! -f $MINA_TEST_CHAT/$material ]]; then
            echo "缺少 $MINA_TEST_CHAT/$material；先运行 bash tests/device/setup_test_chat.sh 生成测试 CA 与服务器证书（私钥只留在 .local/test-chat/）。" >&2
            exit 1
        fi
    done
    debug_ca=android/app/src/debug/res/raw/mina_test_ca.pem
    if [[ ! -f $debug_ca ]] || ! cmp -s "$MINA_TEST_CHAT/ca.pem" "$debug_ca"; then
        echo "调试 CA 资源 $debug_ca 与本地测试 CA 不一致；运行 bash tests/device/setup_test_chat.sh 同步或重新生成。" >&2
        exit 1
    fi
fi

inputs() {
    # 同时覆盖已跟踪和新增源码；排除缓存、自动生成的 Kotlin、签名材料与本地配置。
    git ls-files -co --exclude-standard -z -- src android Cargo.toml Cargo.lock rust-toolchain.toml scripts/release-metadata.py |
        sort -zu | while IFS= read -r -d '' file; do
            if [[ -f $file ]]; then sha256sum -- "$file"; fi
        done | sha256sum | cut -d' ' -f1
}

mkdir -p "$out"
exec 9>"$out/build.lock"
flock -w 900 9 || { echo '等待构建锁超时' >&2; exit 1; }
before=$(inputs)

if [[ $mode == chat ]]; then
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}" android/gradlew -p android --max-workers=4 testDebugUnitTest assembleDebug --console=plain 9>&-
    apk=android/app/build/outputs/apk/debug/app-debug.apk
    [[ -f $apk ]] || { echo "未找到调试包：$apk" >&2; exit 1; }
    [[ $before == "$(inputs)" ]] || { echo '构建期间源码变化，丢弃本次结果，请重新运行 chat。' >&2; exit 1; }
    digest=$(sha256sum "$apk" | cut -d' ' -f1)
    flock -u 9
    echo "调试包（不冻结为发布候选）：$apk"
    echo "$digest  $(basename "$apk")"
    bash scripts/emulator.sh start
    uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/roles_29.py "$apk"
    exit 0
fi

gradle_args=(-p android)
gradle_args+=(--max-workers=4 testReleaseUnitTest assembleRelease --console=plain)
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}" android/gradlew "${gradle_args[@]}" 9>&-
run=$(mktemp -d "$out/candidate-XXXXXXXX")
apk=$(python3 scripts/release-metadata.py package android/app/build/outputs/apk/release/app-release.apk "$run/dist")
python3 scripts/release-metadata.py verify "$apk"
[[ $before == "$(inputs)" ]] || { echo '构建期间源码变化，丢弃本次结果，请重新打包。' >&2; exit 1; }
printf 'commit=%s\ninputs=%s\n' "$(git rev-parse HEAD)" "$before" > "$run/source.txt"
flock -u 9
echo "已冻结 $apk，可继续开发；打包和校验耗时 ${SECONDS}s"
sha256sum "$apk"

case $mode in
    apk) exit 0 ;;
    device)
        smoke=(uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/smoke.py "$apk")
        bash scripts/emulator.sh start
        "${smoke[@]}"
        exit 0 ;;
esac

# run：人工操作，窗口模拟器；装入同一份冻结签名包，保留应用数据，不自动卸载或清数据。
bash scripts/emulator.sh window

install_log="$run/install.log"
if ! timeout 180 adb -s "$MINA_MANUAL_SERIAL" install -r "$apk" >"$install_log" 2>&1; then
    cat "$install_log" >&2
    echo "安装失败：保留设备上的现有应用与数据。若为签名不一致，请在确认后人工处理，不自动卸载。" >&2
    exit 1
fi
cat "$install_log"
if ! launch=$(timeout 60 adb -s "$MINA_MANUAL_SERIAL" shell am start -W -n com.jerry.mina/com.jerry.mina.MainActivity 2>&1); then
    echo "启动应用失败：$launch" >&2
    exit 1
fi
printf '%s\n' "$launch"
[[ $launch == *'Status: ok'* ]] || { echo '应用未正常启动（期望 Status: ok），请查看设备界面与 adb logcat。' >&2; exit 1; }
echo "已在 $MINA_MANUAL_SERIAL（$MINA_MANUAL_AVD）打开 mina；窗口保留，供人工操作。"

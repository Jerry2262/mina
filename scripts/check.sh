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
  fast                  主机快速测试（cargo test --locked），不构建、不进设备
  apk [--host-only]     构建、校验并冻结 release APK 到 .local/artifacts/candidate-*/dist/
  device [--host-only]  同 apk，再在自动化 AVD 上运行 tests/device/smoke.py <APK>
  run                   同 apk，再在 PC 可见窗口模拟器安装并启动同一份签名包（保留数据）
  -h, --help            显示本帮助

  --host-only 传 -Pdemo=false 构建纯宿主变体，device 同时把它传给 smoke.py；
  source.txt 的 variant 记录 default 或 host-only。默认构建带演示。

环境变量:
  MINA_AVD / ANDROID_SERIAL              自动化 AVD / 序列号（默认 mina_api34 / emulator-5554）
  MINA_MANUAL_AVD / MINA_MANUAL_SERIAL   人工 AVD / 序列号（默认 mina_manual / emulator-5556）
  MINA_BOOT_TIMEOUT                      等待模拟器启动完成秒数（默认 180）

设备相关命令需要可访问 /dev/kvm 的宿主环境；run 还需要图形显示。
EOF
}

if (( $# == 0 )); then usage; exit 0; fi
mode=$1
host_only=
case $mode in
    -h|--help)
        (( $# == 1 )) || { usage >&2; exit 2; }
        usage
        exit 0 ;;
    fast)
        (( $# == 1 )) || { echo 'fast 不接受参数' >&2; usage >&2; exit 2; }
        cargo test --locked
        exit 0 ;;
    apk|device)
        if (( $# == 2 )) && [[ $2 == --host-only ]]; then
            host_only=1
        elif (( $# != 1 )); then
            echo "无效参数：$*" >&2
            usage >&2
            exit 2
        fi ;;
    run)
        (( $# == 1 )) || { echo 'run 不接受参数' >&2; usage >&2; exit 2; } ;;
    *)
        echo "未知命令：$1" >&2
        usage >&2
        exit 2 ;;
esac
variant=default
if [[ -n $host_only ]]; then variant=host-only; fi

case $mode in
    device|run) mina_require_avd_isolation || exit 2 ;;
esac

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
gradle_args=(-p android)
if [[ -n $host_only ]]; then gradle_args+=(-Pdemo=false); fi
gradle_args+=(--max-workers=4 testReleaseUnitTest assembleRelease --console=plain)
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}" android/gradlew "${gradle_args[@]}" 9>&-
run=$(mktemp -d "$out/candidate-XXXXXXXX")
apk=$(python3 scripts/release-metadata.py package android/app/build/outputs/apk/release/app-release.apk "$run/dist")
python3 scripts/release-metadata.py verify "$apk"
[[ $before == "$(inputs)" ]] || { echo '构建期间源码变化，丢弃本次结果，请重新打包。' >&2; exit 1; }
printf 'commit=%s\ninputs=%s\nvariant=%s\n' "$(git rev-parse HEAD)" "$before" "$variant" > "$run/source.txt"
flock -u 9
echo "已冻结 $apk，可继续开发；打包和校验耗时 ${SECONDS}s"
sha256sum "$apk"

case $mode in
    apk) exit 0 ;;
    device)
        smoke=(uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python tests/device/smoke.py "$apk")
        if [[ -n $host_only ]]; then smoke+=(--host-only); fi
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

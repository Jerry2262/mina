#!/usr/bin/env bash
# 启动或复用仓库本机的测试 AVD；就绪判据是 boot_completed 且 AVD 身份、ABI 匹配。
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/env.sh

usage() {
    cat <<'EOF'
用法: bash scripts/emulator.sh [start|window]

  start   无窗口启动/复用自动化 AVD（MINA_AVD=mina_api34，ANDROID_SERIAL=emulator-5554）
  window  带窗口启动/复用人工 AVD（MINA_MANUAL_AVD=mina_manual，MINA_MANUAL_SERIAL=emulator-5556）

已运行的模拟器会被复用；序列号上是其他 AVD 时拒绝接管。不清除数据。
EOF
}

if (( $# > 1 )); then usage >&2; exit 2; fi
mode=${1:-start}
case $mode in
    start|window) ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac

if [[ $mode == start ]]; then
    name=$MINA_AVD
    serial=$ANDROID_SERIAL
else
    name=$MINA_MANUAL_AVD
    serial=$MINA_MANUAL_SERIAL
fi
mina_require_avd_isolation || exit 2
[[ $serial =~ ^emulator-[0-9]{4}$ ]] || {
    echo "序列号必须是 emulator-<4 位端口>（如 emulator-5554）：$serial" >&2
    exit 2
}
[[ $name =~ ^[A-Za-z0-9_-]+$ ]] || {
    echo "AVD 名只允许字母、数字、_、-：$name" >&2
    exit 2
}
port=${serial#emulator-}
if (( port < 5554 || port > 5682 || port % 2 != 0 )); then
    echo "模拟器端口必须是 5554–5682 的偶数：$port" >&2
    exit 2
fi

out=$MINA_ARTIFACTS
image='system-images;android-34;google_apis;x86_64'
boot_timeout=${MINA_BOOT_TIMEOUT:-180}
[[ $boot_timeout =~ ^[1-9][0-9]*$ ]] || { echo "MINA_BOOT_TIMEOUT 必须是正整数：$boot_timeout" >&2; exit 2; }

display_ready() {
    local dir sock
    if [[ -n ${WAYLAND_DISPLAY:-} ]]; then
        for dir in "${XDG_RUNTIME_DIR:-}" /mnt/wslg/runtime-dir "/run/user/$(id -u)"; do
            [[ -n $dir && -S "$dir/$WAYLAND_DISPLAY" ]] && return 0
        done
    fi
    if [[ ${DISPLAY:-} =~ ^:([0-9]+)(\.[0-9]+)?$ ]]; then
        for sock in "/tmp/.X11-unix/X${BASH_REMATCH[1]}" "/mnt/wslg/.X11-unix/X${BASH_REMATCH[1]}"; do
            [[ -S $sock ]] && return 0
        done
    fi
    return 1
}

mkdir -p "$out" "$ANDROID_AVD_HOME"
log="$out/$serial.log"
exec 9>"$ANDROID_AVD_HOME/$name.start.lock"
flock -w 210 9 || { echo "等待 $name 的启动锁超时：另一个启动流程仍在运行。" >&2; exit 1; }

start_adb() {
    local adb_log="$out/adb-server.log"
    local probe=5 ready=30
    # 正常环境秒级就绪。若 127.0.0.1:5037 无监听且连接 SYN 被丢弃，
    # adb start-server 会先在连接探测上耗约 2 分钟；超时后直接启动 server 绕过探测。
    if timeout "$probe" adb start-server 9>&- >/dev/null 2>&1; then
        return 0
    fi
    echo "adb start-server 在 ${probe}s 内未完成，改为直接启动 adb server（日志：$adb_log）" >&2
    nohup adb -L tcp:5037 server nodaemon 9>&- </dev/null >"$adb_log" 2>&1 &
    local adb_server_pid=$!
    local deadline=$(( SECONDS + ready ))
    until timeout 2 adb start-server 9>&- >/dev/null 2>&1; do
        if (( SECONDS >= deadline )); then
            if kill -0 "$adb_server_pid" 2>/dev/null; then
                kill "$adb_server_pid" 2>/dev/null || true
            fi
            echo "adb server 未在 ${ready}s 内就绪：请检查 $adb_log、5037 端口占用与当前 adb 进程。" >&2
            return 1
        fi
        sleep 0.2
    done
}

adb_t0=$SECONDS
start_adb || exit 1
adb_elapsed=$(( SECONDS - adb_t0 ))
boot_started=$SECONDS

pid=
if ! adb devices 9>&- | cut -f1 | grep -Fxq "$serial"; then
    if [[ $mode == window ]] && ! display_ready; then
        echo 'window 模式找不到图形显示（DISPLAY/WAYLAND_DISPLAY 或对应 socket 不可用）。请在 PC 桌面会话（如 WSLg）中运行。' >&2
        exit 1
    fi
    if [[ $(uname) == Linux && ! -w /dev/kvm ]]; then
        echo '当前环境没有可写的 /dev/kvm：请在能访问 KVM 的宿主终端执行（代理沙箱可能不暴露 /dev/kvm），再复用设备。' >&2
        exit 1
    fi
    [[ -x $ANDROID_HOME/emulator/emulator && -d $ANDROID_HOME/system-images/android-34/google_apis/x86_64 ]] || {
        echo "缺少模拟器或系统镜像：sdkmanager emulator platform-tools '$image'" >&2
        exit 1
    }
    if [[ ! -f $ANDROID_AVD_HOME/$name.ini ]]; then
        echo "首次创建 AVD $name（$mode）..."
        avdmanager create avd -n "$name" -k "$image" --device pixel_6 <<<no
    fi
    flags=(-avd "$name" -port "$port" -no-audio -no-boot-anim -gpu swiftshader_indirect -accel on)
    if [[ $mode == start ]]; then flags+=(-no-window); fi
    # 保留数据与快照。文件锁只由启动脚本持有，不传给常驻模拟器。
    nohup emulator "${flags[@]}" 9>&- </dev/null >"$log" 2>&1 &
    pid=$!
    echo "已启动 $name（$serial），进程 $pid，日志 $log"
fi

until [[ $(timeout 5 adb -s "$serial" shell getprop sys.boot_completed 9>&- 2>/dev/null | tr -d '\r' || true) == 1 ]]; do
    if (( SECONDS - boot_started >= boot_timeout )) || { [[ -n $pid ]] && ! kill -0 "$pid" 2>/dev/null; }; then
        echo "模拟器未就绪（等待 ${boot_timeout}s）：请检查 $log 和 adb devices -l；若本次启动了模拟器，可用 adb -s $serial emu kill 结束。" >&2
        exit 1
    fi
    sleep 1
done

actual=$(timeout 10 adb -s "$serial" shell getprop ro.boot.qemu.avd_name 9>&- 2>/dev/null | tr -d '\r' || true)
if [[ $actual != "$name" ]]; then
    echo "拒绝接管 $serial：它是 ${actual:-未知设备}，期望 $name；未做任何修改。" >&2
    exit 1
fi
abi=$(timeout 10 adb -s "$serial" shell getprop ro.product.cpu.abilist 9>&- 2>/dev/null | tr -d '\r' || true)
[[ ,$abi, == *,arm64-v8a,* ]] || { echo "镜像缺少 arm64-v8a 支持：$abi" >&2; exit 1; }
echo "$serial ($name) 已就绪，ABI: $abi，AVD 启动耗时 $(( SECONDS - boot_started ))s（adb 启动 ${adb_elapsed}s 另计）"

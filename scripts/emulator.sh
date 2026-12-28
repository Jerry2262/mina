#!/usr/bin/env bash
# 在本机或 CI 复用同一个测试 AVD；启动完成的判据是设备可用，不是 adb 列出了它。
set -euo pipefail
cd "$(dirname "$0")/.."
[[ ${1:-start} == start ]] || { echo '用法: bash scripts/emulator.sh start' >&2; exit 2; }
: "${ANDROID_HOME:?先 source scripts/env.sh}"
export ANDROID_AVD_HOME="${ANDROID_AVD_HOME:-$PWD/.android-avd}"
export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$ANDROID_HOME/cmdline-tools/latest/bin:$PATH"
name=${MINA_AVD:-mina_api34}
serial=${ANDROID_SERIAL:-emulator-5554}
[[ $serial =~ ^emulator-([0-9]+)$ && $name =~ ^[A-Za-z0-9_-]+$ ]] || exit 2
port=${serial#emulator-}
image='system-images;android-34;google_apis;x86_64'
out="$PWD/.emulator-artifacts"
mkdir -p "$out" "$ANDROID_AVD_HOME"
exec 9>"$ANDROID_AVD_HOME/$name.start.lock"
flock -w 210 9
adb start-server
if ! adb devices | cut -f1 | grep -Fxq "$serial"; then
    [[ -x $ANDROID_HOME/emulator/emulator && -d $ANDROID_HOME/system-images/android-34/google_apis/x86_64 ]] || {
        echo "缺少模拟器或系统镜像：sdkmanager emulator platform-tools '$image'" >&2; exit 1;
    }
    if [[ $(uname) == Linux && ! -w /dev/kvm ]]; then
        echo '当前环境未获 KVM 访问权。在可访问 /dev/kvm 的宿主环境执行本脚本，再复用设备。' >&2
        exit 1
    fi
    if [[ ! -f $ANDROID_AVD_HOME/$name.ini ]]; then
        avdmanager create avd -n "$name" -k "$image" --device pixel_6 <<<no
    fi
    # 保留 Quick Boot 默认快照。文件锁只由启动脚本持有，不传给常驻模拟器。
    nohup emulator -avd "$name" -port "$port" -no-window -no-audio -no-boot-anim \
        -gpu swiftshader_indirect -accel on 9>&- </dev/null >"$out/$serial.log" 2>&1 &
    pid=$!
fi
until [[ $(timeout 5 adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null || true) == 1 ]]; do
    if (( SECONDS >= 180 )) || { [[ -n ${pid:-} ]] && ! kill -0 "$pid" 2>/dev/null; }; then
        echo "模拟器未就绪，请检查 $out/$serial.log 和 adb devices -l" >&2; exit 1
    fi
    sleep 1
done
actual=$(adb -s "$serial" shell getprop ro.boot.qemu.avd_name)
[[ $actual == "$name" ]] || { echo "拒绝接管其他 AVD：$serial 是 $actual，期望 $name" >&2; exit 1; }
abi=$(adb -s "$serial" shell getprop ro.product.cpu.abilist)
[[ ,$abi, == *,arm64-v8a,* ]] || { echo "镜像缺少 arm64-v8a 支持：$abi" >&2; exit 1; }
echo "$serial ($name) 已就绪，ABI: $abi，耗时 ${SECONDS}s"

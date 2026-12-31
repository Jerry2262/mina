# 本机构建与设备环境：工具链、AVD、缓存、证据都在仓库被忽略的 .local/ 下。
# 用法：source scripts/env.sh

_minadir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
_minaenv="${_minadir}/.local/env"

export ANDROID_HOME="${_minaenv}/android-sdk"
export ANDROID_SDK_ROOT="${ANDROID_HOME}"
export ANDROID_NDK_ROOT="${ANDROID_HOME}/ndk/30.0.16248370"
export ANDROID_NDK_HOME="${ANDROID_NDK_ROOT}"
export ANDROID_USER_HOME="${_minaenv}/android-user"
export ANDROID_AVD_HOME="${_minaenv}/android-avd"
export UV_CACHE_DIR="${_minaenv}/uv-cache"
export CARGO_HOME="${_minaenv}/cargo-home"
export GRADLE_USER_HOME="${_minaenv}/gradle-home"
export MINA_ARTIFACTS="${_minadir}/.local/artifacts"
# 调试包聊天验收的本地测试 CA/服务器证书/私钥；只在忽略目录，公开 CA 另存调试资源。
export MINA_TEST_CHAT="${MINA_TEST_CHAT:-${_minadir}/.local/test-chat}"
export JAVA_HOME="${JAVA_HOME:-/usr/lib/jvm/java-17-openjdk-amd64}"

# 自动化与人工操作使用独立 AVD 和端口；可用环境变量覆盖，但两者必须互不相同。
export MINA_AVD="${MINA_AVD:-mina_api34}"
export ANDROID_SERIAL="${ANDROID_SERIAL:-emulator-5554}"
export MINA_MANUAL_AVD="${MINA_MANUAL_AVD:-mina_manual}"
export MINA_MANUAL_SERIAL="${MINA_MANUAL_SERIAL:-emulator-5556}"

mina_require_avd_isolation() {
    if [[ $MINA_AVD == "$MINA_MANUAL_AVD" || $ANDROID_SERIAL == "$MINA_MANUAL_SERIAL" ]]; then
        echo "人工 AVD/序列号必须与自动化隔离：自动=$MINA_AVD/$ANDROID_SERIAL，人工=$MINA_MANUAL_AVD/$MINA_MANUAL_SERIAL" >&2
        return 1
    fi
}

export PATH="${HOME}/.cargo/bin:${ANDROID_HOME}/platform-tools:${ANDROID_HOME}/emulator:${ANDROID_HOME}/cmdline-tools/latest/bin:${PATH}"

# 目录级 rustup override 优先于工具链文件；主机和 Gradle 子进程都显式使用项目版本。
unset RUSTC CARGO_BUILD_RUSTC
RUSTUP_TOOLCHAIN=$(python3 -c 'import sys, tomllib; print(tomllib.load(sys.stdin.buffer)["toolchain"]["channel"])' < "$_minadir/rust-toolchain.toml") || return 1
export RUSTUP_TOOLCHAIN

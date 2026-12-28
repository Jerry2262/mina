# 本地构建环境变量：所有缓存与 SDK 路径均指向当前仓库目录内（配合 source 使用）
# 用法：source scripts/env.sh

_minadir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export ANDROID_HOME="${_minadir}/.android-sdk"
export ANDROID_SDK_ROOT="${ANDROID_HOME}"
export ANDROID_NDK_ROOT="${ANDROID_HOME}/ndk/30.0.16248370"
export ANDROID_NDK_HOME="${ANDROID_NDK_ROOT}"
export ANDROID_USER_HOME="${_minadir}/.android-user"
export ANDROID_AVD_HOME="${_minadir}/.android-avd"
export UV_CACHE_DIR="${_minadir}/.tools/uv-cache"
export CARGO_HOME="${_minadir}/.cargo-home"
export GRADLE_USER_HOME="${_minadir}/.gradle-home"
export JAVA_HOME="${JAVA_HOME:-/usr/lib/jvm/java-17-openjdk-amd64}"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"

export PATH="${HOME}/.cargo/bin:${ANDROID_HOME}/platform-tools:${ANDROID_HOME}/emulator:${ANDROID_HOME}/cmdline-tools/latest/bin:${PATH}"

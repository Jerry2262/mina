# 本地构建环境变量：所有路径均指向当前仓库目录内（配合 source 使用）
# 用法：source scripts/env.sh

_minadir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export ANDROID_HOME="${_minadir}/.android-sdk"
export ANDROID_SDK_ROOT="${ANDROID_HOME}"
export ANDROID_NDK_ROOT="${ANDROID_HOME}/ndk/30.0.16248370"
export ANDROID_USER_HOME="${_minadir}/.android-user"
export PATH="${HOME}/.cargo/bin:${ANDROID_HOME}/platform-tools:${ANDROID_HOME}/cmdline-tools/latest/bin:${PATH}"

#!/usr/bin/env bash
# 一次只构建一个候选；冻结后释放构建锁，设备验收期间允许下一轮编辑和编译。
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/env.sh
case ${1:-fast} in
    fast)
        cargo test --locked
        uv run --offline --no-project python -B -m unittest discover -s server
        exit ;;
    apk|device) ;;
    *) echo '用法: bash scripts/check.sh [fast|apk|device]' >&2; exit 2 ;;
esac

inputs() {
    # 同时覆盖已跟踪和新增源码；排除缓存、自动生成的 Kotlin、签名材料与本地配置。
    git ls-files -co --exclude-standard -z -- src android Cargo.toml Cargo.lock rust-toolchain.toml scripts/release-metadata.py |
        sort -zu | while IFS= read -r -d '' file; do
            if [[ -f $file ]]; then sha256sum -- "$file"; fi
        done | sha256sum | cut -d' ' -f1
}
mkdir -p .emulator-artifacts
exec 9>.emulator-artifacts/build.lock
flock -w 900 9
before=$(inputs)
android/gradlew -p android testReleaseUnitTest assembleRelease --console=plain 9>&-
run=$(mktemp -d .emulator-artifacts/candidate-XXXXXXXX)
apk=$(python3 scripts/release-metadata.py package android/app/build/outputs/apk/release/app-release.apk "$run/dist")
bash scripts/verify-apk.sh "$apk"
[[ $before == "$(inputs)" ]] || { echo '构建期间源码变化，丢弃本次结果，请重新打包。' >&2; exit 1; }
printf 'commit=%s\ninputs=%s\n' "$(git rev-parse HEAD)" "$before" > "$run/source.txt"
flock -u 9
echo "已冻结 $apk，可继续开发；打包和校验耗时 ${SECONDS}s"
sha256sum "$apk"
if [[ $1 == device ]]; then
    bash scripts/emulator.sh start
    uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python scripts/smoke.py "$apk"
fi

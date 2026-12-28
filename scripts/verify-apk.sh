#!/usr/bin/env bash
# 用法：scripts/verify-apk.sh <签名 APK>
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 "$root/scripts/release-metadata.py" verify "$@"

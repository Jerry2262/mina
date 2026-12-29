#!/usr/bin/env bash
# 生成/校验本地聊天验收用的测试 CA 与 127.0.0.1 服务器证书。
# 私钥只写入 .local/test-chat/（忽略目录）；公开 CA 证书同步到调试资源，供调试包信任。
set -euo pipefail
cd "$(dirname "$0")/../.."
source scripts/env.sh

usage() {
    cat <<'EOF'
用法: bash tests/device/setup_test_chat.sh [--force]

生成或校验 tests/device/chat.py 所用的本地 HTTPS 测试材料：

  .local/test-chat/ca.key       测试 CA 私钥（仅本地忽略目录，切勿提交）
  .local/test-chat/ca.pem       测试 CA 公开证书（同步到调试资源）
  .local/test-chat/server.key   HTTPS 服务器私钥（仅本地忽略目录，切勿提交）
  .local/test-chat/server.pem   服务器证书，SAN=IP:127.0.0.1
  android/app/src/debug/res/raw/mina_test_ca.pem
                                调试源集公开 CA 证书，发布包不包含
  android/app/src/debug/res/xml/network_security_config.xml
                                调试网络配置：默认禁明文，仅 127.0.0.1 保留 WebView 明文并信任上述测试 CA

已有完整本地材料时只校验并同步公开 CA，不重新生成；--force 强制重新生成
（会更新仓库中的公开测试 CA 证书，私钥仍只在本地忽略目录）。

聊天设备验收：
  bash scripts/check.sh chat

测试材料可用 MINA_TEST_CHAT 指定目录（默认 .local/test-chat）。
EOF
}

force=
case ${1:-} in
    -h|--help)
        (( $# == 1 )) || { usage >&2; exit 2; }
        usage
        exit 0 ;;
    --force)
        (( $# == 1 )) || { usage >&2; exit 2; }
        force=1 ;;
    '')
        (( $# == 0 )) || { usage >&2; exit 2; } ;;
    *)
        usage >&2
        exit 2 ;;
esac

command -v openssl >/dev/null || { echo '缺少 openssl，无法生成测试 CA。' >&2; exit 1; }

chat_dir=$MINA_TEST_CHAT
raw=android/app/src/debug/res/raw/mina_test_ca.pem
config=android/app/src/debug/res/xml/network_security_config.xml
[[ -f $config ]] || { echo "缺少调试网络配置：$config（请先恢复该文件）。" >&2; exit 1; }

verify_materials() {
    openssl verify -CAfile "$chat_dir/ca.pem" "$chat_dir/server.pem" >/dev/null 2>&1 || {
        echo "测试 CA 与服务器证书不匹配或已损坏：$chat_dir" >&2
        return 1
    }
    openssl x509 -in "$chat_dir/server.pem" -noout -ext subjectAltName 2>/dev/null |
        grep -q 'IP Address:127\.0\.0\.1' || {
        echo "服务器证书 SAN 缺少 127.0.0.1：$chat_dir/server.pem" >&2
        return 1
    }
}

complete() {
    [[ -f $chat_dir/ca.key && -f $chat_dir/ca.pem &&
       -f $chat_dir/server.key && -f $chat_dir/server.pem ]]
}

mkdir -p "$chat_dir"
chmod 700 "$chat_dir"

if [[ -z $force ]] && complete; then
    verify_materials
    chmod 600 "$chat_dir/ca.key" "$chat_dir/server.key"
    chmod 644 "$chat_dir/ca.pem" "$chat_dir/server.pem"
    mkdir -p "$(dirname "$raw")"
    chmod 755 "$(dirname "$raw")"
    install -m 644 "$chat_dir/ca.pem" "$raw"
    echo "测试材料已存在并通过校验；公开 CA 已同步到 $raw（私钥仍在 $chat_dir，未输出内容）。"
    echo "需要重新生成时运行：bash tests/device/setup_test_chat.sh --force"
    exit 0
fi

umask 077
mkdir -p "$(dirname "$raw")"
chmod 755 "$(dirname "$raw")"
tmp=$(mktemp -d "$chat_dir/.gen.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# 测试 CA：自签、仅用于本地 127.0.0.1 假服务信任验证。
openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
    -subj '/CN=Mina Local Test CA' \
    -addext 'basicConstraints=critical,CA:TRUE,pathlen:0' \
    -addext 'keyUsage=critical,keyCertSign,cRLSign' \
    -addext 'subjectKeyIdentifier=hash' \
    -keyout "$tmp/ca.key" -out "$tmp/ca.pem" >/dev/null 2>&1

# 服务器证书：SAN 仅含 127.0.0.1，供 adb reverse 后的本地端口使用。
openssl req -new -newkey rsa:2048 -nodes -sha256 \
    -subj '/CN=127.0.0.1' \
    -keyout "$tmp/server.key" -out "$tmp/server.csr" >/dev/null 2>&1
openssl x509 -req -in "$tmp/server.csr" -CA "$tmp/ca.pem" -CAkey "$tmp/ca.key" \
    -CAcreateserial -out "$tmp/server.pem" -days 825 -sha256 \
    -extfile <(printf '%s\n' \
        'basicConstraints=critical,CA:FALSE' \
        'keyUsage=critical,digitalSignature,keyEncipherment' \
        'extendedKeyUsage=serverAuth' \
        'subjectAltName=IP:127.0.0.1') >/dev/null 2>&1

install -m 600 "$tmp/ca.key" "$chat_dir/ca.key"
install -m 644 "$tmp/ca.pem" "$chat_dir/ca.pem"
install -m 600 "$tmp/server.key" "$chat_dir/server.key"
install -m 644 "$tmp/server.pem" "$chat_dir/server.pem"
install -m 644 "$tmp/ca.pem" "$raw"
verify_materials

echo "已生成测试 CA 与 127.0.0.1 服务器证书。"
echo "公开 CA 证书：$raw（调试包信任；发布包不包含）"
echo "私钥与服务器证书：$chat_dir（本地忽略目录，未输出内容；请勿提交）"
echo "下一步：bash scripts/check.sh chat"

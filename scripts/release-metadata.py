"""发布版本、APK 校验及升级清单。只依赖 Python 3.11+ 标准库和项目的 Android 工具链。"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = "com.jerry.mina"
CERT = "9b23d580d15964c5a6358d8054aeeb04d7fbc8ba48169ae81d9e589201e33a39"
PERMISSIONS = {"android.permission.INTERNET", "android.permission.REQUEST_INSTALL_PACKAGES"}
EXPORTS = {
    "main", "start_app", "Java_dev_dioxus_main_WryActivity_create",
    "Java_com_jerry_mina_MainActivity_nativeInit", "Java_com_jerry_mina_MainActivity_nativeOnBack",
}


def require(ok, message):
    if not ok:
        raise SystemExit(f"FAIL: {message}")


def version_code(name):
    require(re.fullmatch(r"(0|[1-9][0-9]{0,5})(\.(0|[1-9][0-9]?)){2}", name),
            f"版本必须是 major.minor.patch，minor/patch 范围 0..99：{name}")
    major, minor, patch = map(int, name.split("."))
    code = major * 10_000 + minor * 100 + patch
    require(1 <= code <= 2_100_000_000, f"versionCode 越界：{code}")
    return code


def check_tag(tag, name, previous):
    require(tag == f"v{name}", f"Tag 必须为 v{name}，实际为 {tag}")
    for line in previous:
        old = line.strip()
        require(old.startswith("v") and version_code(name) > version_code(old[1:]),
                f"新版本 {tag} 必须高于已发布版本 {old}")


def check_manifest(badging, permissions, name, code):
    fields = dict(re.findall(r"(\w+)='([^']*)'", badging.splitlines()[0]))
    for key, value in {"name": PACKAGE, "versionName": name, "versionCode": str(code)}.items():
        require(fields.get(key) == value, f"{key} 期望 {value}，得到 {fields.get(key)}")
    for item in ("sdkVersion:'26'", "targetSdkVersion:'34'", "native-code: 'arm64-v8a'"):
        require(item in badging.splitlines(), f"缺少或不符合 {item}")
    require("launchable-activity: name='com.jerry.mina.MainActivity'" in badging, "缺少首页入口")
    require("uses-feature: name='android.hardware.screen.portrait'" in badging, "缺少竖屏声明")
    granted = set(re.findall(r"^uses-permission[^:]*: name='([^']+)'", permissions, re.M))
    granted.discard(f"{PACKAGE}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION")
    require(granted == PERMISSIONS,
            f"缺少权限 {sorted(PERMISSIONS - granted)}，未批准的权限 {sorted(granted - PERMISSIONS)}")


def run(*args):
    return subprocess.check_output(args, text=True)


def verify(apk, name, code):
    sdk = Path(os.environ.get("ANDROID_HOME", ROOT / ".local/env/android-sdk"))
    tools = sdk / "build-tools/35.0.0"
    ndk = Path(os.environ.get("ANDROID_NDK_HOME") or os.environ.get("ANDROID_NDK_ROOT")
               or sdk / "ndk/30.0.16248370")
    host = "darwin-x86_64" if sys.platform == "darwin" else "linux-x86_64"
    readelf = ndk / "toolchains/llvm/prebuilt" / host / "bin/llvm-readelf"
    for tool in (tools / "apksigner", tools / "aapt", readelf):
        require(tool.is_file() and os.access(tool, os.X_OK), f"缺少可执行工具：{tool}")
    certs = run(tools / "apksigner", "verify", "--print-certs", apk)
    fingerprints = re.findall(r"^Signer #\d+ certificate SHA-256 digest: (\w+)$", certs, re.M)
    require(fingerprints == [CERT], f"签名证书不匹配：{fingerprints}")
    check_manifest(run(tools / "aapt", "dump", "badging", apk),
                   run(tools / "aapt", "dump", "permissions", apk), name, code)
    with tempfile.TemporaryDirectory() as out, zipfile.ZipFile(apk) as archive:
        library = "lib/arm64-v8a/libmain.so"
        require(archive.namelist().count(library) == 1, f"缺少或重复的 {library}")
        symbols = run(readelf, "--dyn-syms", "--wide", archive.extract(library, out))
        defined = {row[7] for line in symbols.splitlines() if len(row := line.split()) >= 8
                   and row[3:6] == ["FUNC", "GLOBAL", "DEFAULT"] and row[6] != "UND"}
        require(EXPORTS <= defined, f"缺少导出符号 {sorted(EXPORTS - defined)}")
    print(f"OK: {PACKAGE} {name} ({code}) arm64-v8a，签名、权限、入口及 {len(EXPORTS)} 项导出通过")


def package(apk, out, name, code):
    out.mkdir(parents=True, exist_ok=False)
    target = out / f"mina-{name}.apk"
    shutil.copyfile(apk, target)
    size = target.stat().st_size
    require(0 < size <= 128 * 1024**2, "APK 大小不符合更新客户端限制")
    with target.open("rb") as src:
        digest = hashlib.file_digest(src, "sha256").hexdigest()
    metadata = {"versionName": name, "versionCode": code, "size": size, "sha256": digest}
    (out / "update.json").write_text(json.dumps(metadata) + "\n")
    (out / "SHA256SUMS").write_text(f"{digest}  {target.name}\n")
    print(target)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("version")
    commands.add_parser("check-tag", help="从标准输入逐行读取已发布版本").add_argument("tag")
    commands.add_parser("verify").add_argument("apk", type=Path)
    stage = commands.add_parser("package")
    stage.add_argument("apk", type=Path)
    stage.add_argument("out", type=Path)
    args = parser.parse_args()
    name = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    code = version_code(name)
    if args.action == "version":
        print(name, code)
    elif args.action == "check-tag":
        check_tag(args.tag, name, sys.stdin)
    elif args.action == "verify":
        verify(args.apk, name, code)
    elif args.action == "package":
        package(args.apk, args.out, name, code)


if __name__ == "__main__":
    main()

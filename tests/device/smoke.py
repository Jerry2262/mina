"""Exercise a frozen release APK on Mina's dedicated test AVD.

Run = host acceptance on a frozen release candidate: cold start
directly to the current role (role button + More menu), maintenance via More,
in-page export feedback, and system back navigation. No old home page or
2048/demo entry is allowed. The script never configures a model, sends chat or
starts an update check, so it makes no model-network request; this is a static
test boundary, not a measured request count.
"""

import argparse
import fcntl
import os
from pathlib import Path
import re
import ssl
import subprocess
import sys
import tempfile
import time
import traceback
import zipfile

from harness import PKG, Session, require, sha256
from host import installed_version, run_host

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
LOCK_TIMEOUT = 900
TEST_CA = ROOT / 'android/app/src/debug/res/raw/mina_test_ca.pem'


def sdk_tool(name):
    sdk = Path(os.environ.get('ANDROID_HOME') or ROOT / '.local/env/android-sdk')
    path = sdk / 'build-tools/35.0.0' / name
    require(path.is_file() and os.access(path, os.X_OK), f'缺少 Android 工具：{path}')
    return path


def apk_version(apk):
    """读取候选 APK 的包名、版本名与 versionCode（不依赖工作树版本元数据）。"""
    result = subprocess.run([str(sdk_tool('aapt')), 'dump', 'badging', str(apk)],
                            capture_output=True, text=True, timeout=60)
    require(result.returncode == 0, f'无法读取 APK 版本：{apk.name}')
    first = result.stdout.splitlines()[0] if result.stdout else ''
    fields = dict(re.findall(r"(\w+)='([^']*)'", first))
    version = fields.get('versionName')
    code = fields.get('versionCode')
    require(fields.get('name') == PKG, f'APK 包名不符：{fields.get("name")}')
    require(version and code and re.fullmatch(r'[0-9]+', code),
            f'APK 版本字段无效：{apk.name}')
    return version, int(code)


def test_ca_markers():
    """从调试测试 CA 证书提取内容与资源名标记，用于扫描发布包是否泄漏。"""
    require(TEST_CA.is_file(), f'缺少调试测试 CA 资源，无法验证发布包：{TEST_CA}')
    pem = TEST_CA.read_bytes()
    try:
        text = pem.decode('ascii')
        der = ssl.PEM_cert_to_DER_cert(text)
    except (UnicodeDecodeError, ssl.SSLError, ValueError):
        raise RuntimeError('调试测试 CA 无法解析，不能算作已验证发布包') from None
    body = ''.join(line.strip() for line in text.splitlines()
                   if line.strip() and not line.startswith('-----')).encode('ascii')
    content = [marker for marker in (pem, pem.strip(), body, der)
               if len(marker) > 32]
    names = [b'mina_test_ca', 'mina_test_ca'.encode('utf-16le'),
             'mina_test_ca'.encode('utf-16be')]
    return content, names


def assert_release_payload(apk):
    """发布候选不得携带调试测试 CA：文件名、资源表或证书内容均不允许泄漏。"""
    content_markers, name_markers = test_ca_markers()
    hits = []
    with zipfile.ZipFile(apk) as archive:
        for info in archive.infolist():
            name = info.filename
            if 'mina_test_ca' in name.casefold():
                hits.append(f'条目名 {name}')
                continue
            # 解压后再查：压缩资源、resources.arsc 中的资源名/UTF-16 字符串和
            # 证书的 PEM/DER/Base64 内容都能被发现；只匹配本仓库测试 CA，避免误报。
            data = archive.read(info)
            if any(marker in data for marker in content_markers):
                hits.append(f'条目内容含测试 CA 证书：{name}')
            elif any(marker in data for marker in name_markers):
                hits.append(f'条目内容含测试 CA 资源名：{name}')
    require(not hits, '发布候选泄漏调试测试 CA：' + '；'.join(sorted(set(hits))[:5]))


def smoke(apk, out, serial, avd, expected_version=None):
    started = time.monotonic()
    digest = sha256(apk)
    candidate_version = apk_version(apk)
    if expected_version is not None:
        require(candidate_version == expected_version,
                f'候选 APK 不是指定版本：{candidate_version[0]}/{candidate_version[1]}，'
                f'期望 {expected_version[0]}/{expected_version[1]}')
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    status = 'FAIL'
    failure = None
    details = {
        'candidateVersionName': candidate_version[0],
        'candidateVersionCode': candidate_version[1],
        'expectedVersion': list(expected_version) if expected_version else None,
        'modelRequests': 'not configured or sent by this script (static boundary; not network-measured)',
    }
    try:
        assert_release_payload(apk)
        session.prepare()
        version, code = installed_version(session)
        require((version, code) == candidate_version,
                f'已安装版本与候选 APK 不一致：已安装 {version}/{code}，'
                f'候选 {candidate_version[0]}/{candidate_version[1]}')
        details.update({'installedVersionName': version, 'installedVersionCode': code})
        run_host(session)
        session.collect_logs()
        session.verify_clean()
        status = 'PASS'
    except Exception as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
        if not (out / 'process.log').exists():
            try:
                session.collect_logs()
            except Exception as error:
                print(f'WARN 收集进程日志失败：{error}', file=sys.stderr)
        session.write_summary(status, failure, details)
    print(f'PASS {digest} 发布候选宿主验收（冷启、返回、维护、导出）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def parse_expected_version(value):
    match = re.fullmatch(r'([0-9]+\.[0-9]+\.[0-9]+)/([0-9]+)', value or '')
    require(match is not None, '--expected-version 格式应为 版本名/版本号，例如 0.1.7/107')
    return match.group(1), int(match.group(2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--expected-version', metavar='NAME/CODE',
                        help='可选：要求候选 APK 恰为该版本（本次发版由执行者传入 0.1.7/107）')
    args = parser.parse_args()
    expected_version = (parse_expected_version(args.expected_version)
                        if args.expected_version else None)
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）；'
            f'自动化验收目标不能是 {avd}/{serial}')
    require(args.apk.is_file(), f'APK 不存在：{args.apk}')
    configured = os.environ.get('MINA_ARTIFACTS')
    artifacts = Path(configured).expanduser() if configured else DEFAULT_ARTIFACTS
    if not artifacts.is_absolute():
        artifacts = ROOT / artifacts
    artifacts = artifacts.resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
    lock_dir = Path(os.environ.get('ANDROID_AVD_HOME') or artifacts)
    lock_dir.mkdir(parents=True, exist_ok=True)
    with (lock_dir / f'{serial}.lock').open('a') as lock:
        deadline = time.monotonic() + LOCK_TIMEOUT
        while True:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f'等待模拟器锁超时：{lock.name}')
                time.sleep(1)
        out = Path(tempfile.mkdtemp(prefix='smoke-', dir=artifacts))
        smoke(args.apk, out, serial, avd, expected_version=expected_version)


if __name__ == '__main__':
    main()

"""覆盖验证：已发布旧 APK → 新候选 APK（支持同版本回归与真实升级）。

仅用于专用自动化 AVD（需要 adb root 读取发布包私有文件）。脚本从两个 APK 读取版本，
验证同签名覆盖安装（不卸载、不清数据）保留旧 2048 存档与诊断文件、对话主界面经“更多”
可达设置/更新与诊断且无 2048/演示/旧首页、聊天配置为未配置、安装后的版本与 APK 哈希匹配，并复用发布包
的测试 CA 排除检查。本地验收不等于公开发布。

用法：
  uv run --no-project --python 3.12 --with uiautomator2==3.15.4 \
      python tests/device/overwrite_check.py <已发布旧 APK> <新候选 APK>
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import traceback

import uiautomator2 as u2

from harness import (PKG, assert_chat_root, find_text_node, open_more_menu,
                     close_more_menu, require, sha256, until)
from smoke import assert_release_payload

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
APP_DIR = f'/data/user/0/{PKG}'
OLD_SAVE_PATH = f'{APP_DIR}/files/mina_save_v1.json'
EVENTS_PATH = f'{APP_DIR}/no_backup/events.json'
CHAT_SETTINGS_PATH = f'{APP_DIR}/no_backup/chat/settings.bin'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')
LOCK_TIMEOUT = 900


class Adb:
    def __init__(self, serial):
        self.serial = serial

    def run(self, *args, timeout=120, check=True, input_bytes=None):
        result = subprocess.run(['adb', '-s', self.serial, *args],
                                input=input_bytes, capture_output=True, timeout=timeout)
        if check:
            detail = b'\n'.join(part.strip() for part in (result.stderr, result.stdout)
                                if part and part.strip()).decode('utf-8', errors='replace')
            require(result.returncode == 0, f'adb {args[0]} 失败：{detail}')
        return result

    def text(self, *args, timeout=120, check=True, input_bytes=None):
        return self.run(*args, timeout=timeout, check=check,
                        input_bytes=input_bytes).stdout.decode('utf-8', errors='replace').strip()


def root_file(adb, path):
    result = adb.run('shell', f'test -e {path} && echo exists || echo missing')
    if result.stdout.decode().strip() == 'missing':
        return None
    return adb.run('shell', f'cat {path}').stdout


def parse_events(data):
    try:
        value = json.loads(data.decode('utf-8'))
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise RuntimeError('诊断事件文件不是合法 JSON')
    require(isinstance(value, list), '诊断事件文件不是事件数组')
    return value


def apk_version(apk):
    sdk = Path(os.environ.get('ANDROID_HOME', ROOT / '.local/env/android-sdk'))
    aapt = sdk / 'build-tools/35.0.0/aapt'
    require(aapt.is_file() and os.access(aapt, os.X_OK), f'缺少 aapt：{aapt}')
    result = subprocess.run([str(aapt), 'dump', 'badging', str(apk)],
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


def dismiss_system_ui_anr(device):
    hierarchy = device.dump_hierarchy()
    if not any(marker in hierarchy for marker in
               ("System UI isn't responding", 'System UI 无响应', 'System UI 没有响应')):
        return False
    for label in ('Wait', '等待'):
        button = device(text=label, packageName='android')
        if button.exists:
            button.click()
            time.sleep(1)
            return True
    return False


def wait_root(device, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        dismiss_system_ui_anr(device)
        if device(text='更多', packageName=PKG).exists:
            return
        time.sleep(0.5)
    raise TimeoutError('新包对话主界面未渲染（更多入口缺失）')


def execute(old_apk, new_apk, out, serial, avd):
    started = time.monotonic()
    adb = Adb(serial)
    old_digest = sha256(old_apk)
    new_digest = sha256(new_apk)
    (out / 'apk.sha256').write_text(
        f'{old_digest}  old:{old_apk.name}\n{new_digest}  new:{new_apk.name}\n')
    status = 'FAIL'
    failure = None
    device = None
    report = {'status': 'FAIL', 'oldApk': str(old_apk), 'newApk': str(new_apk),
              'oldSha256': old_digest, 'newSha256': new_digest,
              'note': '覆盖验证，非公开发布'}
    try:
        assert_release_payload(new_apk)
        old_version, old_code = apk_version(old_apk)
        new_version, new_code = apk_version(new_apk)
        require(new_code >= old_code,
                f'新包 versionCode {new_code} 低于旧包 {old_code}')
        upgrade_kind = 'upgrade' if new_code > old_code else 'same-version'
        report.update({
            'oldVersionName': old_version, 'oldVersionCode': old_code,
            'newVersionName': new_version, 'newVersionCode': new_code,
            'upgradeKind': upgrade_kind,
            'testCaAbsent': True,
            'note': '本地覆盖升级验证，非公开发布'
                    if upgrade_kind == 'upgrade' else '同版本覆盖验证，不是公开发布',
        })
        print(f'{serial} 覆盖验证（{old_version}/{old_code} → {new_version}/{new_code}）：'
              f'old={old_digest} new={new_digest} 证据目录：{out}', flush=True)
        require(adb.text('shell', 'getprop', 'ro.boot.qemu.avd_name') == avd,
                '拒绝操作非指定测试 AVD')
        adb.run('root', timeout=30, check=False)
        time.sleep(2)
        require(adb.text('shell', 'id').startswith('uid=0'),
                '专用自动化 AVD 不允许 adb root，无法读取私有存档；升级保留未验证')
        adb.run('shell', 'getprop', 'ro.boot.qemu.avd_name')

        # 干净的已发布旧包。
        adb.run('uninstall', PKG, timeout=60, check=False)
        installed = adb.text('install', str(old_apk), timeout=180)
        require('Success' in installed, f'安装旧包 {old_version}/{old_code} 失败')
        adb.text('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity', timeout=60)
        until(lambda: adb.text('shell', 'pidof', '-s', PKG), '旧包未启动', 25)
        old_dump = adb.text('shell', 'dumpsys', 'package', PKG)
        require(f'versionName={old_version}' in old_dump
                and f'versionCode={old_code}' in old_dump,
                f'旧包安装后版本不是 {old_version}/{old_code}')
        time.sleep(2)

        # 写入合法旧 2048 存档（设计允许由测试写入），并记录诊断文件现状。
        adb.text('shell', 'mkdir', '-p', f'{APP_DIR}/files')
        uid = adb.text('shell', 'stat', '-c', '%u', APP_DIR)
        require(re.fullmatch(r'\d+', uid), '无法读取应用 uid')
        adb.run('shell', f'cat > {OLD_SAVE_PATH}', input_bytes=OLD_SAVE)
        adb.text('shell', 'chown', f'{uid}:{uid}', OLD_SAVE_PATH)
        adb.text('shell', 'chmod', '600', OLD_SAVE_PATH)
        save_before = root_file(adb, OLD_SAVE_PATH)
        require(save_before == OLD_SAVE, '播种旧 2048 存档失败')
        events_before = root_file(adb, EVENTS_PATH)
        require(events_before is not None, '旧包未生成诊断文件')
        before_events = parse_events(events_before)
        (out / 'old-save-before.json').write_bytes(save_before)
        (out / 'events-before.json').write_bytes(events_before)
        adb.text('shell', 'am', 'force-stop', PKG)

        # 同签名覆盖安装（不卸载、不清数据）。
        installed = adb.text('install', '-r', str(new_apk), timeout=180)
        require('Success' in installed, '同签名覆盖安装新候选失败（检查签名是否同源）')
        require('INSTALL_FAILED' not in installed, '覆盖安装失败')

        adb.text('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity', timeout=60)
        device = u2.connect(serial)
        wait_root(device)
        assert_chat_root(device)
        (out / 'root.xml').write_text(device.dump_hierarchy())
        device.screenshot(str(out / 'root.png'))
        find_text_node(device, ('尚未连接模型',), timeout=10, exact=False)
        find_text_node(device, ('去设置',), timeout=10)
        (out / 'chat-unconfigured.xml').write_text(device.dump_hierarchy())
        settings, maintenance = open_more_menu(device)
        require(settings.get('enabled') != 'false', '升级后“设置”菜单项不可用')
        close_more_menu(device)

        save_after = root_file(adb, OLD_SAVE_PATH)
        require(save_after is not None, '覆盖后旧 2048 存档丢失')
        require(save_after == save_before, '覆盖后旧 2048 存档内容变化')
        events_after = root_file(adb, EVENTS_PATH)
        require(events_after is not None, '覆盖后诊断文件被删除')
        after_events = parse_events(events_after)
        require(all(event in after_events for event in before_events),
                '覆盖后诊断文件丢失了旧事件')
        require(any(event.get('event') == 'start' for event in after_events),
                '覆盖后诊断文件缺少新进程启动事件')
        (out / 'old-save-after.json').write_bytes(save_after)
        (out / 'events-after.json').write_bytes(events_after)

        settings_check = adb.text(
            'shell', f'test -e {CHAT_SETTINGS_PATH} && echo present || echo absent')
        require(settings_check == 'absent', '覆盖后不应存在聊天设置（旧版无聊天配置）')

        package_dump = adb.text('shell', 'dumpsys', 'package', PKG)
        require(f'versionName={new_version}' in package_dump,
                f'覆盖后版本名不是 {new_version}')
        require(f'versionCode={new_code}' in package_dump,
                f'覆盖后 versionCode 不是 {new_code}')
        pm_path = adb.text('shell', 'pm', 'path', PKG).splitlines()[0]
        apk_path = pm_path.split(':', 1)[1]
        installed_hash = adb.text('shell', 'sha256sum', apk_path).split()[0]
        require(installed_hash == new_digest, '已安装 APK 与待测新候选不是同一份')


        report.update({
            'status': 'PASS',
            'avd': avd,
            'oldSaveSha256': hashlib.sha256(save_before).hexdigest(),
            'oldSaveUnchanged': True,
            'chatSettingsPresent': False,
            'installedVersionName': new_version,
            'installedVersionCode': new_code,
            'installedBaseApkSha256': installed_hash,
            'sameSignatureInstallR': True,
            'eventsBefore': [event.get('event') for event in before_events],
            'eventsAfter': [event.get('event') for event in after_events],
            'rootHasMoreMenuSettingsAndMaintenanceNoDemo': True,
            'elapsedSeconds': round(time.monotonic() - started, 1),
        })
        status = 'PASS'
        kind = '升级' if upgrade_kind == 'upgrade' else '同版本覆盖'
        print(f'PASS 覆盖{kind}：旧 {old_version}/{old_code} → 新 {new_version}/{new_code} '
              f'同签名，旧 2048 存档与诊断文件保留，对话主界面更多菜单含设置/更新与诊断且无 2048/演示，'
              '聊天配置未配置，测试 CA 未泄漏', flush=True)
    except Exception as exc:
        failure = exc
        (out / 'failure.txt').write_text(traceback.format_exc())
        if device is not None:
            try:
                (out / 'failure.xml').write_text(device.dump_hierarchy())
                device.screenshot(str(out / 'failure.jpg'))
            except Exception:
                pass
        raise
    finally:
        report['error'] = str(failure) if failure is not None else None
        (out / 'report.json').write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + '\n')
        adb.run('unroot', timeout=30, check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('old_apk', type=Path)
    parser.add_argument('new_apk', type=Path)
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）')
    require(args.old_apk.is_file(), f'旧 APK 不存在：{args.old_apk}')
    require(args.new_apk.is_file(), f'新 APK 不存在：{args.new_apk}')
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
        out = Path(tempfile.mkdtemp(prefix='overwrite-', dir=artifacts))
        execute(args.old_apk, args.new_apk, out, serial, avd)


if __name__ == '__main__':
    main()

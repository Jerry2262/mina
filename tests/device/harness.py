"""Shared ADB/UIAutomator harness for Mina device acceptance.

Scenario logic lives in host.py and demo_2048.py; both drive the Session
created by tests/device/smoke.py.
"""

import hashlib
import json
import re
import subprocess
import sys
import time

import uiautomator2 as u2

PKG = 'com.jerry.mina'
HOME_TEXT = 'mina'
CRASH_PATTERN = r'FATAL EXCEPTION|Fatal signal|FORTIFY:|panicked at|UnsatisfiedLinkError'


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha256(apk):
    with apk.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def until(read, reason, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.15)
    raise TimeoutError(reason)


def node_bounds(node):
    x0, y0, x1, y1 = map(int, re.findall(r'\d+', node.get('bounds') or ''))
    return x0, y0, x1, y1


def node_center(node):
    x0, y0, x1, y1 = node_bounds(node)
    return (x0 + x1) // 2, (y0 + y1) // 2


class Session:
    def __init__(self, apk, out, digest, serial, avd):
        self.apk = apk
        self.out = out
        self.digest = digest
        self.serial = serial
        self.avd = avd
        self.started = time.monotonic()
        self.pids = []
        self.since = None
        self.started_ms = None
        self.device = None
        self.logs = ''

    def adb(self, *args, timeout=60, check=True):
        result = subprocess.run(['adb', '-s', self.serial, *args],
                                capture_output=True, timeout=timeout, text=True,
                                errors='replace')
        if check:
            require(result.returncode == 0,
                    f'adb {args[0]} failed: {result.stderr or result.stdout}')
        return result.stdout.strip()

    def prepare(self):
        require(self.adb('shell', 'getprop', 'ro.boot.qemu.avd_name') == self.avd,
                '拒绝写入非指定测试 AVD')
        require('arm64-v8a' in self.adb('shell', 'getprop', 'ro.product.cpu.abilist').split(','),
                '设备缺少 ARM64 支持')
        self.device = u2.connect(self.serial)
        require('Success' in self.adb('install', '-r', str(self.apk)),
                '覆盖安装失败（可能签名不同；脚本不自动卸载）')
        self.since = self.adb('shell', 'date', '+%s') + '.000'
        self.started_ms = int(self.adb('shell', 'date', '+%s')) * 1000

    def launch(self):
        """冷启动到首页，并记录本次进程 ID。"""
        self.adb('shell', 'am', 'force-stop', PKG)
        self.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
        self.pids.append(self.adb('shell', 'pidof', '-s', PKG))
        require(self.device(text=HOME_TEXT, packageName=PKG).wait(timeout=25), '首页未渲染')

    def collect_logs(self):
        logs = '\n'.join(self.adb('logcat', '-d', '-T', self.since, '--pid=' + pid)
                         for pid in dict.fromkeys(self.pids))
        self.logs = logs
        (self.out / 'process.log').write_text(logs)

    def verify_clean(self):
        require(not re.search(CRASH_PATTERN, self.logs),
                '测试进程出现异常，检查 process.log')
        require(self.digest == sha256(self.apk), '执行期间 APK 已被替换')

    def capture_failure(self):
        if self.device is None:
            return
        try:
            self.device.screenshot(str(self.out / 'failure.jpg'))
        except Exception as error:
            print(f'WARN 采集 failure.jpg 失败：{error}', file=sys.stderr)
        try:
            (self.out / 'failure.xml').write_text(self.device.dump_hierarchy())
        except Exception as error:
            print(f'WARN 采集 failure.xml 失败：{error}', file=sys.stderr)

    def write_summary(self, status, failure, host_only, demo):
        summary = {
            'status': status,
            'mode': 'host-only' if host_only else 'full',
            'demo': demo,
            'serial': self.serial,
            'avd': self.avd,
            'apk': str(self.apk),
            'sha256': self.digest,
            'pids': self.pids,
            'elapsedSeconds': round(time.monotonic() - self.started, 1),
        }
        if failure is not None:
            summary['error'] = str(failure)
        try:
            (self.out / 'summary.json').write_text(
                json.dumps(summary, ensure_ascii=False, indent=2) + '\n')
        except Exception as error:
            print(f'WARN 写入 summary.json 失败：{error}', file=sys.stderr)

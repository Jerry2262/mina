"""Exercise a frozen APK via the public UI on Mina's dedicated test AVD."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

import uiautomator2 as u2

ROOT = Path(__file__).resolve().parents[1]
PKG = 'com.jerry.mina'
SERIAL = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
BOARD = '棋盘（0 为空）：'


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def adb(*args):
    result = subprocess.run(['adb', '-s', SERIAL, *args], capture_output=True,
                            timeout=60, text=True, errors='replace')
    require(result.returncode == 0, f'adb {args[0]} failed: {result.stderr or result.stdout}')
    return result.stdout.strip()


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


def board(device):
    tree = ET.fromstring(device.dump_hierarchy())
    items = {n.get('text') or n.get('content-desc'): n.get('bounds')
             for n in tree.iter('node') if n.get('package') == PKG}
    label = next((s for s in items if s and s.startswith(BOARD)), None)
    if not label:
        return None
    values = tuple(map(int, re.findall(r'\d+', label.removeprefix(BOARD))))
    scores = [next((int(s.split('：')[1]) for s in items if s and s.startswith(key)), None)
              for key in ('分数：', '最高分：')]
    if len(values) != 16 or None in scores:
        return None
    bounds = tuple(map(int, re.findall(r'\d+', items[label])))
    return (values, *scores), bounds


def open_game(device, pids):
    adb('shell', 'am', 'force-stop', PKG)
    adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
    pids.append(adb('shell', 'pidof', '-s', PKG))
    require(device(text='mina', packageName=PKG).wait(timeout=25), '首页未渲染')
    device(text='2048', packageName=PKG).click(timeout=5)
    return until(lambda: board(device), '未进入棋盘')


def play(device, state, bounds):
    # 从实际控件边界计算手势；是否应移动只看空隙和相邻值，不模拟随机生成。
    x0, y0, x1, y1 = bounds
    x, y = (x0 + x1) // 2, (y0 + y1) // 2
    r = min(x1 - x0, y1 - y0) // 4
    if device(textStartsWith='游戏结束').exists:
        device(text='重新开始').click()
        state, _ = until(lambda: (b := board(device)) and b[0][1] == 0 and b, '无法重开')
    moved = 0
    for dx, dy in [(-1, 0), (0, -1), (1, 0), (0, 1)]:
        cells, score, best = state
        changes = any(v and 0 <= i % 4 + dx < 4 and 0 <= i // 4 + dy < 4 and
                      cells[i + dx + 4 * dy] in (0, v) for i, v in enumerate(cells))
        device.swipe(x - dx * r, y - dy * r, x + dx * r, y + dy * r, 0.25)
        if changes:
            fresh, _ = until(lambda: (b := board(device)) and b[0][0] != cells and b,
                             '有效滑动后棋盘未更新', 6)
            require(sum(fresh[0]) - sum(cells) in (2, 4), '滑动后新块数值错误')
            require(fresh[1] >= score and fresh[2] == max(best, fresh[1]), '分数异常')
            state = fresh
            moved += 1
    require(moved, '未观察到任何有效移动')
    return state


def send_local_report(device):
    # Use a fresh credential and an ephemeral loopback port. Never send to a preconfigured server.
    sys.path.insert(0, str(ROOT / 'server'))
    from receiver import make_server
    token = secrets.token_hex(24)
    with tempfile.TemporaryDirectory() as tmp, make_server(Path(tmp), token, port=0) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        port = adb('reverse', 'tcp:0', f'tcp:{server.server_port}')
        require(port.isdigit(), 'adb reverse 未返回端口')
        url = f'http://127.0.0.1:{port}/reports'
        try:
            device(text='设置接收服务器').click(timeout=5)
            fields = device(className='android.widget.EditText')
            require(fields.wait(timeout=5) and not device(text='清除配置').exists,
                    '只在没有已有接收端配置的测试 AVD 上联调')
            fields[0].set_text(url)
            fields[1].set_text(token)
            device(text='保存').click()
            device(text='预览诊断报告').click(timeout=5)
            text = device(resourceId='android:id/message', textContains=url).get_text(timeout=5)
            preview = json.loads(text[text.index('{'):])
            require(not list(Path(tmp).iterdir()) and token not in text, '确认前已有上传或令牌泄漏')
            device(text='确认发送').click()
            receipt = device(textStartsWith='报告编号：').get_text(timeout=12)
            ident = receipt.removeprefix('报告编号：')
            require(re.fullmatch('[0-9a-f]{24}', ident), '回执编号无效')
            require(json.loads((Path(tmp) / f'{ident}.json').read_text()) == preview, '预览与接收内容不符')
            require({'start', 'game_open', 'maintenance_open'} <= {e['event'] for e in preview['events']},
                    '缺少关键操作的日志')
            device(text='知道了').click()
            device(text='设置接收服务器').click()
            device(text='清除配置').click()
            print('PASS 手动确认、预览一致、接收端编号、清除测试配置')
        finally:
            adb('reverse', '--remove', f'tcp:{port}')
            server.shutdown()


def smoke(apk, reports, out):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{SERIAL} APK sha256={digest} 证据目录：{out}', flush=True)
    require(adb('shell', 'getprop', 'ro.boot.qemu.avd_name') == os.environ.get('MINA_AVD', 'mina_api34'),
            '拒绝写入非指定测试 AVD')
    require('arm64-v8a' in adb('shell', 'getprop', 'ro.product.cpu.abilist').split(','), '设备缺少 ARM64 支持')
    device = u2.connect(SERIAL)
    require('Success' in adb('install', '-r', str(apk)), '覆盖安装失败')
    since = adb('shell', 'date', '+%s') + '.000'
    pids = []
    try:
        state, bounds = open_game(device, pids)
        saved = play(device, state, bounds)
        restored, _ = open_game(device, pids)
        require(pids[0] != pids[1] and saved == restored, '杀进程恢复后棋盘、分数或最高分不一致')
        print('PASS 冷启、滑动、杀进程恢复棋盘与分数')
        device.press('back')
        device(text='更新与诊断', packageName=PKG).click(timeout=6)
        require(device(text='检查更新').wait(timeout=5), '缺少应用内更新入口')
        device(text='预览诊断报告').click(timeout=5)
        require(device(text='预览诊断记录').wait(timeout=5), '诊断预览未打开')
        device(text='取消').click()
        if reports:
            send_local_report(device)
        device.press('back')
        require(device(text='mina', packageName=PKG).wait(timeout=6), '系统返回未回到首页')
        device.press('back')
        until(lambda: device.app_current()['package'] != PKG, '首页返回未退出')
        # 返回到桌面还不是成功：之前 finish 后在模拟器的 EGL 析构阶段曾触发 SIGABRT。
        adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
        require(device(text='mina', packageName=PKG).wait(timeout=10), '从桌面返回后未显示首页')
        require(adb('shell', 'pidof', '-s', PKG) == pids[-1], '首页返回时进程意外退出')
        print('PASS 系统返回、更新入口、诊断预览')
    except Exception:
        if device.app_current()['package'] == PKG:
            device.screenshot(str(out / 'failure.jpg'))
            (out / 'failure.xml').write_text(device.dump_hierarchy())
        raise
    finally:
        logs = '\n'.join(adb('logcat', '-d', '-T', since, '--pid=' + pid) for pid in pids)
        (out / 'process.log').write_text(logs)
    require(not re.search('FATAL EXCEPTION|Fatal signal|FORTIFY:|panicked at|UnsatisfiedLinkError', logs),
            '测试进程出现异常，检查 process.log')
    require(digest == sha256(apk), '执行期间 APK 已被替换')
    print(f'PASS {digest} 设备验收耗时 {time.monotonic() - started:.1f}s')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--reports', action='store_true', help='使用临时本地服务实测诊断回传')
    args = parser.parse_args()
    require(re.fullmatch(r'emulator-\d+', SERIAL), '只接受 Android 模拟器序列号')
    artifacts = ROOT / '.emulator-artifacts'
    artifacts.mkdir(exist_ok=True)
    lock_dir = Path(os.environ.get('ANDROID_AVD_HOME', artifacts))
    with (lock_dir / f'{SERIAL}.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        smoke(args.apk, args.reports, Path(tempfile.mkdtemp(prefix='smoke-', dir=artifacts)))

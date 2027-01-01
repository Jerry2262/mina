"""Shared ADB/UIAutomator harness for Mina device acceptance.

Scenario logic lives in host.py (release host acceptance) and chat.py (debug
package + local HTTPS fake service chat acceptance); both drive the Session
created by tests/device/smoke.py or tests/device/chat.py.
"""

import hashlib
import json
import re
import shlex
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

import uiautomator2 as u2

PKG = 'com.jerry.mina'
WORDMARK_LABEL = 'mina'
MORE_LABEL = '更多'
MENU_LABEL = '更多菜单'
BACK_TO_CHAT_LABEL = '返回对话'
SETTINGS_LABEL = '设置'
CRASH_PATTERN = r'FATAL EXCEPTION|Fatal signal|FORTIFY:|panicked at|UnsatisfiedLinkError'
DEMO_MARKERS = ('2048', '演示', 'demo')
MAINTENANCE_LABEL = '更新与诊断'
# 旧首页/旧返回入口不得再出现；用于确认 #13 改版没有残留。
OLD_HOME_MARKERS = ('个人生活伴侣', '返回首页', '和 mina 说说话')


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha256(apk):
    with apk.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def until(read, reason, timeout=15, interval=0.15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(interval)
    raise TimeoutError(reason)


def node_bounds(node):
    x0, y0, x1, y1 = map(int, re.findall(r'\d+', node.get('bounds') or ''))
    return x0, y0, x1, y1


def node_center(node):
    x0, y0, x1, y1 = node_bounds(node)
    return (x0 + x1) // 2, (y0 + y1) // 2


def pkg_nodes(device):
    tree = ET.fromstring(device.dump_hierarchy())
    return [node for node in tree.iter('node') if node.get('package') == PKG]


def ui_texts(device):
    texts = set()
    for node in pkg_nodes(device):
        for attribute in ('text', 'content-desc'):
            value = (node.get(attribute) or '').strip()
            if value:
                texts.add(value)
    return texts


def find_text_node(device, labels, timeout=10, exact=True):
    """按 labels 的先后优先级查找应用内文本或无障碍描述节点。"""
    labels = tuple(labels)
    deadline = time.monotonic() + timeout
    while True:
        nodes = pkg_nodes(device)
        for label in labels:
            for node in nodes:
                for attribute in ('text', 'content-desc'):
                    value = (node.get(attribute) or '').strip()
                    matched = (value == label) if exact else (label in value)
                    if matched:
                        return node
        if time.monotonic() >= deadline:
            raise TimeoutError(f'未找到界面文本：{"、".join(labels)}')
        time.sleep(0.15)


def assert_no_demo_entry(device, context='对话主界面'):
    found = sorted(text for text in ui_texts(device)
                   if any(marker in text.casefold() for marker in DEMO_MARKERS))
    require(not found,
            f'{context}仍有 2048/演示入口或文案：{"、".join(found)}；本版不应保留演示')


def assert_touch_target(device, node, label, dp=48):
    density = (device.info or {}).get('displayDensity') or 420
    x0, y0, x1, y1 = node_bounds(node)
    minimum = dp * density / 160
    require(x1 - x0 >= minimum and y1 - y0 >= minimum,
            f'“{label}”触控目标不足 {dp}dp：{x1 - x0}x{y1 - y0}px，'
            f'要求至少 {minimum:.0f}px（{density}dpi）')


def chat_header(device):
    nodes = pkg_nodes(device)
    for pattern in (r'当前角色：.+，切换角色', WORDMARK_LABEL):
        for node in nodes:
            if any(re.fullmatch(pattern, node.get(k, '').strip()) for k in ('text', 'content-desc')):
                return [node]  # XML 叶节点自身的布尔值为假


def wait_chat_root(device, timeout=20):
    """当前角色（旧版为 mina 词标）+ 更多；无旧首页/演示残留。"""
    wordmark, = until(lambda: chat_header(device), '未找到对话页顶栏', timeout)
    more = find_text_node(device, (MORE_LABEL,), timeout=timeout)
    assert_no_demo_entry(device, '对话主界面')
    stale = sorted(set(OLD_HOME_MARKERS) & ui_texts(device))
    require(not stale, f'对话主界面仍含旧首页元素：{"、".join(stale)}')
    assert_touch_target(device, more, MORE_LABEL)
    return wordmark, more


def assert_chat_root(device, timeout=20):
    wait_chat_root(device, timeout=timeout)


def open_more_menu(device, timeout=10):
    _, more = wait_chat_root(device, timeout=timeout)
    device.click(*node_center(more))
    maintenance = find_text_node(device, (MAINTENANCE_LABEL,), timeout=timeout)
    settings, = until(lambda: [n for n in pkg_nodes(device)
                               if any(re.fullmatch(r'设置(?:\s*，.*)?', n.get(k, '').strip())
                                      for k in ('text', 'content-desc'))
                               and node_center(n)[1] < node_center(maintenance)[1]][:1],
                      '更多菜单缺少设置', timeout)
    require(node_center(settings)[1] < node_center(maintenance)[1],
            '“更多”菜单项顺序应为“设置”在“更新与诊断”之前')
    return settings, maintenance


def close_more_menu(device, timeout=10):
    device.press('back')
    until(lambda: not any((node.get('text') or '').strip() in
                          (SETTINGS_LABEL, MAINTENANCE_LABEL)
                          for node in pkg_nodes(device)),
          '“更多”菜单未关闭', timeout)
    require(device.app_current().get('package') == PKG,
            '关闭“更多”菜单时不应离开应用')


def open_maintenance_from_menu(device, timeout=10):
    _, maintenance = open_more_menu(device, timeout=timeout)
    require(maintenance.get('enabled') != 'false',
            '“更新与诊断”菜单项应始终可用')
    device.click(*node_center(maintenance))
    find_text_node(device, ('检查更新',), timeout=timeout)
    require(device.app_current().get('package') == PKG,
            '未能进入原生维护页')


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
            detail = '\n'.join(part.strip() for part in (result.stderr, result.stdout)
                               if part and part.strip())
            require(result.returncode == 0,
                    f'adb {args[0]} failed: {detail}')
        return result.stdout.strip()

    def prepare(self, uninstall=False):
        require(self.adb('shell', 'getprop', 'ro.boot.qemu.avd_name') == self.avd,
                '拒绝写入非指定测试 AVD')
        require('arm64-v8a' in self.adb('shell', 'getprop', 'ro.product.cpu.abilist').split(','),
                '设备缺少 ARM64 支持')
        last_error = None
        for attempt in range(3):
            try:
                self.device = u2.connect(self.serial)
                break
            except Exception as error:
                last_error = error
                if attempt == 2:
                    raise RuntimeError(
                        f'UIAutomator2 服务初始化失败（重试 3 次）：{last_error}') from None
                time.sleep(5)
        if uninstall:
            # 仅用于专用自动化 AVD：调试包与 release 包签名不同，切换前显式卸载以拿到干净状态。
            self.adb('uninstall', PKG, timeout=60, check=False)
        try:
            installed = self.adb('install', '-r', str(self.apk), timeout=120)
            require('Success' in installed, '覆盖安装失败')
        except RuntimeError as error:
            if not any(marker in str(error) for marker in
                       ('INSTALL_FAILED_UPDATE_INCOMPATIBLE', 'signatures do not match')):
                raise
            # 专用自动化 AVD 上调试包与 release 包切换：显式卸载后重装，不操作人工 AVD。
            print('已安装包与待测包签名不一致；在专用自动化 AVD 上显式卸载后重装。',
                  file=sys.stderr)
            self.adb('uninstall', PKG, timeout=60, check=False)
            require('Success' in self.adb('install', '-r', str(self.apk), timeout=120),
                    '签名不一致卸载后重新安装失败')
        self.since = self.adb('shell', 'date', '+%s') + '.000'
        self.started_ms = int(self.adb('shell', 'date', '+%s')) * 1000

    def launch(self):
        """冷启动直达对话主界面，并记录本次进程 ID。"""
        self.adb('shell', 'am', 'force-stop', PKG)
        self.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
        self.pids.append(self.adb('shell', 'pidof', '-s', PKG))
        deadline = time.monotonic() + 35
        while True:
            # 冷启动模拟器偶发 System UI ANR 弹窗抢占前台；只处理系统 UI 弹窗，
            # 不掩盖 mina 自身的崩溃或 ANR。首次 WebView 加载也可能较慢。
            self.dismiss_system_ui_anr()
            if MORE_LABEL in ui_texts(self.device) and chat_header(self.device):
                return
            if time.monotonic() >= deadline:
                raise RuntimeError('对话主界面未渲染')
            time.sleep(0.3)

    def dismiss_system_ui_anr(self):
        hierarchy = self.device.dump_hierarchy()
        if not any(marker in hierarchy for marker in
                   ("System UI isn't responding", 'System UI 无响应', 'System UI 没有响应')):
            return False
        for label in ('Wait', '等待'):
            button = self.device(text=label, packageName='android')
            if button.exists:
                button.click()
                time.sleep(1)
                return True
        return False

    def private_list(self):
        """列出应用私有目录（files/ 与 no_backup/ 等）下的文件，仅用于调试包 run-as。"""
        output = self.adb('shell', 'run-as', PKG, 'find', '.', '-type', 'f')
        return sorted({line.strip().removeprefix('./') for line in output.splitlines()
                       if line.strip() and not line.startswith('find:')})

    def private_read(self, relative):
        """读取应用私有文件原始字节；失败直接抛出，不把文件内容写进日志。"""
        result = subprocess.run(
            ['adb', '-s', self.serial, 'exec-out', 'run-as', PKG, 'cat', relative],
            capture_output=True, timeout=30)
        require(result.returncode == 0,
                f'读取应用私有文件失败：{relative}：{result.stderr.decode(errors="replace").strip()}')
        return result.stdout

    def private_write(self, relative, data):
        """通过 stdin 写入应用私有文件；调用方负责确保目标目录存在。"""
        command = f'run-as {PKG} sh -c {shlex.quote("cat > " + shlex.quote(relative))}'
        result = subprocess.run(
            ['adb', '-s', self.serial, 'shell', command], input=data,
            capture_output=True, timeout=30)
        require(result.returncode == 0,
                f'写入应用私有文件失败：{relative}：{result.stderr.decode(errors="replace").strip()}')

    def private_mkdir(self, relative):
        self.adb('shell', 'run-as', PKG, 'mkdir', '-p', relative)

    def private_remove(self, relative):
        self.adb('shell', 'run-as', PKG, 'rm', '-f', relative)

    def private_chmod(self, relative, mode):
        self.adb('shell', 'run-as', PKG, 'chmod', mode, relative)

    def private_mode(self, relative):
        return self.adb('shell', 'run-as', PKG, 'stat', '-c', '%a', relative)

    def private_grep_files(self, needle, timeout=60):
        """在应用私有目录全部文件（含 WebView 数据）中查找 needle 所在的文件，只返回路径。"""
        # 用 `-exec ... \;`（逐个文件）而不是 `+`，兼容 Android toybox find；
        # grep 无匹配时 find 仍会正常退出，命令错误会进入 stderr 而被判为未验证。
        script = (f'find . -type f -exec grep -l -F -e {shlex.quote(needle)} '
                  '{} \\;')
        command = f'run-as {PKG} sh -c {shlex.quote(script)}'
        result = subprocess.run(
            ['adb', '-s', self.serial, 'shell', command], capture_output=True,
            timeout=timeout, text=True, errors='replace')
        require(result.returncode == 0,
                f'在应用私有目录搜索失败：{result.stderr or result.stdout}')
        require(not result.stderr.strip(),
                f'在应用私有目录搜索时出现命令错误，不能算作已验证：{result.stderr.strip()}')
        lines = [line.strip() for line in result.stdout.splitlines() if line.strip()]
        return sorted({line.removeprefix('./') for line in lines})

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

    def write_summary(self, status, failure, details=None):
        summary = {
            'status': status,
            'serial': self.serial,
            'avd': self.avd,
            'apk': str(self.apk),
            'sha256': self.digest,
            'pids': self.pids,
            'elapsedSeconds': round(time.monotonic() - self.started, 1),
        }
        if details:
            summary.update(details)
        if failure is not None:
            summary['error'] = str(failure)
        try:
            (self.out / 'summary.json').write_text(
                json.dumps(summary, ensure_ascii=False, indent=2) + '\n')
        except Exception as error:
            print(f'WARN 写入 summary.json 失败：{error}', file=sys.stderr)

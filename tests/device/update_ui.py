"""Issue #1 更新交互与 #45 失败说明设备验收：真实 GitHub 发布源 + 隔离旧版测试包。

被测包是含当前更新界面实现、版本低于目标正式版的隔离测试包（例如
.local/update-issue1/build.sh 产出：源码相同，仅副本 Cargo 版本降到旧版，沿用正式
签名）。必须用 --expected-manifest 显式传入一份可信的本地目标清单（目标 Release 的
update.json，字段恰为 versionName、versionCode、size、sha256）。脚本会：

- 校验清单版本格式、versionCode 与版本一致、大小/摘要格式，拒绝越界或篡改；
- 校验被测包版本严格低于清单目标（versionName 与 versionCode 均递增）；
- 校验被测包使用固定生产签名指纹（与 scripts/release-metadata.py 一致）；
- 联机后拉取 GitHub latest update.json，要求与显式预期清单完全一致。

界面、进度条、总大小、版本号与百分比断言全部取预期清单/被测包元数据，不写死任何
一次性版本、大小或摘要；安全校验与真实字节进度断言不放宽。仅操作专用自动化 AVD，
不启动或关闭 AVD；与 smoke/chat/overwrite_check 共用同一设备锁，拒绝人工 AVD。

运行（先 bash scripts/emulator.sh start）：
  uv run --no-project --python 3.12 --with uiautomator2==3.15.4 python \
    tests/device/update_ui.py <旧版测试包.apk> \
    --expected-manifest .local/artifacts/published/v<目标版本>/update.json

覆盖：在线检查即时持续状态与连接/读取阶段、发现新版本且确认前不自动下载、离开返回；
离线检查失败时按阶段显示持续失败说明、匹配主按钮“重新检查”且不显示额外“检查更新”，
恢复网络后点主按钮重新检查；大包下载中连接状态、ProgressBar、真实字节进度单调不越界、
校验阶段、验证通过等待确认（不点安装/去设置、不打开安装器，只点取消）；下载中离开再
返回无过期状态。失败、超时都不算通过；真实观察与无法验证项写入 summary.json。
系统安装器授权、拒绝/返回、存储不足、校验失败等 #45 其他失败分支的分类与文案由 JVM
单元测试覆盖，未在本设备脚本执行。
"""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.request

from harness import (PKG, Session, assert_chat_root, find_text_node,
                     node_center, open_maintenance_from_menu, pkg_nodes,
                     require, sha256, until, wait_chat_root)
from host import installed_version

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
LOCK_TIMEOUT = 900

# 更新源固定为受信任的正式发布源；目标版本/大小/摘要只来自 --expected-manifest，
# 联机后仍要求 latest update.json 与预期清单完全一致。
TARGET_SOURCE = 'https://github.com/Jerry2262/mina/releases/latest/download/update.json'
# scripts/release-metadata.py 中的公开正式签名证书指纹；测试包必须同签名。
RELEASE_CERT_SHA256 = '9b23d580d15964c5a6358d8054aeeb04d7fbc8ba48169ae81d9e589201e33a39'
EXPECTED_KEYS = ('versionName', 'versionCode', 'size', 'sha256')
VERSION_PATTERN = re.compile(r'(?:0|[1-9][0-9]{0,5})(?:\.(?:0|[1-9][0-9]?)){2}')

# 更新页控件与文案（与实现对齐；只在此处维护）。
PROGRESS_DESC = '更新进度'
CHECK = '检查更新'
DOWNLOAD = '下载'
RECHECK = '重新检查'
REDOWNLOAD = '重新下载'
CONTINUE_INSTALL = '继续安装'
CANCEL = '取消'
READY_ACTIONS = ('安装', '去设置')
READY_TITLE = '安装包验证通过'
INITIAL = '尚未检查更新'
CHECKING = '正在检查更新…'
CONNECTING_SOURCE = '正在连接更新源…'
READING_METADATA = '正在读取更新信息…'
DOWNLOAD_CONNECTING = '正在连接下载地址…'
VERIFYING = '正在校验安装包…'
VALIDATED = '安装包验证通过，等待确认安装'
CHECK_STAGES = (CHECKING, CONNECTING_SOURCE, READING_METADATA)
ACTION_LABELS = (CHECK, DOWNLOAD, RECHECK, REDOWNLOAD, CONTINUE_INSTALL)
BUTTON_LABELS = (CHECK, DOWNLOAD, RECHECK, REDOWNLOAD, CONTINUE_INSTALL, CANCEL) + READY_ACTIONS
# 安装确认的两个动作都不得由本脚本点击；只在失败安全边界内断言后取消。
FORBIDDEN_CLICKS = frozenset({READY_ACTIONS[0], READY_ACTIONS[1], '允许', '允许安装'})
# 检查阶段网络失败的持续说明（#45）。标题与说明在同一个状态节点，以换行分隔；
# UI XML 的属性空白可能被归一化为空格，比较前统一归一化。
NETWORK_FAILURE = (
    '检查更新未完成 无法连接更新服务或连接超时。未安装新版本，当前版本仍可使用；'
    '没有已验证的安装包。请检查网络后重新检查。'
)
FIXED_STATUSES = frozenset({
    INITIAL, CHECKING, CONNECTING_SOURCE, READING_METADATA,
    '当前已是最新版本', DOWNLOAD_CONNECTING, VERIFYING, VALIDATED,
    '请在系统设置中允许 mina 安装应用，返回后继续',
    '已打开系统安装器，请按系统提示确认安装',
    NETWORK_FAILURE,
})
BUSY_STATUSES = frozenset({
    CHECKING, CONNECTING_SOURCE, READING_METADATA, DOWNLOAD_CONNECTING,
    VERIFYING, VALIDATED,
})
PROGRESS_PATTERN = re.compile(
    r'正在下载 ([0-9]+(?:\.[0-9])? (?:B|KB|MB)) / '
    r'([0-9]+(?:\.[0-9])? (?:B|KB|MB))（(\d{1,3})%）')
SIZE_UNITS = {'B': 1, 'KB': 1024, 'MB': 1024 * 1024}


def sdk_tool(name):
    sdk = Path(os.environ.get('ANDROID_HOME') or ROOT / '.local/env/android-sdk')
    path = sdk / 'build-tools/35.0.0' / name
    require(path.is_file(), f'缺少 Android 工具：{path}')
    return path


def apk_identity(apk):
    """读取 APK 版本与公开签名证书指纹（不接触密钥材料）。"""
    badging = subprocess.check_output(
        [str(sdk_tool('aapt')), 'dump', 'badging', str(apk)], text=True)
    version = re.search(r"versionName='([^']+)'", badging)
    code = re.search(r"versionCode='(\d+)'", badging)
    require(version and code, f'无法读取 APK 版本信息：{apk}')
    certs = subprocess.check_output(
        [str(sdk_tool('apksigner')), 'verify', '--print-certs', str(apk)],
        text=True)
    digests = tuple(sorted(re.findall(
        r'^Signer #\d+ certificate SHA-256 digest: (\w+)$', certs, re.M)))
    return version.group(1), int(code.group(1)), digests


def validate_manifest(metadata, origin):
    require(isinstance(metadata, dict) and set(metadata) == set(EXPECTED_KEYS),
            f'更新清单字段必须恰为 {EXPECTED_KEYS}：{origin}')
    name, code, size, sha = (metadata[key] for key in EXPECTED_KEYS)
    require(isinstance(name, str) and VERSION_PATTERN.fullmatch(name),
            f'更新清单 versionName 格式不符合要求：{origin}')
    major, minor, patch = map(int, name.split('.'))
    require(isinstance(code, int) and not isinstance(code, bool)
            and 1 <= code <= 2_100_000_000
            and code == major * 10000 + minor * 100 + patch,
            f'更新清单 versionCode 与 versionName 不一致或越界：{origin}')
    require(isinstance(size, int) and not isinstance(size, bool)
            and 1 <= size <= 128 * 1024 * 1024,
            f'更新清单 size 不合法：{origin}')
    require(isinstance(sha, str) and re.fullmatch(r'[0-9a-f]{64}', sha),
            f'更新清单 sha256 不合法：{origin}')
    return metadata


def load_expected(path):
    require(path.is_file(), f'预期清单不存在：{path}')
    try:
        metadata = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        raise RuntimeError(f'无法读取预期清单：{path}：{error}') from None
    return validate_manifest(metadata, path)


def require_upgrade(installed_name, installed_code, expected):
    require(isinstance(installed_name, str) and VERSION_PATTERN.fullmatch(installed_name),
            f'被测包 versionName 格式不符合要求：{installed_name}')
    installed = tuple(int(part) for part in installed_name.split('.'))
    target = tuple(int(part) for part in expected['versionName'].split('.'))
    require(expected['versionCode'] > installed_code and target > installed,
            f'预期目标版本必须严格高于被测包：{expected["versionName"]}/'
            f'{expected["versionCode"]} 不高于 {installed_name}/{installed_code}')


def fetch_target(out, expected):
    with urllib.request.urlopen(TARGET_SOURCE, timeout=20) as response:
        raw = response.read()
    (out / 'target-update.json').write_bytes(raw)
    try:
        metadata = json.loads(raw)
    except ValueError:
        raise RuntimeError(f'真实更新源返回非法 JSON：{TARGET_SOURCE}') from None
    require(isinstance(metadata, dict), f'真实更新源返回非对象：{TARGET_SOURCE}')
    if metadata != expected:
        keys = sorted(set(metadata) | set(expected))
        diff = [key for key in keys if metadata.get(key) != expected.get(key)]
        raise RuntimeError(
            f'真实更新源 {TARGET_SOURCE} 与显式预期清单不一致：{", ".join(diff)}')
    return metadata


def format_bytes(size):
    if size >= 1024 * 1024:
        return f'{size / (1024 * 1024):.1f} MB'
    if size >= 1024:
        return f'{size / 1024:.1f} KB'
    return f'{size} B'


def found_text(target):
    return f'发现新版本 {target["versionName"]}（约 {format_bytes(target["size"])}）'


def parse_size(text):
    number, unit = text.split()
    return float(number) * SIZE_UNITS[unit]


def progress_allowed(status, target):
    match = PROGRESS_PATTERN.fullmatch(status)
    require(match is not None, f'出现未约定的更新状态文案：{status!r}')
    downloaded, total, percent = parse_size(match[1]), match[2], int(match[3])
    require(total == format_bytes(target['size']),
            f'下载总大小与真实清单不符：{status}')
    unit = match[1].split()[1]
    tolerance = 0.051 * SIZE_UNITS[unit] + 1
    require(downloaded <= target['size'] + tolerance,
            f'已下载大小超过总大小：{status}')
    require(0 <= percent <= 100, f'下载百分比越界：{status}')
    expected_percent = downloaded / target['size'] * 100
    require(abs(expected_percent - percent) <= 2.5,
            f'百分比与已下载真实字节/总大小不一致：{status}')


def check_status(status, target):
    if status in FIXED_STATUSES:
        return
    if status == found_text(target):
        return
    if PROGRESS_PATTERN.fullmatch(status):
        progress_allowed(status, target)
        return
    raise RuntimeError(f'出现未约定的更新状态文案：{status!r}')


def is_busy(status):
    return status in BUSY_STATUSES or bool(PROGRESS_PATTERN.fullmatch(status))


def is_status_text(text):
    """维护页状态由动态 text 暴露（task-215 移除静态 contentDescription）；
    按固定状态文案、发现版本文案与下载进度文案识别，不依赖 contentDescription。"""
    return (text in FIXED_STATUSES or text.startswith('发现新版本 ')
            or PROGRESS_PATTERN.fullmatch(text) is not None)


def normalize_status(text):
    """UITree 可能把 TextView 中的换行归一化为空格；按空白归一化后比对固定文案。"""
    return ' '.join((text or '').split())


def snapshot(device):
    """一次读取维护页/对话框的当前状态、按钮、进度条与标题。"""
    info = {'status': None, 'statusNodes': [], 'progress': None, 'buttons': {},
            'dialogTitle': False, 'texts': set()}
    statuses = []
    for node in pkg_nodes(device):
        class_name = node.get('class') or ''
        text = (node.get('text') or '').strip()
        desc = (node.get('content-desc') or '').strip()
        if text:
            info['texts'].add(text)
        normalized = normalize_status(text)
        if normalized and is_status_text(normalized):
            statuses.append(normalized)
        if desc == PROGRESS_DESC:
            info['progress'] = {
                'class': class_name.rsplit('.', 1)[-1],
                'bounds': node.get('bounds'),
            }
        # 以真实 Button 节点、文案完全相等来收集每个按钮；同名多个节点不折叠，交给 helper 拒绝。
        if text in BUTTON_LABELS and class_name.endswith('Button'):
            info['buttons'].setdefault(text, []).append({
                'enabled': node.get('enabled') != 'false',
                'clickable': node.get('clickable') == 'true',
                'bounds': node.get('bounds'),
                'resourceId': node.get('resource-id') or '',
            })
        if text == READY_TITLE:
            info['dialogTitle'] = True
    info['statusNodes'] = statuses
    require(len(statuses) <= 1,
            f'维护页应只有一条状态说明，实际：{statuses!r}')
    if statuses:
        info['status'] = statuses[0]
    return info


def button_nodes(snap, label):
    return snap['buttons'].get(label, [])


def has_button(snap, label):
    return bool(button_nodes(snap, label))


def button_entry(snap, label):
    """要求界面恰有一个该文案的 Button 节点，返回 enabled/clickable。"""
    nodes = button_nodes(snap, label)
    require(len(nodes) == 1, f'按钮“{label}”应唯一，实际 {len(nodes)} 个')
    return nodes[0]


def action_labels(snap):
    return [label for label in ACTION_LABELS if has_button(snap, label)]


def click(session, label, timeout=10):
    require(label not in FORBIDDEN_CLICKS,
            f'脚本禁止点击安装或系统授权入口：{label}')
    deadline = time.monotonic() + timeout
    while True:
        nodes = [node for node in pkg_nodes(session.device)
                 if (node.get('text') or '').strip() == label
                 and (node.get('class') or '').endswith('Button')]
        require(len(nodes) <= 1,
                f'按钮“{label}”不唯一：{len(nodes)} 个；拒绝按文案猜测点击')
        if nodes:
            node = nodes[0]
            require(node.get('enabled') != 'false', f'控件不可用：{label}')
            require(node.get('clickable') == 'true', f'控件不可点击：{label}')
            session.device.click(*node_center(node))
            return
        if time.monotonic() >= deadline:
            raise TimeoutError(f'未找到唯一按钮：{label}')
        time.sleep(0.1)


def open_maintenance(session, timeout=15):
    open_maintenance_from_menu(session.device, timeout=timeout)


def leave_to_chat(session, timeout=10):
    """维护页系统返回应回到对话主界面（#13 后无首页）。"""
    session.device.press('back')
    wait_chat_root(session.device, timeout=timeout)
    require(session.device.app_current().get('package') == PKG,
            '维护页返回未回到应用对话主界面')
    time.sleep(0.8)


class DeviceNetwork:
    """仅操作专用自动化 AVD 的 wifi/data 开关，并恢复初始状态。"""

    KEYS = ('wifi_on', 'mobile_data')

    def __init__(self, session):
        self.session = session
        self.initial = {key: self._setting(key) for key in self.KEYS}
        require(all(value in ('0', '1') for value in self.initial.values()),
                f'无法读取设备网络初始开关状态：{self.initial}')

    def _setting(self, key):
        return self.session.adb(
            'shell', 'settings', 'get', 'global', key, check=False).strip()

    def settings(self):
        return {key: self._setting(key) for key in self.KEYS}

    def _toggle(self, service, enabled):
        self.session.adb('shell', 'svc', service,
                         'enable' if enabled else 'disable', check=False)

    def _active(self):
        dump = self.session.adb('shell', 'dumpsys', 'connectivity', timeout=20)
        match = re.search(r'Active default network: (\S+)', dump)
        if not match:
            raise RuntimeError('无法从 dumpsys connectivity 解析当前默认网络')
        return None if match.group(1) == 'none' else match.group(1)

    def _validated(self):
        dump = self.session.adb('shell', 'dumpsys', 'connectivity', timeout=20)
        active = re.search(r'Active default network: (\d+)', dump)
        if not active:
            return False
        line = next((item for item in dump.splitlines()
                     if f'NetworkAgentInfo{{network{{{active.group(1)}}}' in item),
                    '')
        return 'VALIDATED' in line

    def transport(self):
        """当前默认网络的传输类型（WIFI/MOBILE），无法解析时返回 None。"""
        dump = self.session.adb('shell', 'dumpsys', 'connectivity', timeout=20)
        active = re.search(r'Active default network: (\d+)', dump)
        if not active:
            return None
        info = re.search(
            rf'NetworkAgentInfo\{{network\{{{active.group(1)}\}}[^\n]*?ni\{{([A-Z]+)',
            dump)
        return info.group(1) if info else None

    def disable(self):
        for service in ('wifi', 'data'):
            self._toggle(service, False)
        until(lambda: self._active() is None,
              '关闭网络后设备仍有默认网络，无法验证离线失败', 15, interval=0.5)

    def restore(self, observe=None):
        def tick():
            if observe is not None:
                observe()

        if self.initial['wifi_on'] == '1':
            # 恢复 wifi 为默认网络，再还原初始移动数据开关。
            self._toggle('data', False)
            self._toggle('wifi', True)
            try:
                deadline = time.monotonic() + 30
                while self.transport() != 'WIFI':
                    tick()
                    if time.monotonic() >= deadline:
                        raise TimeoutError('恢复 wifi 为默认网络失败')
                    time.sleep(1)
            finally:
                self._toggle('data', self.initial['mobile_data'] == '1')
        else:
            self._toggle('wifi', False)
            self._toggle('data', self.initial['mobile_data'] == '1')
        tick()

    def verify_restored(self, timeout=10):
        until(lambda: self.settings() == self.initial,
              '恢复设备网络开关失败', timeout, interval=0.5)

    def wait_active(self, timeout=30):
        until(lambda: self._active() is not None,
              '恢复初始网络后设备仍无默认网络', timeout, interval=1)

    def online(self, timeout=45, observe=None):
        def tick():
            if observe is not None:
                observe()

        self.restore(observe=observe)
        deadline = time.monotonic() + timeout
        while self._active() is None:
            tick()
            if time.monotonic() >= deadline:
                raise TimeoutError('恢复网络后设备没有默认网络')
            time.sleep(1)
        while not self._validated():
            tick()
            if time.monotonic() >= deadline:
                raise TimeoutError('恢复网络后系统未验证网络可用')
            time.sleep(1)
        tick()

class Observations:
    def __init__(self, target):
        self.target = target
        self.phase = None
        self.started_phase = time.monotonic()
        self.transitions = []
        self.seen = set()
        self.phases = {}
        self.last_progress = None
        self.progress_samples = []
        self.unobserved = []
        self.immediate = []
        self.limitations = [
            'UiAutomator 不暴露 ProgressBar 的 progress/max 数值；确定进度由状态文本的真实'
            '字节/总大小/百分比、ProgressBar 节点与截图佐证，进度计算与节流由 JVM 单测覆盖。',
            '未点击“安装/去设置”，未打开系统安装器或真正安装目标版本；安装确认后的系统安装'
            '流程不在本次自动化覆盖范围。',
            '无法从 release 包网络侧直接观测“确认下载前不请求安装包”，只断言发现版本后'
            '保持确认状态且无进度条、无自动下载或安装确认；脚本不从网络层统计请求次数。',
            '恢复联网观察只覆盖界面/状态边界：脚本要求在恢复过程及恢复后观察窗口内保持'
            '失败说明与唯一主按钮、无进度无安装确认，观察到变化即失败；该窗口不证明'
            '网络层请求为零。',
            '设备脚本覆盖检查阶段网络失败与成功下载/校验/确认取消；下载中断、存储不足、'
            '服务端 HTTP、校验失败、安装准备失败及已验证包回退由 JVM 单元测试覆盖，'
            '未在设备注入或点击系统授权。',
            '模拟器 wifi 虚拟网络不受 emulator network speed/delay 影响，蜂窝限速又会'
            '导致 GitHub HTTPS 读超时；下载真实字节进度在正常 wifi 大包下载中采样，'
            '未在设备上验证带宽受限弱网；校验失败/节流等分支由 JVM 单测覆盖。',
            '下载中离开维护页后只短时观察返回页无过期状态，不等待旧下载线程自然结束。',
            '模态安装确认对话框可能遮挡底层状态文本；状态可见时要求为等待确认文案，'
            '不可见时记录 readyStatusVisibleWithDialog=false，并校验对话框标题与按钮。',
            'UIAutomator 约 0.2-0.3 秒抓取一次；比这更短的中间阶段可能未被采样。脚本'
            '要求点击后立即出现持续状态且等待期间状态节点不消失，未采到的瞬间阶段在'
            'unobservedStages 中逐项列出。',
            '按钮按真实 Button 节点、文案完全相等且唯一匹配，并拒绝安装/系统授权入口；'
            '同名重复按钮或状态节点会判失败而不是折叠成一项。',
        ]

    def start_phase(self, name):
        self.phase = name
        self.started_phase = time.monotonic()
        self.phases[name] = []
        self.last_progress = None

    def note(self, snap):
        status = snap['status']
        if status is None:
            # 模态安装对话框可能遮挡底层维护页；由对话框断言单独验证。
            return
        check_status(status, self.target)
        elapsed = round(time.monotonic() - self.started_phase, 2)
        if not self.transitions or self.transitions[-1]['status'] != status:
            self.transitions.append(
                {'phase': self.phase, 'afterSeconds': elapsed, 'status': status})
        self.seen.add(status)
        if self.phase is not None:
            self.phases[self.phase].append(status)
        require(action_labels(snap), '维护页缺少更新操作按钮')
        for label, nodes in snap['buttons'].items():
            require(len(nodes) == 1,
                    f'按钮“{label}”应唯一，实际 {len(nodes)} 个')
        if is_busy(status):
            require(has_button(snap, CHECK) and not button_entry(snap, CHECK)['enabled'],
                    f'{status} 期间“{CHECK}”按钮应禁用')
            require(all(not has_button(snap, label)
                        for label in (DOWNLOAD, RECHECK, REDOWNLOAD, CONTINUE_INSTALL)),
                    f'{status} 期间不应显示下载或失败恢复按钮')
        match = PROGRESS_PATTERN.fullmatch(status)
        if match:
            require(snap['progress'] is not None,
                    '下载中未显示进度条（更新进度）')
            require(snap['progress']['class'].endswith('ProgressBar'),
                    '更新进度节点不是 ProgressBar')
            downloaded, percent = parse_size(match[1]), int(match[3])
            if self.last_progress is not None:
                require(downloaded >= self.last_progress[0],
                        f'下载进度倒退：{self.last_progress[0]} -> {downloaded} 字节')
                require(percent >= self.last_progress[1],
                        f'下载百分比倒退：{self.last_progress[1]}% -> {percent}%')
            self.last_progress = (downloaded, percent)
            if (not self.progress_samples
                    or self.progress_samples[-1]['phase'] != self.phase
                    or self.progress_samples[-1]['status'] != status):
                self.progress_samples.append({
                    'phase': self.phase, 'at': elapsed,
                    'downloaded': match[1], 'downloadedBytes': downloaded,
                    'total': match[2],
                    'percent': percent, 'progressBar': True, 'status': status,
                })

    def phase_statuses(self, name):
        return self.phases.get(name, [])


class UpdateRun:
    def __init__(self, session, out, target):
        self.session = session
        self.out = out
        self.target = target
        self.obs = Observations(target)
        self.network = DeviceNetwork(session)
        self.scenarios = []
        self.ready_action = None
        self.ready_status_visible = None
        self.network_restore_observation = None

    def pass_scenario(self, name):
        self.scenarios.append(name)
        (self.out / 'scenarios.json').write_text(
            json.dumps(self.scenarios, ensure_ascii=False, indent=2) + '\n')
        print(f'PASS 场景：{name}', flush=True)

    def initial_state(self, reason='维护页未显示初始更新状态', timeout=10):
        deadline = time.monotonic() + timeout
        while True:
            snap = snapshot(self.session.device)
            self.obs.note(snap)
            status = snap['status']
            if status == INITIAL:
                require(snap['progress'] is None, '初始状态不应显示进度条')
                require(button_entry(snap, CHECK)['enabled'],
                        '初始状态“检查更新”应可用')
                return snap
            if status is not None:
                raise RuntimeError(f'{reason}：出现非初始或过期状态 {status!r}')
            if time.monotonic() >= deadline:
                raise TimeoutError(reason)
            time.sleep(0.05)

    def wait_until(self, done, reason, timeout, interval=0.05, require_status=True):
        deadline = time.monotonic() + timeout
        while True:
            snap = snapshot(self.session.device)
            self.obs.note(snap)
            if require_status and snap['status'] is None:
                raise RuntimeError(f'{reason}：等待期间更新状态消失')
            if done(snap):
                return snap
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f'{reason}（最后状态：{snap["status"]!r}）')
            time.sleep(interval)

    def expect_immediate(self, label, matches, reason, timeout=4.0):
        click(self.session, label)
        started = time.monotonic()
        deadline = started + timeout
        last = None
        while True:
            snap = snapshot(self.session.device)
            self.obs.note(snap)
            last = snap
            status = snap['status']
            if status is not None and matches(status):
                latency = round(time.monotonic() - started, 2)
                require(latency <= 3.0,
                        f'{reason}（状态出现耗时 {latency}s 超过 3 秒）')
                self.obs.immediate.append({
                    'click': label, 'phase': self.obs.phase,
                    'latencySeconds': latency, 'status': status,
                })
                return snap
            if time.monotonic() >= deadline:
                raise RuntimeError(
                    f'{reason}（当前状态：{last["status"]!r}）')
            time.sleep(0.03)

    def require_available(self, snap, context):
        button = button_entry(snap, DOWNLOAD)
        require(button['clickable'] and button['enabled'],
                f'{context}缺少可点击的“{DOWNLOAD}”按钮')
        require(button_entry(snap, CHECK)['enabled'],
                f'{context}“{CHECK}”按钮应恢复可用')

    def found_ready(self, snap):
        """发现新版本的状态与唯一可点击“下载”、可用“检查更新”在同一快照中都出现。"""
        if snap['status'] != found_text(self.target):
            return False
        downloads = button_nodes(snap, DOWNLOAD)
        checks = button_nodes(snap, CHECK)
        return (len(downloads) == 1 and downloads[0]['enabled'] and downloads[0]['clickable']
                and len(checks) == 1 and checks[0]['enabled'])

    def run(self):
        self.session.launch()
        assert_chat_root(self.session.device)
        open_maintenance(self.session)
        self.initial_state()
        self.scenario_online_check()
        self.scenario_offline_failure_retry()
        self.scenario_download_validate_cancel()
        self.scenario_leave_during_download()
        return self.scenarios

    def scenario_online_check(self):
        session, obs = self.session, self.obs
        obs.start_phase('check-online')
        self.expect_immediate(
            CHECK, lambda status: status in CHECK_STAGES,
            '点击检查更新后未立即显示进行中状态')
        snap = self.wait_until(
            self.found_ready,
            f'真实 GitHub 更新信息未导致“发现新版本 {self.target["versionName"]}”', 30)
        observed = [stage for stage in CHECK_STAGES
                    if stage in obs.phase_statuses('check-online')]
        require(observed, '检查更新期间未观察到任何进行中状态')
        obs.unobserved += [f'在线检查未采样到阶段：{stage}'
                           for stage in CHECK_STAGES if stage not in observed]
        self.require_available(snap, '发现新版本后')
        require(snap['progress'] is None, '确认下载前不应显示下载进度条')
        require(not snap['dialogTitle'], '确认下载前不应出现安装确认')
        time.sleep(2.0)
        again = snapshot(session.device)
        obs.note(again)
        require(again['status'] == found_text(self.target),
                '发现新版本后的结果未持续保留')
        require(again['progress'] is None and not again['dialogTitle'],
                '确认下载前出现了自动下载或安装确认')
        self.require_available(again, '确认下载前')
        (self.out / 'found.xml').write_text(session.device.dump_hierarchy())
        session.device.screenshot(str(self.out / 'found.png'))

        obs.start_phase('leave-finished')
        leave_to_chat(session)
        open_maintenance(session)
        self.initial_state('离开维护页再返回后出现过期状态')
        self.pass_scenario(
            f'在线检查：点击即显示持续状态并覆盖检查流程（观察到：{"、".join(observed)}），'
            f'发现真实 GitHub {self.target["versionName"]} 与大小，'
            '确认前不自动下载；离开返回为初始状态')

    def scenario_offline_failure_retry(self):
        session, obs = self.session, self.obs
        self.network.disable()
        obs.start_phase('offline-check')
        click(session, CHECK)
        snap = self.wait_until(
            lambda s: s['status'] == NETWORK_FAILURE,
            '离线检查未显示检查阶段的网络失败说明', 45)
        require(button_entry(snap, RECHECK)['clickable']
                and button_entry(snap, RECHECK)['enabled'],
                '检查失败后缺少可点击的“重新检查”主按钮')
        require(not has_button(snap, CHECK),
                '检查失败时不应显示额外的“检查更新”按钮')
        require(not has_button(snap, DOWNLOAD), '检查失败时不应显示“下载”按钮')
        require(action_labels(snap) == [RECHECK],
                '检查失败应只有一个匹配的“重新检查”主按钮')
        require(snap['progress'] is None, '失败后不应保留进度条')
        require(not snap['dialogTitle'], '失败后不应出现安装确认')
        time.sleep(4.0)
        snap = snapshot(session.device)
        obs.note(snap)
        require(snap['status'] == NETWORK_FAILURE,
                'Toast 时长后维护页未保留失败说明')
        require(button_entry(snap, RECHECK)['clickable'],
                'Toast 消失后“重新检查”不可用')
        require(not has_button(snap, CHECK),
                '失败说明持续期间显示了额外“检查更新”')
        require(action_labels(snap) == [RECHECK],
                '失败说明持续期间应仍只有一个“重新检查”主按钮')
        require(snap['progress'] is None and not snap['dialogTitle'],
                '失败状态出现了进度条或安装确认')
        session.device.screenshot(str(self.out / 'offline-failure.png'))
        (self.out / 'offline-failure.xml').write_text(session.device.dump_hierarchy())

        # 恢复联网期间及恢复后固定窗口持续观察：避免未观察空窗被写成“不自动重试”。
        obs.start_phase('network-restored')
        restored_samples = []
        restored_started = time.monotonic()

        def observe_restored():
            observed_snap = snapshot(session.device)
            obs.note(observed_snap)
            require(observed_snap['status'] == NETWORK_FAILURE,
                    f'恢复联网后自动重试或状态变化：{observed_snap["status"]!r}')
            require(action_labels(observed_snap) == [RECHECK],
                    f'恢复联网后操作按钮变化：{action_labels(observed_snap)!r}')
            require(observed_snap['progress'] is None
                    and not observed_snap['dialogTitle'],
                    '恢复联网观察期间出现进度或安装确认')
            restored_samples.append(observed_snap['status'])

        self.network.online(timeout=45, observe=observe_restored)
        window_end = time.monotonic() + 3.0
        while time.monotonic() < window_end:
            observe_restored()
            time.sleep(0.25)
        require(len(restored_samples) >= 3,
                f'恢复联网观察窗口样本不足：{len(restored_samples)}')
        self.network_restore_observation = {
            'durationSeconds': round(time.monotonic() - restored_started, 2),
            'samples': len(restored_samples),
            'allStatus': NETWORK_FAILURE,
            'onlyAction': RECHECK,
            'autoRetryObserved': False,
            'note': '只观察维护页状态/按钮；未从网络层统计请求次数',
        }
        obs.start_phase('retry-check')
        self.expect_immediate(
            RECHECK, lambda status: status in CHECK_STAGES,
            '点击“重新检查”后未立即重新显示进行中状态')
        snap = self.wait_until(
            self.found_ready,
            '恢复网络后点“重新检查”未发现新版本', 30)
        observed = [stage for stage in CHECK_STAGES
                    if stage in obs.phase_statuses('retry-check')]
        require(observed, '重新检查期间未观察到任何进行中状态')
        obs.unobserved += [f'重新检查未采样到阶段：{stage}'
                           for stage in CHECK_STAGES if stage not in observed]
        self.require_available(snap, '重新检查成功后')
        self.pass_scenario(
            '离线检查：显示检查阶段的持续失败说明（旧版本仍可使用、未安装新包、没有已验证安装包），'
            '匹配主按钮“重新检查”在 Toast 消失后仍可用且不显示额外“检查更新”；'
            f'恢复联网期间观察 {self.network_restore_observation["durationSeconds"]}s/'
            f'{self.network_restore_observation["samples"]} 次无自动重试；'
            f'恢复网络后点击主按钮重新检查并发现新版本（观察到：{"、".join(observed)}）')

    def scenario_download_validate_cancel(self):
        session, obs = self.session, self.obs
        # 模拟器网络整形对虚拟 wifi 无效、对蜂窝又会拖垮 HTTPS；下载走正常 wifi，
        # 以 13.2 MB 大包和约 0.2-0.3 秒轮询采样真实字节进度。
        obs.start_phase('download')
        self.expect_immediate(
            DOWNLOAD,
            lambda status: status == DOWNLOAD_CONNECTING
            or bool(PROGRESS_PATTERN.fullmatch(status)),
            '点击下载后未立即显示连接下载地址或进度')
        self.wait_until(
            lambda s: (bool(PROGRESS_PATTERN.fullmatch(s['status'] or ''))
                       and parse_size(PROGRESS_PATTERN.fullmatch(s['status'])[1]) > 0),
            '下载未显示非零真实字节进度', 30)
        session.device.screenshot(str(self.out / 'download-progress.png'))
        if DOWNLOAD_CONNECTING not in obs.phase_statuses('download'):
            obs.unobserved.append('下载未采样到连接阶段：正在连接下载地址…')
        self.wait_until(
            lambda s: (s['status'] is not None
                       and not PROGRESS_PATTERN.fullmatch(s['status'])),
            '下载进度未结束', 120)
        samples = [p for p in obs.progress_samples if p['phase'] == 'download']
        require(len(samples) >= 3, f'真实字节进度样本不足：{len(samples)}')
        require(len({p['downloaded'] for p in samples}) >= 3,
                f'真实字节进度未推进：{samples}')
        spread = max(p['percent'] for p in samples) - min(p['percent'] for p in samples)
        require(spread >= 5, f'下载百分比观察跨度不足：{spread}%')
        snap = self.wait_until(
            lambda s: s['dialogTitle']
            and (s['status'] is None or s['status'] == VALIDATED),
            '下载校验后未出现“安装包验证通过”确认', 30, require_status=False)
        if VERIFYING not in obs.phase_statuses('download'):
            obs.unobserved.append('下载完成未采样到校验阶段：正在校验安装包…')
        require(snap['status'] is None or snap['status'] == VALIDATED,
                f'安装确认时出现意外状态：{snap["status"]!r}')
        self.ready_status_visible = snap['status'] == VALIDATED
        require(has_button(snap, CANCEL) and button_entry(snap, CANCEL)['clickable'],
                '安装确认缺少可点击的“取消”')
        actions = [label for label in READY_ACTIONS
                   if has_button(snap, label) and button_entry(snap, label)['clickable']]
        require(len(actions) == 1,
                f'安装确认应只提供一个安装入口（安装或去设置），实际：{actions}')
        self.ready_action = actions[0]
        require(snap['progress'] is None, '验证通过后不应保留下载进度条')
        require(session.device.app_current().get('package') == PKG,
                '未点击安装入口却打开了系统安装器')
        session.device.screenshot(str(self.out / 'ready.png'))
        (self.out / 'ready.xml').write_text(session.device.dump_hierarchy())
        self.pass_scenario(
            f'下载校验：真实字节进度 {len(samples)} 个不同状态样本单调不倒退且'
            f'不越界，最终显示“安装包验证通过”并等待确认（提供“{self.ready_action}”，'
            '未点击；未采样到的阶段见 unobservedStages）')

        obs.start_phase('cancel-ready')
        click(session, CANCEL)
        snap = self.wait_until(
            lambda s: self.found_ready(s) and not s['dialogTitle'],
            '取消安装确认后未回到发现新版本', 10)
        require(not snap['dialogTitle'], '取消后安装确认对话框未关闭')
        require(snap['progress'] is None, '取消后不应残留进度')
        self.require_available(snap, '取消安装确认后')
        require(session.device.app_current().get('package') == PKG,
                '取消后仍停留在系统安装器')
        self.pass_scenario('取消安装确认：不打开系统安装器、不安装，回到发现新版本与下载入口')

    def scenario_leave_during_download(self):
        session, obs = self.session, self.obs
        obs.start_phase('leave-download')
        click(session, DOWNLOAD)
        snap = self.wait_until(
            lambda s: bool(PROGRESS_PATTERN.fullmatch(s['status'] or '')),
            '第二次下载未显示真实字节进度', 20)
        require(snap['progress'] is not None, '下载中未显示进度条')
        leave_to_chat(session)
        obs.start_phase('after-leave')
        open_maintenance(session)
        self.initial_state('下载中离开维护页，返回后出现过期进行中状态或虚假进度')
        time.sleep(1.5)
        snap = snapshot(session.device)
        obs.note(snap)
        require(snap['status'] == INITIAL, '返回维护页后出现过期状态')
        require(snap['progress'] is None and not snap['dialogTitle'],
                '返回维护页后出现过期进度或确认')
        self.pass_scenario('下载中离开维护页再返回：不显示过期进行中状态或虚假进度')

    def details(self):
        return {
            'issue': 1,
            'target': {
                'versionName': self.target['versionName'],
                'versionCode': self.target['versionCode'],
                'size': self.target['size'],
                'sha256': self.target['sha256'],
                'source': TARGET_SOURCE,
            },
            'scenarios': self.scenarios,
            'transitions': self.obs.transitions,
            'observedStatuses': sorted(self.obs.seen),
            'immediacy': self.obs.immediate,
            'progressSamples': self.obs.progress_samples,
            'unobservedStages': self.obs.unobserved,
            'network': {
                'initial': self.network.initial,
            },
            'readyActionAvailable': self.ready_action,
            'readyStatusVisibleWithDialog': self.ready_status_visible,
            'networkRestoreObservation': self.network_restore_observation,
            'installClicked': False,
            'installerOpened': False,
            'forbiddenInstallOrAuthorizationClicked': False,
            'limitations': self.obs.limitations,
        }


def execute(apk, out, serial, avd, expected_path):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} 隔离更新测试包 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    status = 'FAIL'
    failure = None
    run = None
    details = {'issue': 1, 'targetSource': TARGET_SOURCE,
               'installClicked': False}
    restore_error = None
    try:
        expected = load_expected(expected_path)
        details['expectedManifest'] = {
            'path': str(expected_path), **expected,
        }
        (out / 'expected-manifest.json').write_text(
            json.dumps(expected, ensure_ascii=False, sort_keys=True, indent=2) + '\n')
        version, code, certs = apk_identity(apk)
        require(certs == (RELEASE_CERT_SHA256,),
                f'被测包必须沿用正式发布签名：{certs}')
        require_upgrade(version, code, expected)
        target = fetch_target(out, expected)
        details['target'] = target
        # 专用自动化 AVD 上显式卸载后装入旧版测试包；避免同签名降级安装失败。
        session.prepare(uninstall=True)
        installed = installed_version(session)
        require(installed == (version, code),
                f'设备安装后的版本与被测包不符：{installed} != {(version, code)}')
        details['installed'] = {
            'versionName': installed[0], 'versionCode': installed[1],
        }
        run = UpdateRun(session, out, target)
        try:
            run.network.online(timeout=45)
        except Exception as error:
            raise RuntimeError(
                f'自动化 AVD 当前网络不可用，无法访问真实 GitHub 更新源：{error}') from None
        run.run()
        session.collect_logs()
        session.verify_clean()
        status = 'PASS'
    except BaseException as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
        if run is not None:
            try:
                run.network.restore()
                run.network.verify_restored()
                run.network.wait_active()
            except Exception as error:
                restore_error = restore_error or error
                print(f'WARN 恢复设备网络失败：{error}', file=sys.stderr)
            try:
                details.update(run.details())
                details['network']['restoredSettings'] = run.network.settings()
                details['network']['restored'] = (
                    details['network']['restoredSettings'] == run.network.initial)
                details['network']['restoredTransport'] = run.network.transport()
            except Exception as error:
                print(f'WARN 写入观察摘要失败：{error}', file=sys.stderr)
        if restore_error is not None:
            print(f'WARN 恢复设备网络失败：{restore_error}', file=sys.stderr)
            details['restoreError'] = str(restore_error)
            if failure is None:
                failure = restore_error
                status = 'FAIL'
        if not (out / 'process.log').exists():
            try:
                session.collect_logs()
            except Exception as error:
                print(f'WARN 收集进程日志失败：{error}', file=sys.stderr)
        session.write_summary(status, failure, details)
    if restore_error is not None:
        raise restore_error
    print(f'PASS {digest} Issue #1 更新交互验收（{len(details.get("scenarios", []))} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument(
        '--expected-manifest', type=Path, required=True, metavar='PATH',
        help='可信的本地目标 Release update.json（字段恰为 versionName、versionCode、'
             'size、sha256）；脚本要求 GitHub latest update.json 与其完全一致，'
             '且目标版本严格高于被测包版本')
    args = parser.parse_args()
    expected_path = args.expected_manifest.expanduser().resolve()
    require(expected_path.is_file(), f'预期清单不存在：{expected_path}')
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）；'
            f'更新验收只允许专用自动化 AVD，目标不能是 {avd}/{serial}')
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
        out = Path(tempfile.mkdtemp(prefix='update-', dir=artifacts))
        execute(args.apk, out, serial, avd, expected_path)


if __name__ == '__main__':
    main()

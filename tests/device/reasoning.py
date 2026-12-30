"""#10 思考强度设备验收（专用自动化 AVD）。

测试边界：
- 设备关闭外网；目标配置只做离线设置 UI/选择/回读/换源换模型回默认/显式 null/
  流式开关保持/失败保留输入/旧配置/密钥不回显，绝不向官方地址发请求；
- 非目标配置只连接本机 adb reverse 暴露的 127.0.0.1 假服务，验证请求矩阵、
  400/422 单请求、超限、reasoning_content 不展示等；
- 目标配置请求矩阵（默认省略/显式 low/high/max、stream 组合、400/422 单请求、
  手动重试、max×#8 限额等）不在设备执行，由实现侧 Rust/Kotlin 测试分层覆盖，
  设备侧单列未覆盖；
- 不修改 AVD 系统信任、hosts、产品/调试包网络配置；结束后恢复网络并关闭由外层处理。

首次在设备上运行需按实际设置页 DOM 校准选择器（本文件顶部与 effort 辅助函数集中）。
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import sys
import tempfile
import time
import traceback

from fake_chat_server import FakeChatServer
from harness import (PKG, Session, node_bounds, node_center, pkg_nodes, require,
                     sha256, until)
import chat_ui as ui
import reasoning_cases as rc
import streaming
import streaming_cases as sc

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
DEFAULT_TEST_CHAT = ROOT / '.local/test-chat'
DEBUG_CA = ROOT / 'android/app/src/debug/res/raw/mina_test_ca.pem'
LOCK_TIMEOUT = 900
CONVO_PATH = 'no_backup/chat/conversation.v1.json'
SETTINGS_PATH = 'no_backup/chat/settings.bin'
OLD_SAVE_PATH = 'files/mina_save_v1.json'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')

EFFORT_KEYS = ('default', 'low', 'high', 'max')
TARGET_BASE = rc.TARGET_BASE_URL
TARGET_MODEL = rc.TARGET_MODEL
REJECTED_HINTS = ('请求被模型服务拒绝',)
TOO_LARGE_HINTS = ('请求或回复过大',)
INVALID_RESPONSE_HINTS = ('模型返回了无法识别的响应',)


def _webview_bounds(device):
    for node in pkg_nodes(device):
        if (node.get('class') or '').endswith('WebView'):
            return node_bounds(node)
    return None


def _node_exact(device, label):
    for node in pkg_nodes(device):
        for attr in ('text', 'content-desc'):
            if (node.get(attr) or '').strip() == label:
                return node
    return None


def _node_contains(device, label):
    for node in pkg_nodes(device):
        for attr in ('text', 'content-desc'):
            if label in (node.get(attr) or ''):
                return node
    return None


def _visible(device, label, *, exact=True):
    node = _node_exact(device, label) if exact else _node_contains(device, label)
    if node is None:
        return None
    bounds = node_bounds(node)
    if bounds[2] <= bounds[0] or bounds[3] <= bounds[1]:
        return None
    web = _webview_bounds(device)
    if web is not None:
        cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
        if not (web[0] <= cx <= web[2] and web[1] <= cy <= web[3]):
            return None
    return node, bounds


def _swipe_settings_down(session):
    session.device.swipe(540, 1650, 540, 700, duration=0.4)
    time.sleep(0.4)


def _swipe_settings_up(session):
    session.device.swipe(540, 700, 540, 1650, duration=0.4)
    time.sleep(0.4)


def ensure_settings_visible(session, label, *, exact=True, max_swipes=8):
    for _ in range(max_swipes + 1):
        found = _visible(session.device, label, exact=exact)
        if found is not None:
            return found
        _swipe_settings_down(session)
    raise RuntimeError(f'设置页滚动后未找到可见元素：{label}')


def scroll_settings_top(session, max_swipes=8):
    for _ in range(max_swipes + 1):
        if _visible(session.device, '基础地址', exact=True) is not None:
            return
        _swipe_settings_up(session)
    raise RuntimeError('设置页未能滚回顶部')


def capture(session, out, name):
    session.device.screenshot(str(out / f'{name}.png'))
    (out / f'{name}.xml').write_text(session.device.dump_hierarchy())


def open_settings_initial(session):
    if ui.has_text(session.device, ('去设置', '打开设置')):
        ui.open_settings_from_guide(session)
    else:
        ui.open_settings(session)
    ui.settings_fields(session)


def open_settings(session):
    ui.open_settings(session)
    ui.settings_fields(session)


def save_settings_robust(session):
    ui.hide_keyboard_if_shown(session)
    time.sleep(0.3)
    last_error = None
    for _ in range(3):
        try:
            node, _ = ensure_settings_visible(session, '保存', exact=True, max_swipes=6)
            session.device.click(*node_center(node))
            until(lambda: ui.on_chat_page(session.device),
                  '保存设置后未回到对话页', 4)
            return
        except Exception as error:
            last_error = error
            time.sleep(0.4)
    raise RuntimeError(f'保存设置失败：{last_error}')


def save_settings_expect_failure(session):
    ui.hide_keyboard_if_shown(session)
    time.sleep(0.2)
    node, _ = ensure_settings_visible(session, '保存', exact=True, max_swipes=6)
    session.device.click(*node_center(node))
    time.sleep(1.0)
    require(not ui.on_chat_page(session.device), '无效配置保存后不应回到对话页')
    require(ui.has_text(session.device, ('保存',)), '保存失败后应停留在设置页并保留保存按钮')


def set_stream_switch(session, enabled):
    """设置页内切换 #8 流式输出开关；不保存。返回切换前状态。"""
    for _ in range(8):
        try:
            target = streaming._stream_toggle_target(session.device)
            bounds = node_bounds(target)
            web = _webview_bounds(session.device)
            if web is not None:
                cy = (bounds[1] + bounds[3]) // 2
                if not (web[1] <= cy <= web[3]):
                    _swipe_settings_down(session)
                    continue
            break
        except Exception:
            _swipe_settings_down(session)
    else:
        raise RuntimeError('未找到可见的流式输出开关')
    before = target.get('checked')
    if before in ('true', 'false'):
        if (before == 'true') != enabled:
            session.device.click(*node_center(target))
            time.sleep(0.3)
            after = streaming._stream_toggle_target(session.device).get('checked')
            require(after is None or (after == 'true') == enabled,
                    '流式输出开关未进入预期状态')
    else:
        session.device.click(*node_center(target))
        time.sleep(0.3)
    return before


def stream_switch_state(session):
    try:
        target = streaming._stream_toggle_target(session.device)
    except Exception:
        return None
    return target.get('checked')


def effort_nodes(session):
    nodes = {}
    for key in EFFORT_KEYS:
        label = rc.EFFORT_LABELS[key]
        node = _node_exact(session.device, label)
        nodes[key] = node
    return nodes


def wait_effort_ui(session, timeout=10):
    ensure_settings_visible(session, '思考强度', exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        nodes = effort_nodes(session)
        if all(node is not None for node in nodes.values()):
            return nodes
        time.sleep(0.2)
    raise TimeoutError('思考强度选项未出现')


def selected_effort(session):
    nodes = effort_nodes(session)
    for key, node in nodes.items():
        if node is None:
            continue
        if node.get('checked') == 'true' or node.get('selected') == 'true':
            return key
        desc = (node.get('content-desc') or '') + ' ' + (node.get('text') or '')
        if '已选中' in desc or '选中' in desc:
            return key
    return None


def effort_group_disabled(session):
    nodes = effort_nodes(session)
    if any(node is None for node in nodes.values()):
        return False
    return all((node.get('enabled') == 'false' or node.get('clickable') == 'false')
               for node in nodes.values())


def select_effort(session, key, *, verify=True):
    label = rc.EFFORT_LABELS[key]
    node, _ = ensure_settings_visible(session, label, exact=True)
    session.device.click(*node_center(node))
    time.sleep(0.4)
    if verify:
        require(selected_effort(session) == key,
                f'选择思考强度 {label} 后未处于选中状态')


def effort_readback(session, expected):
    wait_effort_ui(session)
    require(selected_effort(session) == expected,
            f'思考强度回读不符：期望 {expected}，实际 {selected_effort(session)}')


def set_settings_fields_top(session, *, base=None, model=None, key=None):
    scroll_settings_top(session)
    if base is not None:
        ui.set_settings_field(session, 'base', base)
    if model is not None:
        ui.set_settings_field(session, 'model', model)
    if key is not None:
        ui.paste_settings_key_from_system_clipboard(session, key)
    # 编辑基础地址/模型/密钥后收起输入法，避免 WebView 被压缩导致提示/选项不在树内。
    ui.hide_keyboard_if_shown(session)
    time.sleep(0.3)


def assert_key_hidden(session, key):
    texts = ui.field_texts(session)
    require(len(texts) >= 3 and ui.is_empty_key_field(texts[2]),
            '重新打开设置页后 API Key 输入框不应回显已保存密钥')
    require(ui.saved_key_shown(session), '已保存密钥后重新打开设置页应显示“已保存”')
    ui.ui_lacks(session, key, '设置页/无障碍树出现已保存的假密钥')


def configure_target_offline(session, key):
    open_settings_initial(session)
    set_settings_fields_top(session, base=TARGET_BASE, model=TARGET_MODEL, key=key)
    wait_effort_ui(session)
    require(selected_effort(session) == 'default', '目标配置初始应默认选中“默认”')
    require(ui.has_text(session.device, (rc.TARGET_HELPER,), exact=False),
            '目标配置缺少 Helper“模型默认档位为高。”')
    save_settings_robust(session)
    ui.wait_chat_page(session)
    ui.wait_empty(session)


def configure_target_plain(session, key):
    """旧 APK（无思考强度 UI）上保存目标配置，供旧配置升级场景使用。"""
    open_settings_initial(session)
    set_settings_fields_top(session, base=TARGET_BASE, model=TARGET_MODEL, key=key)
    save_settings_robust(session)
    ui.wait_chat_page(session)
    ui.wait_empty(session)


def configure_local(session, base, key):
    open_settings(session)
    set_settings_fields_top(session, base=base, model=TARGET_MODEL, key=key)
    wait_effort_ui(session)
    require(ui.has_text(session.device, (rc.NON_TARGET_HINT,), exact=False),
            '非目标配置缺少“仅 DeepSeek 官方 Flash 支持此设置。”提示')
    require(effort_group_disabled(session), '非目标配置思考强度选项未禁用')
    require(selected_effort(session) == 'default', '非目标配置思考强度应保持默认')
    set_stream_switch(session, True)
    save_settings_robust(session)
    ui.wait_chat_page(session)


def read_convo(session):
    try:
        raw = session.private_read(CONVO_PATH)
    except RuntimeError:
        return None
    try:
        convo = json.loads(raw.decode('utf-8'))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return None
    return convo if isinstance(convo, dict) else None


def wait_convo(session, pairs, timeout=15):
    def look():
        convo = read_convo(session)
        if convo is None:
            return None
        try:
            messages = convo.get('messages')
            require(isinstance(messages, list), '对话文件缺少 messages')
            actual = [(item.get('role'), item.get('text')) for item in messages]
            require(actual == list(pairs), '对话消息与预期不符')
            require('turn' not in convo, '完成轮次后不应保留 turn')
            return convo
        except RuntimeError:
            return None
    return until(look, '对话文件未达到预期已保存状态', timeout)


def wait_turn(session, pairs, error, timeout=15):
    def look():
        convo = read_convo(session)
        if convo is None:
            return None
        try:
            messages = convo.get('messages')
            actual = [(item.get('role'), item.get('text')) for item in messages]
            require(actual == list(pairs), '对话消息与预期不符')
            turn = convo.get('turn')
            require(isinstance(turn, dict), '对话文件缺少 failed turn')
            require(turn.get('state') == 'failed' and turn.get('error') == error,
                    'turn 状态/错误码不符')
            return convo
        except RuntimeError:
            return None
    return until(look, f'对话文件未进入 failed/{error} 状态', timeout)


class NetworkGuard:
    """只对已确认的专用 AVD 记录并临时关闭网络；仅在开始修改后按原状恢复并校验。"""

    KEYS = ('airplane_mode_on', 'wifi_on', 'mobile_data')

    def __init__(self, session, out):
        self.session = session
        self.out = out
        self.original = None
        self.modified = False
        self.state = {'phase': 'not_started', 'modified': False}

    def _get(self, key):
        return self.session.adb('shell', 'settings', 'get', 'global', key,
                                check=False).strip()

    def _put(self, key, value):
        self.session.adb('shell', 'settings', 'put', 'global', key, value, check=False)

    def _assert_dedicated(self):
        # session.prepare 已校验；修改/恢复前再次确认，绝不误动其他设备。
        actual = self.session.adb('shell', 'getprop', 'ro.boot.qemu.avd_name',
                                  check=False).strip()
        require(actual == self.session.avd,
                f'拒绝修改非指定测试 AVD 的网络状态：期望 {self.session.avd}，实际 {actual!r}')

    def _write_state(self, phase, **extra):
        self.state = {
            'phase': phase,
            'modified': self.modified,
            'original': self.original,
            **extra,
        }
        (self.out / 'network-state.json').write_text(
            json.dumps(self.state, ensure_ascii=False, indent=2) + '\n')

    def disable(self):
        self._assert_dedicated()
        original = {key: self._get(key) for key in self.KEYS}
        unknown = {key: value for key, value in original.items()
                   if value not in ('0', '1')}
        if unknown:
            self._write_state('original_unavailable', error=unknown)
            raise RuntimeError(f'无法可靠记录原网络状态（{unknown}），拒绝修改网络')
        self.original = original
        self.modified = True
        self._write_state('modifying')
        self.session.adb('shell', 'cmd', 'connectivity', 'airplane-mode', 'enable',
                         check=False)
        self._put('airplane_mode_on', '1')
        self.session.adb('shell', 'am', 'broadcast', '-a',
                         'android.intent.action.AIRPLANE_MODE', '--ez', 'state', 'true',
                         check=False)
        self.session.adb('shell', 'svc', 'wifi', 'disable', check=False)
        self.session.adb('shell', 'svc', 'data', 'disable', check=False)
        time.sleep(1.5)
        airplane = self._get('airplane_mode_on')
        out = self.session.adb('shell', 'dumpsys', 'connectivity', check=False)
        no_active = ('Active default network: none' in out
                     or 'No active networks' in out
                     or 'Active default network: 0' in out)
        if airplane != '1' or not no_active:
            self._write_state('disable_failed', airplane=airplane)
            raise RuntimeError(
                f'无法确认外网已关闭（airplane={airplane!r}）；不进行目标配置测试')
        self._write_state('disabled', airplane=airplane)

    def restore(self):
        if not self.modified:
            return
        self._assert_dedicated()
        original = self.original
        desired_airplane = original['airplane_mode_on']
        self.session.adb(
            'shell', 'cmd', 'connectivity', 'airplane-mode',
            'enable' if desired_airplane == '1' else 'disable', check=False)
        self._put('airplane_mode_on', desired_airplane)
        self.session.adb(
            'shell', 'am', 'broadcast', '-a', 'android.intent.action.AIRPLANE_MODE',
            '--ez', 'state', 'true' if desired_airplane == '1' else 'false',
            check=False)
        for key, service in (('wifi_on', 'wifi'), ('mobile_data', 'data')):
            self.session.adb(
                'shell', 'svc', service,
                'enable' if original[key] == '1' else 'disable', check=False)
        # 轮询校验恢复结果；不吞掉恢复失败。
        deadline = time.monotonic() + 8
        after = {}
        while time.monotonic() < deadline:
            after = {key: self._get(key) for key in self.KEYS}
            if after == original:
                break
            time.sleep(0.5)
        if after != original:
            self._write_state('restore_failed', after=after)
            raise RuntimeError(
                f'网络恢复校验失败：original={original} after={after}')
        self._write_state('restored', after=after)


class ReasoningRun:
    def __init__(self, session, server, out, key, model):
        self.session = session
        self.server = server
        self.out = out
        self.key = key
        self.model = model
        self.local_base = f'https://127.0.0.1:{server.port}/v1'
        self.prefix = f'mina-effort-{secrets.token_hex(5)}'
        self.saved = []
        self.scenarios = []
        self.counter = 0

    def pass_scenario(self, name):
        self.scenarios.append(name)
        (self.out / 'scenarios.json').write_text(
            json.dumps(self.scenarios, ensure_ascii=False, indent=2) + '\n')
        print(f'PASS 场景：{name}', flush=True)

    def next_user(self, tag):
        self.counter += 1
        return f'{self.prefix}-user-{self.counter}-{tag}'

    def no_request(self, reason, wait=0.6):
        time.sleep(wait)
        require(self.server.count() == 0, f'{reason}时不应发起模型请求')

    def capture(self, name):
        capture(self.session, self.out, name)

    # ---- 目标配置离线 UI（断外网、无目标请求） ---------------------------
    def target_ui(self, *, already_configured=False):
        session = self.session
        if not already_configured:
            configure_target_offline(session, self.key)
        # 目标默认、四档、回读、密钥不回显。
        open_settings(session)
        wait_effort_ui(session)
        require(selected_effort(session) == 'default', '目标配置初始应默认选中“默认”')
        require(ui.has_text(session.device, (rc.TARGET_HELPER,), exact=False),
                '目标配置缺少 Helper“模型默认档位为高。”')
        assert_key_hidden(session, self.key)
        self.capture('target-default')
        for key in ('high', 'low', 'max', 'default'):
            select_effort(session, key)
            save_settings_robust(session)
            ui.wait_chat_page(session)
            open_settings(session)
            effort_readback(session, key)
            assert_key_hidden(session, self.key)
            self.capture(f'target-readback-{key}')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('目标配置离线选择/保存/回读')
        self.pass_scenario('目标配置离线 UI：默认/低/高/最高选择、保存、回读与密钥不回显；'
                           '保存/回读无模型请求')

        # 流式开关保持 + 换模型离开/切回目标后显式 null。
        open_settings(session)
        wait_effort_ui(session)
        select_effort(session, 'high')
        set_stream_switch(session, False)
        save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        effort_readback(session, 'high')
        require(stream_switch_state(session) == 'false', '保存后流式开关应保持关闭')
        set_settings_fields_top(session, model='deepseek-v4-pro')
        wait_effort_ui(session)
        require(ui.has_text(session.device, (rc.NON_TARGET_HINT,), exact=False),
                '换到非目标模型后缺少不可用提示')
        require(effort_group_disabled(session), '非目标模型下思考强度未禁用')
        require(selected_effort(session) == 'default', '换到非目标模型后应回到默认')
        require(stream_switch_state(session) == 'false', '换模型后流式开关不应被改动')
        self.capture('target-switch-away-model')
        set_settings_fields_top(session, model=TARGET_MODEL)
        wait_effort_ui(session)
        require(selected_effort(session) == 'default', '切回目标后应保持默认')
        require(ui.has_text(session.device, (rc.CHANGED_HINT,), exact=False),
                '切回目标后缺少变化提示')
        require(stream_switch_state(session) == 'false', '切回目标后流式开关不应被改动')
        self.capture('target-switch-back-model')
        save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        effort_readback(session, 'default')
        require(stream_switch_state(session) == 'false', '保存后流式开关应保持关闭')
        assert_key_hidden(session, self.key)
        self.capture('target-switch-back-saved')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('目标换模型离开/切回保存')
        self.pass_scenario('换模型离开/切回目标：回到默认并显示变化提示；显式 null 保存、'
                           '流式开关关闭状态保持；无模型请求')

        # 换基础地址路径（非目标）与切回目标的 UI 状态；不保存，离开丢弃编辑。
        open_settings(session)
        set_settings_fields_top(session, base='https://api.deepseek.com/v1')
        wait_effort_ui(session)
        require(ui.has_text(session.device, (rc.NON_TARGET_HINT,), exact=False),
                '换到非目标基础地址后缺少不可用提示')
        require(effort_group_disabled(session), '非目标基础地址下思考强度未禁用')
        require(selected_effort(session) == 'default', '换到非目标基础地址后应回到默认')
        self.capture('target-switch-away-base')
        set_settings_fields_top(session, base=TARGET_BASE)
        wait_effort_ui(session)
        require(selected_effort(session) == 'default', '切回目标基础地址后应保持默认')
        require(ui.has_text(session.device, (rc.CHANGED_HINT,), exact=False),
                '切回目标基础地址后缺少变化提示')
        self.capture('target-switch-back-base')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('目标基础地址编辑/离开')
        self.pass_scenario('换基础地址到非目标路径再切回目标：禁用/提示/默认与变化提示；'
                           '未保存离开丢弃编辑、无模型请求')

        # 保存失败保留输入与旧设置文件。
        open_settings(session)
        old_hash = hashlib.sha256(session.private_read(SETTINGS_PATH)).hexdigest()
        set_settings_fields_top(session, base='not-a-url')
        save_settings_expect_failure(session)
        scroll_settings_top(session)
        texts = ui.field_texts(session)
        require(texts and texts[0] == 'not-a-url', '保存失败后应保留无效基础地址输入')
        require(hashlib.sha256(session.private_read(SETTINGS_PATH)).hexdigest() == old_hash,
                '保存失败后旧设置文件不应改变')
        self.capture('target-save-failure')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        open_settings(session)
        scroll_settings_top(session)
        require(ui.field_texts(session)[0] == TARGET_BASE, '离开失败编辑后应保留旧基础地址')
        effort_readback(session, 'default')
        assert_key_hidden(session, self.key)
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('目标配置保存失败')
        self.pass_scenario('保存失败：保留输入、旧设置文件不变、仍停留设置页；离开后旧配置完好；'
                           '无模型请求')

    # ---- 本地回环假服务：非目标请求矩阵/400-422/超限/reasoning_content ----
    def configure_local_and_check(self):
        session = self.session
        configure_local(session, self.local_base, self.key)
        open_settings(session)
        wait_effort_ui(session)
        require(ui.has_text(session.device, (rc.NON_TARGET_HINT,), exact=False),
                '非目标本地配置缺少不可用提示')
        require(effort_group_disabled(session), '非目标本地配置思考强度未禁用')
        require(selected_effort(session) == 'default', '非目标本地配置思考强度应保持默认')
        assert_key_hidden(session, self.key)
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.pass_scenario('非目标本地回环配置：思考强度禁用/默认/提示；密钥不回显；'
                           '保存设置无模型请求')

    def send(self, user, *, stream, script=None, json_payload=None):
        mark = self.server.mark()
        self.server.expect(stream=stream, reasoning_effort=None)
        if script is not None:
            self.server.respond_sse_script(script)
        else:
            self.server.respond_json(json_payload)
        ui.send_message(self.session, user)
        record = self.server.wait_for_request(mark, timeout=20)
        require(not record.violations, f'假服务请求校验失败：{record.violations}')
        require(record.authorization == f'Bearer {self.key}', 'Authorization 不符')
        require(record.json.get('model') == self.model, '请求 model 不符')
        require(record.json.get('stream') is stream, '请求 stream 不符')
        require('reasoning_effort' not in record.json, '非目标请求不应发送 reasoning_effort')
        expected = [{'role': role, 'content': text} for role, text in self.saved]
        expected.append({'role': 'user', 'content': user})
        require(record.messages() == expected, '请求 messages/上下文不符')
        require(self.key not in record.body_text and self.key not in record.path,
                '假密钥出现在请求正文/URL')
        return mark, record

    def retry(self, user, *, stream, script=None, json_payload=None):
        mark = self.server.mark()
        self.server.expect(stream=stream, reasoning_effort=None)
        if script is not None:
            self.server.respond_sse_script(script)
        else:
            self.server.respond_json(json_payload)
        deadline = time.monotonic() + 20
        record = None
        while time.monotonic() < deadline:
            if self.server.count() > mark:
                record = self.server.wait_for_request(mark, timeout=2)
                break
            try:
                node = ui._find_chat_text(self.session, ('重试',), True, 3,
                                          '未找到可见重试按钮', require_full=True)
                self.session.device.click(*node_center(node))
            except Exception:
                pass
            try:
                record = self.server.wait_for_request(mark, timeout=3)
                break
            except TimeoutError:
                continue
        if record is None:
            raise TimeoutError('点击重试后假服务未收到请求')
        require(not record.violations, f'假服务请求校验失败：{record.violations}')
        require('reasoning_effort' not in record.json, '非目标重试不应发送 reasoning_effort')
        require(self.server.count() == mark + 1, '手动重试出现额外请求')
        return mark, record

    def non_target_requests(self):
        session = self.session
        # 流式开启、目标档位不可用：reasoning_content 不展示/不保存。
        user = self.next_user('local-stream')
        reply = f'{self.prefix}-local-content'
        hidden = f'{self.prefix}-hidden-reasoning'
        script = rc.target_sse_script(self.model, reply, reasoning=hidden)
        mark, record = self.send(user, stream=True, script=script)
        ui.wait_contains(session, reply, timeout=20, reason='本地流式回复未显示')
        ui.ui_lacks(session, hidden, 'reasoning_content 出现在界面/无障碍树')
        self.capture('local-stream-reply')
        self.wait_convo([('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('非目标本地流式请求：不带 reasoning_effort；reasoning_content '
                           '不展示、不保存；内容完整保存')

        # 关闭流式（#8 开关）后的非流式请求。
        open_settings(session)
        set_stream_switch(session, False)
        save_settings_robust(session)
        ui.wait_chat_page(session)
        user = self.next_user('local-json')
        reply = f'{self.prefix}-local-json-reply'
        mark, _ = self.send(user, stream=False,
                            json_payload=rc.target_json_completion(self.model, reply,
                                                                   reasoning=hidden))
        ui.wait_contains(session, reply, timeout=15, reason='本地非流式回复未显示')
        ui.ui_lacks(session, hidden, 'reasoning_content 出现在非流式界面')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('非目标本地非流式请求（#8 开关关闭）：不带 reasoning_effort；'
                           'stream:false 完整 JSON 保存；reasoning_content 不展示')
        open_settings(session)
        set_stream_switch(session, True)
        save_settings_robust(session)
        ui.wait_chat_page(session)

        # 400/422 单请求、不自动重试；手动重试使用当前配置。
        for status in rc.REJECTION_STATUSES:
            user = self.next_user(f'local-{status}')
            mark = self.server.mark()
            self.server.expect(stream=True, reasoning_effort=None)
            self.server.respond_status(status, rc.REJECTION_BODY)
            ui.send_message(session, user)
            record = self.server.wait_for_request(mark, timeout=20)
            require(not record.violations, f'{status} 请求校验失败：{record.violations}')
            require('reasoning_effort' not in record.json, '非目标拒绝请求不应带档位')
            ui.wait_hint(session, REJECTED_HINTS, f'{status} 未显示固定拒绝文案', timeout=12)
            self.wait_turn(self.saved + [('user', user)], 'rejected')
            time.sleep(0.6)
            require(self.server.count() == mark + 1,
                    f'{status} 拒绝后出现自动二次请求')
            reply = f'{self.prefix}-retry-{status}'
            script = rc.target_sse_script(self.model, reply)
            mark2, _ = self.retry(user, stream=True, script=script)
            ui.wait_contains(session, reply, timeout=20, reason=f'{status} 后重试未显示回复')
            self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
            self.server.wait_for_request_completed(mark2, timeout=10)
            self.saved.extend([('user', user), ('assistant', reply)])
            self.pass_scenario(f'非目标本地 {status} 拒绝：rejected、仅一条请求、无自动去参/'
                               '重试/改设置；手动重试使用当前配置成功')

        # 非目标超限：too_large 不保存、不自动重发；重试成功。
        user = self.next_user('local-limit')
        mark, _ = self.send(user, stream=True,
                            script=sc.single_frame_over_limit_script(self.model))
        ui.wait_hint(session, TOO_LARGE_HINTS, '本地超限未显示固定失败文案', timeout=20)
        self.wait_turn(self.saved + [('user', user)], 'too_large')
        time.sleep(0.6)
        require(self.server.count() == mark + 1, '本地超限失败后出现自动二次请求')
        reply = f'{self.prefix}-retry-limit'
        mark2, _ = self.retry(user, stream=True,
                              script=rc.target_sse_script(self.model, reply))
        ui.wait_contains(session, reply, timeout=20, reason='本地超限后重试未显示回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('非目标本地超限（单帧>64KiB）：too_large 不保存、不自动重发；'
                           '手动重试成功')

    def check_privacy(self):
        session = self.session
        settings = session.private_read(SETTINGS_PATH)
        require(self.key.encode() not in settings, '设置文件包含假密钥明文')
        convo = read_convo(session) or {}
        require(self.key not in json.dumps(convo, ensure_ascii=False), '对话文件包含假密钥')
        ui.ui_lacks(session, self.key, '界面/无障碍树出现假密钥')
        self.pass_scenario('假密钥不在设置文件明文/对话文件/界面无障碍树中')

    def wait_convo(self, pairs, timeout=15):
        return wait_convo(self.session, pairs, timeout=timeout)

    def wait_turn(self, pairs, error, timeout=15):
        return wait_turn(self.session, pairs, error, timeout=timeout)

    # ---- 旧配置升级（可选 --old-apk） -------------------------------------
    def prepare_old_config(self, old_apk):
        session = self.session
        old_apk = Path(old_apk)
        require(old_apk.is_file(), f'旧配置测试 APK 不存在：{old_apk}')
        session.adb('uninstall', PKG, check=False)
        require('Success' in session.adb('install', str(old_apk), timeout=120),
                '安装旧配置测试 APK 失败')
        session.launch()
        ui.wait_unconfigured(session)
        configure_target_plain(session, self.key)
        require('Success' in session.adb('install', '-r', str(session.apk), timeout=120),
                '旧配置数据上覆盖安装新 APK 失败')
        session.launch()
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        ui.wait_chat_page(session)
        open_settings(session)
        scroll_settings_top(session)
        texts = ui.field_texts(session)
        require(texts[0] == TARGET_BASE and texts[1] == TARGET_MODEL,
                '旧配置升级后基础地址/模型名未保留')
        assert_key_hidden(session, self.key)
        wait_effort_ui(session)
        require(selected_effort(session) == 'default', '旧配置缺字段升级后思考强度应为默认')
        self.capture('old-config-upgraded')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('旧配置升级/回读')
        self.pass_scenario('旧配置（旧 APK 无思考强度字段）升级：基础地址/模型/密钥保留，'
                           '思考强度按默认读取，无模型请求')

    def run(self, *, old_apk=None):
        if old_apk:
            self.prepare_old_config(old_apk)
        self.target_ui(already_configured=bool(old_apk))
        self.configure_local_and_check()
        self.non_target_requests()
        self.check_privacy()
        return self.scenarios


def validate_materials(chat_dir):
    for name in ('ca.pem', 'server.pem', 'server.key'):
        require((chat_dir / name).is_file(),
                f'缺少测试材料 {chat_dir / name}；先运行 bash tests/device/setup_test_chat.sh')
    require(DEBUG_CA.is_file(), f'缺少调试 CA 资源：{DEBUG_CA}')
    require(DEBUG_CA.read_bytes() == (chat_dir / 'ca.pem').read_bytes(),
            '调试资源 CA 与本地测试 CA 不一致；运行 bash tests/device/setup_test_chat.sh 同步')


def execute(apk, out, serial, avd, chat_dir, old_apk=None):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} 思考强度设备验收 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    key = 'sk-mina-test-effort-' + secrets.token_urlsafe(24)
    model = TARGET_MODEL
    status = 'FAIL'
    failure = None
    scenarios = []
    server = None
    guard = None
    try:
        session.prepare(uninstall=True)
        guard = NetworkGuard(session, out)
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        server = FakeChatServer(chat_dir / 'server.pem', chat_dir / 'server.key',
                                key, model).start()
        session.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
        session.launch()
        ui.wait_chat_page(session)
        guard.disable()
        (out / 'network-off.txt').write_text(
            session.adb('shell', 'dumpsys', 'connectivity', check=False) + '\n')
        run = ReasoningRun(session, server, out, key, model)
        scenarios = run.run(old_apk=old_apk)
        session.collect_logs()
        session.verify_clean()
        require(key not in session.logs, 'logcat 出现假密钥')
        require(session.private_read(OLD_SAVE_PATH) == OLD_SAVE,
                '旧 2048 存档在思考强度验收后发生变化')
        status = 'PASS'
    except Exception as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
        restore_error = None
        if guard is not None and guard.modified:
            try:
                guard.restore()
            except Exception as error:
                restore_error = error
                if failure is None:
                    failure = error
                    status = 'FAIL'
                print(f'ERROR 网络恢复失败：{error}', file=sys.stderr)
        elif guard is not None and guard.state.get('phase') == 'not_started':
            guard._write_state('unchanged')
        if server is not None:
            try:
                session.adb('reverse', '--remove', f'tcp:{server.port}', check=False)
            except Exception:
                pass
            (out / 'requests.json').write_text(
                json.dumps(server.evidence(), ensure_ascii=False, indent=2) + '\n')
            server.close()
        if not (out / 'process.log').exists():
            try:
                session.collect_logs()
            except Exception as error:
                print(f'WARN 收集进程日志失败：{error}', file=sys.stderr)
        network_state = guard.state if guard is not None else {
            'phase': 'not_created', 'modified': False}
        session.write_summary(status, failure, {
            'scenarios': scenarios,
            'targetRequestMatrixDevice': 'NOT RUN: target requests are not sent on device; covered by Rust/Kotlin implementation tests and listed as device-uncovered in PR',
            'targetConfigOffline': True,
            'network': network_state,
            'externalNetworkDisabled': network_state.get('phase') == 'disabled',
            'externalNetworkRestored': (
                network_state.get('phase') == 'restored'
                if network_state.get('modified') else None),
            'restoreError': str(restore_error) if restore_error is not None else None,
            'oldSaveSha256': hashlib.sha256(OLD_SAVE).hexdigest(),
        })
        if restore_error is not None and failure is restore_error:
            raise restore_error
    print(f'PASS {digest} 思考强度验收（{len(scenarios)} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--test-chat', type=Path, default=None)
    parser.add_argument('--old-apk', type=Path, default=None,
                        help='旧版（无思考强度）调试 APK，用于旧配置升级设备场景；可选')
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）')
    require(args.apk.is_file(), f'APK 不存在：{args.apk}')
    chat_dir = args.test_chat or Path(os.environ.get('MINA_TEST_CHAT') or DEFAULT_TEST_CHAT)
    chat_dir = chat_dir.expanduser().resolve()
    validate_materials(chat_dir)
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
        out = Path(tempfile.mkdtemp(prefix='reasoning-', dir=artifacts))
        execute(args.apk, out, serial, avd, chat_dir, args.old_apk)


if __name__ == '__main__':
    main()

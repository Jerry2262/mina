"""#11 角色设定设备验收（专用自动化 AVD；目标配置离线 UI + 本地回环非目标请求）。

测试边界：
- 设备关闭外网；目标配置只做离线设置 UI（角色字段保存/回读/修改/清空/校验错误/
  失败保留输入/旧文件/#8/#10 同页原子保存/换源换模型角色保留），不向官方地址发请求；
- 非目标配置只连接本机 adb reverse 暴露的 127.0.0.1 假服务，验证 role 作为
  messages 首位 system、空/全空白省略、与 stream 组合、手动重试使用当前角色、
  角色不进入历史/日志/诊断/备份；
- 目标配置请求矩阵（role × stream × reasoning_effort 等）不在设备执行，由实现侧
  Rust/Kotlin 测试覆盖，设备侧单列未覆盖；
- 不修改 AVD 系统信任、hosts、产品/调试包网络配置；结束后恢复网络并关闭由外层处理。

首次在设备上运行需按实际设置页 DOM 校准字段/按钮/提示定位。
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
from harness import (PKG, Session, find_text_node, node_bounds, node_center,
                     open_more_menu, pkg_nodes, require, sha256, until)
import chat_ui as ui
import reasoning as base
import role_cases as rc

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
DEFAULT_TEST_CHAT = ROOT / '.local/test-chat'
DEBUG_CA = ROOT / 'android/app/src/debug/res/raw/mina_test_ca.pem'
LOCK_TIMEOUT = 900
CONVO_PATH = 'no_backup/chat/conversation.v1.json'
SETTINGS_PATH = 'no_backup/chat/settings.bin'
EVENTS_PATH = 'no_backup/events.json'
OLD_SAVE_PATH = 'files/mina_save_v1.json'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')

TARGET_BASE = base.TARGET_BASE
TARGET_MODEL = base.TARGET_MODEL
ROLE_LABEL = rc.ROLE_LABEL
REJECTED_HINTS = base.REJECTED_HINTS
SERVER_ERROR_HINTS = ui.ERROR_SERVER_HINTS


def _field_nodes(session):
    nodes = pkg_nodes(session.device)
    edits = [node for node in nodes if (node.get('class') or '').endswith('EditText')]
    return nodes, edits


def _field_for_label(session, label):
    nodes = pkg_nodes(session.device)
    start = None
    for index, node in enumerate(nodes):
        if any((node.get(attr) or '').strip() == label
               for attr in ('text', 'content-desc')):
            start = index
            break
    if start is None:
        return None
    for node in nodes[start + 1:]:
        if (node.get('class') or '').endswith('EditText'):
            return node
    return None


def _field_visible(session, label):
    node = _field_for_label(session, label)
    if node is None:
        return None
    bounds = node_bounds(node)
    if bounds[2] <= bounds[0] or bounds[3] <= bounds[1]:
        return None
    web = base._webview_bounds(session.device)
    if web is not None:
        cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
        if not (web[0] <= cx <= web[2] and web[1] <= cy <= web[3]):
            return None
    return node, bounds


def scroll_to_field(session, label, max_swipes=10):
    for _ in range(max_swipes + 1):
        found = _field_visible(session, label)
        if found is not None:
            return found
        node = _field_for_label(session, label)
        if node is not None:
            bounds = node_bounds(node)
            web = base._webview_bounds(session.device)
            if web is not None and (bounds[1] + bounds[3]) // 2 < web[1]:
                base._swipe_settings_up(session)
                continue
        base._swipe_settings_down(session)
    raise RuntimeError(f'设置页滚动后未找到字段：{label}')


def _paste_field(session, label, value):
    device = session.device
    node, _ = scroll_to_field(session, label)
    device.click(*node_center(node))
    time.sleep(0.2)
    try:
        device.set_clipboard(value)
        try:
            device.jsonrpc.pasteClipboard()
        except Exception:
            pass
        time.sleep(0.4)
    finally:
        try:
            device.set_clipboard('')
        except Exception:
            pass
    current = _field_text(session, label)
    if current != value:
        device.click(*node_center(node))
        time.sleep(0.2)
        device.send_keys(value, clear=True)
        time.sleep(0.4)
        current = _field_text(session, label)
    require(current == value, f'字段未接受输入：{label}')


def _field_text(session, label):
    node = _field_for_label(session, label)
    return (node.get('text') or '') if node is not None else None


def set_field(session, label, value):
    node, _ = scroll_to_field(session, label)
    nodes, edits = _field_nodes(session)
    target = _field_for_label(session, label)
    if target is None:
        raise RuntimeError(f'字段不存在：{label}')
    index = next((i for i, item in enumerate(edits)
                  if item.get('bounds') == target.get('bounds')
                  and item.get('class') == target.get('class')), None)
    device = session.device
    if index is not None:
        try:
            device(className='android.widget.EditText', instance=index).set_text(value)
            time.sleep(0.25)
        except Exception:
            pass
    if _field_text(session, label) != value:
        if len(value) > 200 or label == ROLE_LABEL:
            _paste_field(session, label, value)
        else:
            device.click(*node_center(node))
            time.sleep(0.2)
            device.send_keys(value, clear=True)
            time.sleep(0.3)
    require(_field_text(session, label) == value,
            f'字段未接受输入（期望长度 {len(value)}，实际长度 '
            f'{len(_field_text(session, label) or "")}）：{label}')
    ui.hide_keyboard_if_shown(session)
    time.sleep(0.25)


def open_settings_initial(session):
    if ui.has_text(session.device, ('去设置', '打开设置')):
        node = find_text_node(session.device, ('去设置', '打开设置'), timeout=10)
        session.device.click(*node_center(node))
    else:
        open_settings(session)
        return
    until(lambda: _field_for_label(session, '基础地址') is not None,
          '设置页未出现基础地址字段', 10)
    base.scroll_settings_top(session)


def open_settings(session):
    settings, _ = open_more_menu(session.device)
    require(settings.get('enabled') != 'false', '“设置”菜单项当前不可用')
    session.device.click(*node_center(settings))
    until(lambda: _field_for_label(session, '基础地址') is not None,
          '设置页未出现基础地址字段', 10)
    base.scroll_settings_top(session)


def wait_role_ui(session, timeout=10):
    base.ensure_settings_visible(session, ROLE_LABEL, exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        node = _field_for_label(session, ROLE_LABEL)
        if node is not None:
            return node
        time.sleep(0.2)
    raise TimeoutError('角色设定文本域未出现')


def role_readback(session, expected):
    scroll_to_field(session, ROLE_LABEL)
    actual = _field_text(session, ROLE_LABEL)
    require(actual == expected,
            f'角色设定回读不符：期望长度 {len(expected)}，实际长度 {len(actual or "")}')


def role_text(session):
    scroll_to_field(session, ROLE_LABEL)
    return _field_text(session, ROLE_LABEL) or ''


def configure_target(session, key, role=None):
    open_settings_initial(session)
    set_field(session, '基础地址', TARGET_BASE)
    set_field(session, '模型名', TARGET_MODEL)
    set_field(session, 'API Key', key)
    wait_role_ui(session)
    if role is not None:
        set_field(session, ROLE_LABEL, role)
    base.save_settings_robust(session)
    ui.wait_chat_page(session)
    ui.wait_empty(session)


def configure_target_old(session, key):
    open_settings_initial(session)
    set_field(session, '基础地址', TARGET_BASE)
    set_field(session, '模型名', TARGET_MODEL)
    set_field(session, 'API Key', key)
    base.save_settings_robust(session)
    ui.wait_chat_page(session)
    ui.wait_empty(session)


def configure_local(session, base_url, key, role=None):
    open_settings(session)
    set_field(session, '基础地址', base_url)
    set_field(session, '模型名', TARGET_MODEL)
    set_field(session, 'API Key', key)
    base.wait_effort_ui(session)
    require(ui.has_text(session.device, ('仅 DeepSeek 官方 Flash 支持此设置。',),
                        exact=False),
            '非目标配置缺少思考强度不可用提示')
    require(base.effort_group_disabled(session), '非目标配置思考强度选项未禁用')
    if role is not None:
        set_field(session, ROLE_LABEL, role)
    base.set_stream_switch(session, True)
    base.save_settings_robust(session)
    ui.wait_chat_page(session)


def label_order(session):
    labels = ('基础地址', '模型名', 'API Key', '思考强度', '流式输出',
              '角色设定', '保存')
    base.scroll_settings_top(session)
    seen = {}
    for _ in range(10):
        nodes = pkg_nodes(session.device)
        for index, node in enumerate(nodes):
            for attr in ('text', 'content-desc'):
                text = (node.get(attr) or '').strip()
                if text in labels and text not in seen:
                    seen[text] = (len(seen), index)
        if len(seen) == len(labels):
            break
        base._swipe_settings_down(session)
    return [label for label, _ in sorted(seen.items(), key=lambda item: item[1])]


def read_optional_private_file(session, relative):
    """区分文件不存在与读取失败；存在但读取失败必须抛出，不得用空内容判通过。"""
    files = session.private_list()
    if relative not in files:
        return None
    try:
        return session.private_read(relative)
    except RuntimeError as error:
        raise RuntimeError(
            f'私有文件存在但读取失败，不能判通过：{relative}') from error


class RoleRun:
    def __init__(self, session, server, out, key, model):
        self.session = session
        self.server = server
        self.out = out
        self.key = key
        self.model = model
        self.local_base = f'https://127.0.0.1:{server.port}/v1'
        self.prefix = f'mina-role-{secrets.token_hex(5)}'
        self.role_marker = f'角色-{self.prefix}-私密'
        self.saved = []
        self.scenarios = []
        self.counter = 0
        self.privacy_scope = {}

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
        base.capture(self.session, self.out, name)

    def assert_key_hidden(self):
        base.assert_key_hidden(self.session, self.key)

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
        configure_target_old(session, self.key)
        require('Success' in session.adb('install', '-r', str(session.apk), timeout=120),
                '旧配置数据上覆盖安装新 APK 失败')
        session.launch()
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        ui.wait_chat_page(session)
        open_settings(session)
        require(_field_text(session, '基础地址') == TARGET_BASE,
                '旧配置升级后基础地址未保留')
        require(_field_text(session, '模型名') == TARGET_MODEL,
                '旧配置升级后模型名未保留')
        self.assert_key_hidden()
        wait_role_ui(session)
        require(role_text(session) == '', '旧配置无角色字段升级后角色应为空')
        self.capture('old-config-role-empty')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.no_request('旧配置升级/回读')
        self.pass_scenario('旧配置升级：基础地址/模型/密钥保留，角色字段为空，无模型请求')

    # ---- 目标配置离线 UI（断外网） ---------------------------------------
    def target_ui(self, *, already_configured=False):
        session = self.session
        if not already_configured:
            configure_target(session, self.key)
        open_settings(session)
        wait_role_ui(session)
        require(role_text(session) == '', '目标配置初始角色应为空')
        # 角色文本域位于页面下方，辅助说明/字数提示在其下方；向下滚动后核对。
        base._swipe_settings_down(session)
        time.sleep(0.4)
        require(ui.has_text(session.device, (rc.ROLE_HELPER,), exact=False),
                '角色字段缺少辅助说明')
        require(ui.has_text(session.device, (rc.ROLE_COUNT_HINT,), exact=False),
                '角色字段缺少“最多 2000 字”提示')
        self.assert_key_hidden()
        order = label_order(session)
        require(order == ['基础地址', '模型名', 'API Key', '思考强度', '流式输出',
                          '角色设定', '保存'],
                f'设置页字段顺序不符：{order}')
        self.capture('target-role-empty')
        self.no_request('目标配置打开设置/角色为空')

        # 保存/回读/修改/清空/全空白清空。
        wait_role_ui(session)
        set_field(session, ROLE_LABEL, '  ' + self.role_marker + '\n  第二行  ')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, self.role_marker + '\n  第二行')
        self.assert_key_hidden()
        self.capture('target-role-saved')
        self.no_request('角色保存/回读')
        set_field(session, ROLE_LABEL, '修改后的角色')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, '修改后的角色')
        set_field(session, ROLE_LABEL, '')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, '')
        set_field(session, ROLE_LABEL, ' \n\t ')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, '')
        self.no_request('角色修改/清空/全空白保存')
        self.pass_scenario('目标离线 UI：角色保存/回读/修改/清空/全空白清空；'
                           '辅助说明/字数提示/密钥不回显；无模型请求')

        # 与 #10 思考强度、#8 流式同页原子保存 + 换模型保留角色。
        wait_role_ui(session)
        set_field(session, ROLE_LABEL, '组合角色')
        base.select_effort(session, 'high')
        base.set_stream_switch(session, False)
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        base.effort_readback(session, 'high')
        require(base.stream_switch_state(session) == 'false', '流式开关未保持关闭')
        role_readback(session, '组合角色')
        self.assert_key_hidden()
        self.capture('target-role-combined')
        self.no_request('角色与思考强度/流式同页保存')
        set_field(session, '模型名', 'deepseek-v4-pro')
        base.wait_effort_ui(session)
        require(base.effort_group_disabled(session), '换模型后思考强度未禁用')
        role_readback(session, '组合角色')
        self.capture('target-role-nontarget-model')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, '组合角色')
        self.no_request('换模型保留角色')
        self.pass_scenario('与 #10/#8 同页原子保存；换模型（非目标）后角色仍可编辑/保留；'
                           '无模型请求')

        # 角色校验：2000 字边界、超长、非法控制字符、长度优先、失败保留输入/旧文件。
        wait_role_ui(session)
        exact = '你' * rc.MAX_ROLE_CHARS
        set_field(session, ROLE_LABEL, exact)
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, exact)
        self.capture('target-role-2000')
        self.no_request('角色 2000 字边界保存')
        old_hash = hashlib.sha256(session.private_read(SETTINGS_PATH)).hexdigest()
        over = exact + 'a'
        set_field(session, ROLE_LABEL, over)
        base.save_settings_expect_failure(session)
        require(ui.has_text(session.device, (rc.ROLE_TOO_LONG_TEXT,), exact=False),
                '角色超长未显示固定错误文案')
        require(role_text(session) == over, '角色超长保存失败后未保留输入')
        require(hashlib.sha256(session.private_read(SETTINGS_PATH)).hexdigest() == old_hash,
                '角色超长保存失败后旧设置文件改变')
        self.capture('target-role-too-long')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, exact)
        # ASCII 控制字符会被输入通道转换为“.”；使用可原样写入的 C1 控制字符
        # U+0085（NEL），产品校验应返回 role_invalid。
        invalid = '角色\u0085控制'
        set_field(session, ROLE_LABEL, invalid)
        base.save_settings_expect_failure(session)
        require(ui.has_text(session.device, (rc.ROLE_INVALID_TEXT,), exact=False),
                '角色非法控制字符未显示固定错误文案')
        require(role_text(session) == invalid, '角色非法字符保存失败后未保留输入')
        require(hashlib.sha256(session.private_read(SETTINGS_PATH)).hexdigest() == old_hash,
                '角色非法字符保存失败后旧设置文件改变')
        self.capture('target-role-invalid')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, exact)
        self.no_request('角色校验失败')
        self.pass_scenario('角色 2000 字边界可保存回读；超长/非法控制字符显示固定错误文案、'
                           '保留输入、旧设置文件不变、无模型请求')

        # 清空角色为后续非目标请求准备（保持目标配置/密钥/角色已保存状态）。
        set_field(session, ROLE_LABEL, '')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        open_settings(session)
        role_readback(session, '')
        self.no_request('清空角色保存')
        ui.leave_settings(session)
        ui.wait_chat_page(session)

    # ---- 本地回环非目标请求：system 首位、空省略、流式、重试当前角色 ------
    def send(self, user, *, stream, role, script=None, json_payload=None):
        mark = self.server.mark()
        self.server.expect(stream=stream, reasoning_effort=None, role_prompt=role)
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
        require('reasoning_effort' not in record.json,
                '非目标请求不应发送 reasoning_effort')
        messages = record.json.get('messages', [])
        normalized = rc.normalized_role(role)
        expected = [{'role': role_name, 'content': text}
                    for role_name, text in self.saved]
        expected.append({'role': 'user', 'content': user})
        if normalized:
            expected.insert(0, {'role': 'system', 'content': normalized})
        require(messages == expected, '请求 messages 与预期 system/用户消息不符')
        require(self.key not in record.body_text and self.key not in record.path,
                '假密钥出现在请求正文/URL')
        return mark, record

    def retry(self, user, *, stream, role, script=None, json_payload=None):
        mark = self.server.mark()
        self.server.expect(stream=stream, reasoning_effort=None, role_prompt=role)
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
        require(self.server.count() == mark + 1, '手动重试出现额外请求')
        expected = [{'role': role_name, 'content': text}
                    for role_name, text in self.saved]
        expected.append({'role': 'user', 'content': user})
        normalized = rc.normalized_role(role)
        if normalized:
            expected.insert(0, {'role': 'system', 'content': normalized})
        require(record.json.get('messages', []) == expected,
                '手动重试未使用当前角色或重复用户消息')
        return mark, record

    def local_requests(self):
        session = self.session
        configure_local(session, self.local_base, self.key, role='本地角色')
        open_settings(session)
        wait_role_ui(session)
        role_readback(session, '本地角色')
        self.assert_key_hidden()
        self.capture('local-role-config')
        ui.leave_settings(session)
        ui.wait_chat_page(session)
        self.pass_scenario('非目标本地配置：角色字段仍可编辑/回读；思考强度禁用；无模型请求')

        # 流式开启 + 角色 system 首位；reasoning_content 不展示。
        user = self.next_user('local-role-stream')
        reply = f'{self.prefix}-local-role-content'
        hidden = f'{self.prefix}-hidden-reasoning'
        mark, record = self.send(user, stream=True, role='本地角色',
                                 script=rc.reply_sse(self.model, reply, reasoning=hidden))
        ui.wait_contains(session, reply, timeout=20, reason='本地流式角色回复未显示')
        ui.ui_lacks(session, hidden, 'reasoning_content 出现在界面/无障碍树')
        self.wait_convo([('user', user), ('assistant', reply)])
        convo = base.read_convo(session)
        convo_text = json.dumps(convo, ensure_ascii=False)
        require('本地角色' not in convo_text and '"system"' not in convo_text,
                '角色文本/system 消息进入了对话历史')
        require(hidden not in convo_text, 'reasoning_content 进入对话历史')
        self.capture('local-role-stream')
        self.server.wait_for_request_completed(mark, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('非目标本地流式：首位 system 角色准确、空/上下文不变；'
                           '角色不进入历史；reasoning_content 不展示不保存')

        # 流式关闭 + 角色；空角色省略 system。
        open_settings(session)
        base.set_stream_switch(session, False)
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        user = self.next_user('local-role-json')
        reply = f'{self.prefix}-local-role-json'
        mark, _ = self.send(user, stream=False, role='本地角色',
                            json_payload=rc.reply_json(self.model, reply))
        ui.wait_contains(session, reply, timeout=15, reason='本地非流式角色回复未显示')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        open_settings(session)
        set_field(session, ROLE_LABEL, '')
        base.set_stream_switch(session, True)
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        user = self.next_user('local-role-empty')
        reply = f'{self.prefix}-local-role-empty'
        mark, _ = self.send(user, stream=True, role=None,
                            script=rc.reply_sse(self.model, reply))
        ui.wait_contains(session, reply, timeout=20, reason='空角色回复未显示')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('非目标非流式角色请求；清空角色后请求省略 system 且结构恢复')

        # 手动重试使用当前角色。
        open_settings(session)
        set_field(session, ROLE_LABEL, '角色A')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        user = self.next_user('local-role-retry')
        mark = self.server.mark()
        self.server.expect(stream=True, reasoning_effort=None, role_prompt='角色A')
        self.server.respond_status(500, '{"error":"fake"}')
        ui.send_message(session, user)
        record = self.server.wait_for_request(mark, timeout=20)
        require(not record.violations, f'失败请求校验失败：{record.violations}')
        ui.wait_hint(session, SERVER_ERROR_HINTS, '角色请求失败未显示固定失败文案',
                     timeout=12)
        self.wait_turn(self.saved + [('user', user)], 'server')
        time.sleep(0.6)
        require(self.server.count() == mark + 1, '失败后出现自动二次请求')
        open_settings(session)
        set_field(session, ROLE_LABEL, '角色B')
        base.save_settings_robust(session)
        ui.wait_chat_page(session)
        reply = f'{self.prefix}-retry-role-b'
        mark2, _ = self.retry(user, stream=True, role='角色B',
                              script=rc.reply_sse(self.model, reply))
        ui.wait_contains(session, reply, timeout=20, reason='修改角色后重试未显示回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('失败后手动重试使用当前角色（角色B）、复用同一用户消息、'
                           '不自动重试/不重复请求')

    def wait_convo(self, pairs, timeout=15):
        return base.wait_convo(self.session, pairs, timeout=timeout)

    def wait_turn(self, pairs, error, timeout=15):
        return base.wait_turn(self.session, pairs, error, timeout=timeout)

    def privacy_check(self):
        session = self.session
        scope = {}
        settings = session.private_read(SETTINGS_PATH)
        key_in_settings = self.key.encode() in settings
        role_in_settings = self.role_marker.encode() in settings
        require(not key_in_settings, '设置文件包含假密钥明文')
        require(not role_in_settings, '设置文件包含角色正文明文')
        scope['settingsFile'] = {
            'checked': True, 'path': SETTINGS_PATH,
            'keyPlaintextFound': key_in_settings,
            'roleMarkerPlaintextFound': role_in_settings,
        }
        files = session.private_list()
        require(CONVO_PATH in files, '对话文件不存在，不能判通过')
        try:
            convo = json.loads(session.private_read(CONVO_PATH).decode('utf-8'))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise RuntimeError('对话文件存在但无法解析，不能判通过') from error
        convo_text = json.dumps(convo, ensure_ascii=False)
        key_in_convo = self.key in convo_text
        role_in_convo = self.role_marker in convo_text
        system_in_convo = '"system"' in convo_text
        require(not key_in_convo and not role_in_convo,
                '对话文件包含假密钥或角色正文')
        require(not system_in_convo, '对话文件包含 system 消息')
        scope['conversationFile'] = {
            'checked': True, 'path': CONVO_PATH,
            'keyFound': key_in_convo,
            'roleMarkerFound': role_in_convo,
            'systemRoleFound': system_in_convo,
        }
        events = read_optional_private_file(session, EVENTS_PATH)
        if events is None:
            scope['eventsFile'] = {
                'checked': True, 'path': EVENTS_PATH, 'status': 'absent',
                'note': '事件文件尚不存在；未据此推断事件内容',
            }
        else:
            key_in_events = self.key.encode() in events
            role_in_events = self.role_marker.encode() in events
            require(not role_in_events, '诊断事件包含角色正文')
            require(not key_in_events, '诊断事件包含假密钥')
            scope['eventsFile'] = {
                'checked': True, 'path': EVENTS_PATH, 'status': 'read',
                'keyFound': key_in_events,
                'roleMarkerFound': role_in_events,
            }
        role_hits = session.private_grep_files(self.role_marker)
        key_hits = session.private_grep_files(self.key)
        require(not role_hits, f'应用私有文件包含角色正文：{role_hits}')
        require(not key_hits, f'应用私有文件包含假密钥：{key_hits}')
        scope['appPrivateFiles'] = {
            'checked': True, 'roleMarkerHits': role_hits, 'keyHits': key_hits,
        }
        # 角色在设置页可见是预期；这里只断言已清除的历史角色标记与假 Key 不在当前聊天界面。
        ui.ui_lacks(session, self.role_marker, '聊天界面/无障碍树出现已清除的角色正文')
        ui.ui_lacks(session, self.key, '聊天界面/无障碍树出现假密钥')
        scope['chatUi'] = {
            'checked': True, 'clearedRoleMarkerAbsent': True,
            'keyAbsent': True,
            'note': '角色文本在设置页可见属于预期，不按泄露处理',
        }
        scope['diagnosticsExport'] = {
            'checked': False,
            'note': ('本脚本未执行诊断导出；现有 tests/device/host.py 导出白名单为 '
                     'REPORT_KEYS={version,versionCode,androidApi,events}、'
                     'EVENT_KEYS={at,code,event}，未注入角色标记验证；按未覆盖列出'),
        }
        scope['backup'] = {
            'checked': False,
            'note': ('本脚本未执行系统备份/设备迁移验证；settings/conversation 位于 '
                     'no_backup 路径；manifest allowBackup=true；按未覆盖列出'),
        }
        self.privacy_scope = scope
        (self.out / 'privacy-scope.json').write_text(
            json.dumps(scope, ensure_ascii=False, indent=2) + '\n')
        self.pass_scenario('隐私范围：设置文件/对话文件/事件文件（缺失或读取成功）/'
                           '应用私有文件/当前聊天界面分别实测；诊断导出与备份未执行、'
                           '按未覆盖列出')

    def run(self, *, old_apk=None):
        if old_apk:
            self.prepare_old_config(old_apk)
        self.target_ui(already_configured=bool(old_apk))
        self.local_requests()
        self.privacy_check()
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
    print(f'{serial} 角色设定设备验收 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    key = 'sk-mina-test-role-' + secrets.token_urlsafe(24)
    model = TARGET_MODEL
    status = 'FAIL'
    failure = None
    scenarios = []
    server = None
    guard = None
    run = None
    try:
        session.prepare(uninstall=True)
        guard = base.NetworkGuard(session, out)
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        server = FakeChatServer(chat_dir / 'server.pem', chat_dir / 'server.key',
                                key, model).start()
        session.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
        session.launch()
        ui.wait_chat_page(session)
        guard.disable()
        run = RoleRun(session, server, out, key, model)
        scenarios = run.run(old_apk=old_apk)
        session.collect_logs()
        session.verify_clean()
        log_key_found = key in session.logs
        log_role_found = run.role_marker in session.logs
        require(not log_key_found, 'logcat 出现假密钥')
        require(not log_role_found, 'logcat 出现角色正文')
        run.privacy_scope['logs'] = {
            'checked': True, 'keyFound': log_key_found,
            'roleMarkerFound': log_role_found,
        }
        require(session.private_read(OLD_SAVE_PATH) == OLD_SAVE,
                '旧 2048 存档在角色设定验收后发生变化')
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
            'privacyScope': getattr(run, 'privacy_scope', None),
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
    print(f'PASS {digest} 角色设定验收（{len(scenarios)} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--test-chat', type=Path, default=None)
    parser.add_argument('--old-apk', type=Path, default=None,
                        help='旧版（无角色设定）调试 APK，用于旧配置升级设备场景；可选')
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
        out = Path(tempfile.mkdtemp(prefix='role-', dir=artifacts))
        execute(args.apk, out, serial, avd, chat_dir, args.old_apk)


if __name__ == '__main__':
    main()

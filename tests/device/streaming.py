"""#8 流式输出设备验收（专用自动化 AVD；在 #8 ui8 与 #13 合并后的调试包上执行）。

阶段 2 脚本：由 tests/device/streaming_cases.py 生成假服务响应，覆盖设计
§3/§5.3/§5.4 的核心设备路径。当前阶段 1 只准备与语法核对，尚未在 AVD 运行；
阶段 2 首次执行时如新 UI 的文案/无障碍树与假设不同，先对齐本文件顶部的文案常量，
不改变设计断言。

覆盖（默认核心场景）：
- 首段早于终态、流式投影未入对话文件、后台返回继续、完成只保存一条、重开可见；
- 设置“流式输出”关闭后 stream:false 保存不请求、关闭后手动重试使用非流式；
- 流内 error 后残文“未完成/未保存”、失败不保存、手动重试复用同一用户消息；
- finish_reason=length → truncated、content_filter/refusal → filtered 且不展示残文；
- 无 [DONE]/finish 的干净 EOF → network、不保存；
- stream:true 收到 200 JSON 按完整响应保存且不进入流式、不二次请求；
- 严格 400 不自动回退、关闭流式后手动重试使用 stream:false；
- stream:false 收到 SSE → invalid_response，不自动改流式。

可选设备场景（`--scenarios limits,timeout-json,timeout-idle,timeout-total` 或 `all`）：
- limits：64 KiB 单帧、65,600 事件、20 MiB 原始流、256 KiB 最终内容与完整 JSON；
- timeout-json：stream:true 收到 200 JSON 沿用完整 JSON 90s 时限，原请求计时/迟到丢弃；
- timeout-idle：实际 SSE 首段后无数据 90s；timeout-total：持续有数据但总时限 300s。
- eof-long：先用 5 轮正常流式回复建立长会话，再触发无终止 EOF，复验失败面板/重试
  自动进入视口（F1 修复回归）；短会话 eof 保留在核心场景。
- scroll-up：流式中上滚到较早消息，后段到达/完成后不强制拉回（F1 修复的用户意图语义）。
默认核心场景不含这些数分钟等待；连接 10s、请求体 64 KiB 与主机/JVM 边界测试复用
#8 的 Rust/Kotlin 测试，不重复实现。所有场景断言单请求/不自动重发/不自动回退。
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
import xml.etree.ElementTree as ET

from fake_chat_server import FakeChatServer
from harness import (PKG, Session, node_bounds, node_center, pkg_nodes, require,
                     sha256, until)
import chat_ui as ui
import streaming_cases as sc

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
DEFAULT_TEST_CHAT = ROOT / '.local/test-chat'
DEBUG_CA = ROOT / 'android/app/src/debug/res/raw/mina_test_ca.pem'
LOCK_TIMEOUT = 900
CONVO_PATH = 'no_backup/chat/conversation.v1.json'
OLD_SAVE_PATH = 'files/mina_save_v1.json'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')

# 设计 §4.3/§4.4 的固定文案；ui8 落地后若组件换行/标点不同，只调整这里。
STREAMING_HINTS = ('正在回复',)
PARTIAL_HINTS = ('未完成 · 未保存', '未完成/未保存', '未完成 / 未保存', '未完成·未保存')
TRUNCATED_HINTS = ('回复达到长度上限',)
FILTERED_HINTS = ('回复被内容过滤拦截',)
REJECTED_HINTS = ('请求被模型服务拒绝',)
TOO_LARGE_HINTS = ('请求或回复过大',)
NETWORK_HINTS = ('网络不可用或无法安全连接模型服务',)
INVALID_RESPONSE_HINTS = ('模型返回了无法识别的响应',)
STREAM_LABEL = '流式输出'
STREAM_HELP = '开启后逐步显示回复，关闭后一次显示完整回复。'


def _has_any_text(device, labels, *, exact=False):
    for node in pkg_nodes(device):
        for attr in ('text', 'content-desc'):
            value = (node.get(attr) or '').strip()
            for label in labels:
                if (value == label) if exact else (label in value):
                    return True
    return False


def _find_node(device, label):
    for node in pkg_nodes(device):
        for attr in ('text', 'content-desc'):
            if label in (node.get(attr) or ''):
                return node
    return None


def _scroll_settings_to_label(session, label):
    """设置页可能在 320dp/200% 才滚动；默认尺寸先直接找，找不到再上滑。"""
    device = session.device
    for _ in range(4):
        if _find_node(device, label) is not None:
            return True
        device.swipe(540, 1600, 540, 600, duration=0.4)
        time.sleep(0.5)
    return _find_node(device, label) is not None


def _stream_toggle_target(device):
    """定位设置页“流式输出”的开关；优先可勾选/可点击节点，其次标签祖先。

    新 UI 尚未在阶段 1 落地；阶段 2 首跑如 WebView 无障碍树与假设不同，只改本函数。
    """
    tree = ET.fromstring(device.dump_hierarchy())
    nodes = [node for node in tree.iter('node')
             if node.get('package') == PKG]
    parents = {child: parent for parent in nodes for child in parent}
    labelled = [node for node in nodes
                if STREAM_LABEL in (node.get('text') or '')
                or STREAM_LABEL in (node.get('content-desc') or '')]
    if not labelled:
        raise RuntimeError(f'设置页未找到“{STREAM_LABEL}”标签')
    # 1) 标签自身就是复选开关；2) 标签可点击；3) 祖先可点击/可勾选。
    for node in labelled:
        cls = (node.get('class') or '')
        if node.get('checkable') == 'true' or cls.rsplit('.', 1)[-1] in (
                'Switch', 'CheckBox', 'ToggleButton'):
            return node
    for node in labelled:
        if node.get('clickable') == 'true':
            return node
    for node in labelled:
        current = node
        for _ in range(4):
            current = parents.get(current)
            if current is None:
                break
            if (current.get('clickable') == 'true'
                    or current.get('checkable') == 'true'):
                return current
    raise RuntimeError('“流式输出”设置项尚未形成可操作开关，需核对 ui8 实现')


def set_stream_enabled(session, enabled, *, save=True):
    """从对话页进入设置，按预期切换“流式输出”开关并可立即保存。"""
    device = session.device
    ui.open_settings(session)
    require(_scroll_settings_to_label(session, STREAM_LABEL),
            f'设置页未显示“{STREAM_LABEL}”')
    require(_scroll_settings_to_label(session, STREAM_HELP),
            '设置页未显示“开启后逐步显示回复，关闭后一次显示完整回复。”')
    target = _stream_toggle_target(device)
    checked = target.get('checked')
    if checked in ('true', 'false'):
        if (checked == 'true') != enabled:
            device.click(*node_center(target))
            time.sleep(0.3)
            current = _stream_toggle_target(device).get('checked')
            require(current is None or (current == 'true') == enabled,
                    '“流式输出”开关未进入预期状态')
    else:
        # 文本/自定义 switch 不暴露 checked；按场景已知状态点击一次，用下一次请求核验。
        device.click(*node_center(target))
        time.sleep(0.3)
    if save:
        ui.save_settings(session)
        ui.wait_chat_page(session)


def validate_materials(chat_dir):
    for name in ('ca.pem', 'server.pem', 'server.key'):
        require((chat_dir / name).is_file(),
                f'缺少测试材料 {chat_dir / name}；先运行 bash tests/device/setup_test_chat.sh')
    require(DEBUG_CA.is_file(), f'缺少调试 CA 资源：{DEBUG_CA}')
    require(DEBUG_CA.read_bytes() == (chat_dir / 'ca.pem').read_bytes(),
            '调试资源 CA 与本地测试 CA 不一致；运行 bash tests/device/setup_test_chat.sh 同步')


class StreamingRun:
    def __init__(self, session, server, out, key, model):
        self.session = session
        self.server = server
        self.out = out
        self.key = key
        self.model = model
        self.base = f'https://127.0.0.1:{server.port}/v1'
        token = secrets.token_hex(5)
        self.prefix = f'mina-stream-{token}'
        self.saved = []
        self.scenarios = []
        self.counter = 0

    # ---- 通用 -------------------------------------------------------------
    def next_user(self, tag):
        self.counter += 1
        return f'{self.prefix}-user-{self.counter}-{tag}'

    def pass_scenario(self, name):
        self.scenarios.append(name)
        (self.out / 'scenarios.json').write_text(
            json.dumps(self.scenarios, ensure_ascii=False, indent=2) + '\n')
        print(f'PASS 场景：{name}', flush=True)

    def read_convo(self):
        try:
            raw = self.session.private_read(CONVO_PATH)
        except RuntimeError:
            return None
        try:
            convo = json.loads(raw.decode('utf-8'))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return None
        return convo if isinstance(convo, dict) else None

    def assert_convo(self, convo, pairs):
        require(convo.get('version') == 1, '对话文件 version 不是 1')
        messages = convo.get('messages')
        require(isinstance(messages, list), '对话文件缺少 messages 列表')
        actual = []
        for index, item in enumerate(messages):
            require(isinstance(item, dict), f'对话消息 {index} 不是对象')
            require(item.get('id') == index + 1, '对话消息 ID 未从 1 连续递增')
            actual.append((item.get('role'), item.get('text')))
        require(actual == list(pairs),
                '对话消息与预期不符：期望角色 '
                f'{[role for role, _ in pairs]}，实际角色 '
                f'{[role for role, _ in actual]}，条数 {len(actual)}（期望 {len(pairs)}）')
        for needle in (self.key, self.base):
            require(needle not in json.dumps(convo, ensure_ascii=False),
                    '对话文件包含假密钥或测试服务地址')

    def assert_turn(self, convo, state, error):
        turn = convo.get('turn')
        require(isinstance(turn, dict), '对话文件缺少未完成轮次 turn')
        require(turn.get('state') == state,
                f'turn.state 不符：实际 {turn.get("state")}，期望 {state}')
        require(turn.get('error') == error,
                f'turn.error 不符：实际 {turn.get("error")}，期望 {error}')
        user = next((item for item in reversed(convo.get('messages', []))
                     if item.get('role') == 'user'), None)
        require(user is not None and turn.get('user_message_id') == user.get('id'),
                'turn 未指向最后一条用户消息')

    def wait_convo(self, pairs, timeout=15, interval=0.15):
        return until(lambda: self._check_convo(pairs), '对话文件未达到预期已保存状态',
                     timeout, interval=interval)

    def _check_convo(self, pairs):
        convo = self.read_convo()
        if convo is None:
            return None
        try:
            self.assert_convo(convo, pairs)
            require('turn' not in convo, '完成轮次后对话文件不应保留 turn')
            return convo
        except RuntimeError:
            return None

    def wait_turn(self, pairs, error, timeout=15, interval=0.15):
        def look():
            convo = self.read_convo()
            if convo is None:
                return None
            try:
                self.assert_convo(convo, pairs)
                self.assert_turn(convo, 'failed', error)
                return convo
            except RuntimeError:
                return None
        return until(look, f'对话文件未进入 failed/{error} 状态', timeout,
                     interval=interval)

    def assert_request(self, record, user_text, *, stream, context):
        require(not record.violations, f'假服务请求校验失败：{record.violations}')
        require(record.method == 'POST', '请求方法不是 POST')
        require(record.path == '/v1/chat/completions', '请求路径不是 /v1/chat/completions')
        require(record.authorization == f'Bearer {self.key}',
                'Authorization 与假密钥/格式不符')
        require(record.json.get('model') == self.model, '请求 model 与配置不符')
        require(record.json.get('stream') is stream,
                f'请求 stream 不是 {str(stream).lower()}')
        expected = [{'role': role, 'content': text} for role, text in context]
        expected.append({'role': 'user', 'content': user_text})
        require(record.messages() == expected,
                '请求 messages 与已保存上下文/当前用户消息不一致（可能包含残文或重复用户）')
        require(self.key not in record.body_text and self.key not in record.path,
                '假密钥出现在请求正文或 URL')

    def no_extra_request(self, mark, reason, wait=0.8):
        time.sleep(wait)
        require(self.server.count() == mark,
                f'{reason}时假服务出现额外请求：期望 {mark}，实际 {self.server.count()}')

    def capture(self, name):
        self.session.device.screenshot(str(self.out / f'{name}.png'))
        (self.out / f'{name}.xml').write_text(self.session.device.dump_hierarchy())

    def long_partial_badge_reachable(self, name):
        """失败面板/重试已在视口时，上滚确认长残文顶部的“未完成 · 未保存”标记可读。"""
        session = self.session
        for _ in range(8):
            try:
                ui._find_chat_text(
                    session, PARTIAL_HINTS, False, 0.8, '未找到可见的残文徽标',
                    require_full=True)
                self.capture(f'{name}-badge')
                return True
            except TimeoutError:
                session.device.swipe(540, 500, 540, 1900, duration=0.3)
                time.sleep(0.4)
        return False

    def scroll_back_to_retry(self, timeout=15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                ui._find_chat_text(
                    self.session, ('重试',), True, 1.0, '未找到可见的重试按钮',
                    require_full=True)
                return
            except TimeoutError:
                self.session.device.swipe(540, 1900, 540, 500, duration=0.3)
                time.sleep(0.4)
        raise RuntimeError('上滚查看长残文徽标后未能滚回重试按钮')

    def configure(self):
        session = self.session
        ui.wait_unconfigured(session)
        ui.open_settings_from_guide(session)
        ui.set_settings_field(session, 'base', self.base)
        ui.set_settings_field(session, 'model', self.model)
        ui.paste_settings_key_from_system_clipboard(session, self.key)
        # 长 API Key 粘贴后输入法/焦点过渡可能吞掉紧随其后的保存点击（#13 同屏保存可达）。
        ui.hide_keyboard_if_shown(session)
        time.sleep(0.4)
        ui.save_settings(session)
        ui.wait_chat_page(session)
        ui.wait_empty(session)
        require(self.server.count() == 0, '保存配置/进入对话不应请求模型服务')

    def send(self, user, *, stream, script=None, json_payload=None, delay=0.0,
             expected_count=None):
        """发送一条新用户消息并等待假服务收到请求；返回 (mark, record)。"""
        mark = self.server.mark()
        self.server.expect(stream=stream)
        if script is not None:
            self.server.respond_sse_script(script, abort=False)
        else:
            self.server.respond_json(json_payload, delay=delay)
        ui.send_message(self.session, user)
        record = self.server.wait_for_request(mark, timeout=20)
        self.assert_request(record, user, stream=stream, context=list(self.saved))
        if expected_count is not None:
            require(self.server.count() == mark + expected_count,
                    f'请求次数不符：期望 {mark + expected_count}，实际 {self.server.count()}')
        return mark, record

    def retry(self, user, *, stream, script=None, json_payload=None):
        mark = self.server.mark()
        self.server.expect(stream=stream)
        if script is not None:
            self.server.respond_sse_script(script)
        else:
            self.server.respond_json(json_payload)
        record = None
        last_error = None
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            if self.server.count() > mark:
                record = self.server.wait_for_request(mark, timeout=2)
                break
            try:
                # 精确命中“重试”按钮；失败文案“请重试”不能被当作按钮。
                node = ui._find_chat_text(
                    self.session, ('重试',), True, 4, '未找到可见的重试按钮',
                    require_full=True)
                self.session.device.click(*node_center(node))
            except Exception as error:
                last_error = error
            try:
                record = self.server.wait_for_request(mark, timeout=3)
                break
            except TimeoutError:
                continue
        if record is None:
            raise TimeoutError(f'点击重试后假服务未收到新请求：{last_error}')
        self.assert_request(record, user, stream=stream, context=list(self.saved))
        return mark, record

    # ---- 场景 -------------------------------------------------------------
    def scenario_streaming_early_save_and_reopen(self):
        session = self.session
        user = self.next_user('typical')
        part1 = f'{self.prefix}-first-chunk'
        part2 = f'{self.prefix}-final-chunk'
        reply = part1 + part2
        chunks = sc.typical_sse_script(
            self.model, (part1, part2), finish_reason='stop',
            include_usage=False, include_role=True, full_metadata=True)
        require(len(chunks) >= 5, '典型 SSE 脚本缺少 role/content/finish/[DONE] 帧')
        # role、首段先到；终态晚于首段 4 秒，给设备观察“首段早于终态”的窗口。
        steps = [(0.0, chunks[0]), (0.0, chunks[1]),
                 (6.0, b''.join(chunks[2:]))]
        mark, record = self.send(user, stream=True, script=steps)
        ui.wait_hint(session, STREAMING_HINTS, '未显示“正在回复”状态', timeout=10)
        ui.wait_contains(session, part1, timeout=10, reason='首段内容未在终态前显示')
        require(not record.completed, '首段显示时服务端请求已结束，不能证明增量显示')
        ui.ui_lacks(session, part2, '终态前界面已出现未发送的最终内容')
        self.capture('typical-streaming-first-chunk')
        # 首段只存在内存投影：对话文件只有用户消息且 turn=pending，不含助手内容。
        convo = until(self._pending_user_only, '流式期间对话文件未保持 pending 且无助手消息',
                     10)
        zones = json.dumps(convo, ensure_ascii=False)
        require(part1 not in zones and part2 not in zones,
                '流式残文/增量被写入了对话文件')
        # 后台/返回：请求与流式继续。
        session.adb('shell', 'input', 'keyevent', 'KEYCODE_HOME')
        time.sleep(0.8)
        ui.return_from_background(session)
        ui.wait_contains(session, part2, timeout=25, reason='后台返回后未完成流式内容')
        ui.wait_contains(session, reply, timeout=20, reason='完成后未显示完整回复')
        self.wait_convo([('user', user), ('assistant', reply)])
        self.capture('typical-complete')
        record = self.server.wait_for_request_completed(mark, timeout=20)
        require(record.json.get('stream') is True, '请求 stream 不是 true')
        self.no_extra_request(mark + 1, '流式正常完成')
        self.saved.extend([('user', user), ('assistant', reply)])
        # 重开（杀进程再冷启动）仍可见，且不自动重发。
        session.launch()
        ui.wait_chat_page(session)
        ui.wait_contains(session, reply, timeout=15, reason='重开对话后未显示已保存回复')
        self.capture('typical-reopened')
        self.no_extra_request(mark + 1, '重开对话')
        self.pass_scenario('首段早于终态；流式投影不落盘；后台返回继续；完成只保存一条；'
                           '重开可见且不自动重发')

    def _pending_user_only(self):
        convo = self.read_convo()
        if convo is None:
            return None
        # 当前用户消息由 pending 的 turn.user_message_id 定位。
        messages = convo.get('messages')
        if not isinstance(messages, list) or not messages:
            return None
        last = messages[-1]
        turn = convo.get('turn')
        if (last.get('role') != 'user' or not isinstance(turn, dict)
                or turn.get('state') != 'pending'
                or turn.get('user_message_id') != last.get('id')):
            return None
        if len(messages) != len(self.saved) + 1:
            return None
        if [(m.get('role'), m.get('text')) for m in messages[:-1]] != self.saved:
            return None
        return convo

    def scenario_settings_switch_and_nonstream(self):
        session = self.session
        mark = self.server.mark()
        set_stream_enabled(session, False)
        require(self.server.count() == mark, '保存“流式输出”开关不应发起模型请求')
        user = self.next_user('nonstream')
        reply = f'{self.prefix}-nonstream-reply'
        mark, record = self.send(
            user, stream=False,
            json_payload=sc.json_completion(self.model, reply, finish_reason='stop'))
        ui.wait_contains(session, reply, timeout=15, reason='关闭流式后未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.no_extra_request(mark + 1, '非流式完成')
        self.saved.extend([('user', user), ('assistant', reply)])
        mark = self.server.mark()
        set_stream_enabled(session, True)
        require(self.server.count() == mark, '重新开启“流式输出”不应发起模型请求')
        self.pass_scenario('设置开关关闭：保存不请求；stream:false 完整 JSON 保存成功；'
                           '不自动二次请求；重新开启只保存不请求')

    def scenario_partial_error_retry(self):
        session = self.session
        user = self.next_user('partial')
        partial = f'{self.prefix}-partial-before-error'
        script = [
            sc.sse_data(sc.completion_chunk(self.model, content=partial)),
            sc.sse_data({'error': {'message': 'fake upstream detail'}}),
            sc.sse_done(),
        ]
        mark, record = self.send(user, stream=True, script=script)
        ui.wait_hint(session, PARTIAL_HINTS, '失败后未显示“未完成/未保存”残文标记',
                     timeout=12)
        ui.wait_hint(session, ui.ERROR_SERVER_HINTS, '流内 error 未显示固定服务失败文案',
                     timeout=12)
        ui.wait_contains(session, partial, timeout=10, reason='失败后未显示未保存残文')
        self.capture('partial-error')
        self.wait_turn(self.saved + [('user', user)], 'server')
        self.no_extra_request(mark + 1, '流内 error 失败')
        # 手动重试：同一用户消息、无重复用户、旧残文不作为上下文，一次新请求。
        reply = f'{self.prefix}-retry-after-error'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False, full_metadata=True)
        mark2, record2 = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=20, reason='手动重试后未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.no_extra_request(mark2 + 1, '手动重试完成')
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('流内 error 失败：残文仅内存显示“未完成/未保存”、不保存；'
                           '手动重试复用同一用户、不重复消息/请求')

    def scenario_truncated_retry(self):
        session = self.session
        user = self.next_user('truncated')
        partial = f'{self.prefix}-length-partial'
        script = sc.finish_reason_variant_script(self.model, 'length', content=partial)
        mark, _ = self.send(user, stream=True, script=script)
        ui.wait_hint(session, TRUNCATED_HINTS, 'length 未显示固定截断文案', timeout=12)
        ui.wait_hint(session, PARTIAL_HINTS, 'length 未显示未保存残文标记', timeout=12)
        ui.wait_contains(session, partial, timeout=10, reason='截断后未显示残文')
        self.capture('truncated-failure')
        self.wait_turn(self.saved + [('user', user)], 'truncated')
        self.no_extra_request(mark + 1, '截断失败')
        reply = f'{self.prefix}-retry-after-truncated'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=20, reason='截断后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('finish_reason=length：truncated 固定文案、残文未保存，'
                           '手动重试成功后只保存一条')

    def scenario_filtered_no_partial_retry(self):
        session = self.session
        user = self.next_user('filtered')
        hidden = f'{self.prefix}-hidden-filtered-content'
        script = [
            sc.sse_data(sc.completion_chunk(self.model, content=hidden,
                                            refusal='blocked')),
            sc.sse_data(sc.completion_chunk(self.model, finish_reason='stop')),
            sc.sse_done(),
        ]
        mark, _ = self.send(user, stream=True, script=script)
        ui.wait_hint(session, FILTERED_HINTS, 'refusal 未显示固定过滤文案', timeout=12)
        require(not _has_any_text(session.device, PARTIAL_HINTS),
                '内容过滤失败不应显示未保存残文/残文标记')
        ui.ui_lacks(session, hidden, '被过滤内容出现在界面/无障碍树中')
        self.capture('filtered-failure')
        self.wait_turn(self.saved + [('user', user)], 'filtered')
        self.no_extra_request(mark + 1, '内容过滤失败')
        reply = f'{self.prefix}-retry-after-filtered'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=20, reason='过滤后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('refusal/content_filter：fixed filtered、不保存、不展示被过滤内容，'
                           '手动重试成功')

    def scenario_no_termination_retry(self):
        session = self.session
        user = self.next_user('eof')
        partial = f'{self.prefix}-eof-partial'
        script = sc.no_termination_script(self.model, content=partial)
        mark, _ = self.send(user, stream=True, script=script)
        ui.wait_hint(session, NETWORK_HINTS, '无终止 EOF 未显示固定网络失败文案', timeout=12)
        ui.wait_hint(session, PARTIAL_HINTS, '无终止 EOF 未显示未保存残文标记', timeout=12)
        self.wait_turn(self.saved + [('user', user)], 'network')
        self.no_extra_request(mark + 1, '无终止 EOF 失败')
        reply = f'{self.prefix}-retry-after-eof'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=20, reason='EOF 失败后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('无 [DONE]/finish 的干净 EOF：network 失败、残文未保存、'
                           '不自动重发，手动重试成功')

    def scenario_json_200_compat(self):
        session = self.session
        user = self.next_user('json200')
        reply = f'{self.prefix}-json-on-stream'
        mark, record = self.send(
            user, stream=True,
            json_payload=sc.json_completion(self.model, reply, finish_reason='stop'),
            delay=2.0)
        # 该请求仍是 stream:true，但响应为完整 JSON：应只经过等待，不进入 Streaming。
        ui.wait_hint(session, ui.WAITING_HINTS, '200 JSON 兼容路径未显示等待状态',
                     timeout=5)
        require(not _has_any_text(session.device, STREAMING_HINTS),
                '200 JSON 兼容路径不应进入“正在回复”流式状态')
        self.capture('json200-waiting')
        ui.wait_contains(session, reply, timeout=15, reason='200 JSON 兼容未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark, timeout=10)
        self.no_extra_request(mark + 1, '200 JSON 兼容完成')
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('stream:true 收到 200 JSON：按完整响应保存、不进入流式、'
                           '同一请求不重发')

    def scenario_strict_400_off_retry_and_stream_false_sse(self):
        session = self.session
        user = self.next_user('rejected')
        # 严格拒绝 stream:true：固定 400；不自动回退或二次请求。
        mark = self.server.mark()
        self.server.expect(stream=True)
        self.server.respond_status(400, '{"error":"stream not supported"}')
        ui.send_message(session, user)
        record = self.server.wait_for_request(mark, timeout=20)
        self.assert_request(record, user, stream=True, context=list(self.saved))
        ui.wait_hint(session, REJECTED_HINTS, '400 未显示固定拒绝文案', timeout=12)
        self.capture('strict-400-failure')
        self.wait_turn(self.saved + [('user', user)], 'rejected')
        self.no_extra_request(mark + 1, '严格 400 失败')
        # 用户关闭“流式输出”后手动重试：stream:false 完整 JSON，成功保存。
        set_stream_enabled(session, False)
        reply = f'{self.prefix}-off-retry-after-400'
        mark2, _ = self.retry(
            user, stream=False,
            json_payload=sc.json_completion(self.model, reply, finish_reason='stop'))
        ui.wait_contains(session, reply, timeout=20, reason='关闭流式重试后未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)])
        self.server.wait_for_request_completed(mark2, timeout=10)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('严格 400：失败不自动回退/二次请求；关闭流式后手动重试 '
                           'stream:false 保存成功')
        # 关闭流式时收到 SSE：invalid_response，不自动改流式、不保存。
        user2 = self.next_user('sse-on-false')
        hidden = f'{self.prefix}-sse-when-off'
        script = sc.stream_false_sse_response(self.model, content=hidden)
        mark3, _ = self.send(user2, stream=False, script=script)
        ui.wait_hint(session, INVALID_RESPONSE_HINTS,
                     'stream:false 收到 SSE 未显示固定 invalid_response 文案', timeout=12)
        ui.ui_lacks(session, hidden, 'stream:false 收到 SSE 时内容不应展示')
        self.wait_turn(self.saved + [('user', user2)], 'invalid_response')
        self.no_extra_request(mark3 + 1, 'stream:false 收到 SSE 失败')
        reply2 = f'{self.prefix}-retry-after-sse-off'
        mark4, _ = self.retry(
            user2, stream=False,
            json_payload=sc.json_completion(self.model, reply2, finish_reason='stop'))
        ui.wait_contains(session, reply2, timeout=20, reason='stream:false 失败后重试未显示回复')
        self.wait_convo(self.saved + [('user', user2), ('assistant', reply2)])
        self.server.wait_for_request_completed(mark4, timeout=10)
        self.saved.extend([('user', user2), ('assistant', reply2)])
        # 恢复流式开启，供后续阶段 2 场景使用。
        set_stream_enabled(session, True)
        self.pass_scenario('stream:false 收到 SSE：invalid_response 不保存/不展示，'
                           '不自动改流式；手动重试仍用 stream:false')

    def scenario_limits(self):
        session = self.session
        cases = [
            ('single-frame-over-64k', '单一 data 帧 > 64 KiB',
             sc.single_frame_over_limit_script(self.model)),
            ('data-events-over-65600', 'data 事件数 > 65,600',
             sc.too_many_data_events_script(self.model)),
            ('raw-sse-over-20mib', '累计原始 SSE > 20 MiB',
             sc.raw_sse_over_limit_script()),
            ('content-over-256kib', '最终 content > 256 KiB',
             sc.content_over_limit_script(self.model)),
        ]
        for tag, label, script in cases:
            user = self.next_user(f'limit-{tag}')
            mark, _ = self.send(user, stream=True, script=script)
            ui.wait_hint(session, TOO_LARGE_HINTS,
                         f'{label} 未显示固定“请求或回复过大”', timeout=30)
            self.wait_turn(self.saved + [('user', user)], 'too_large',
                           timeout=30, interval=0.5)
            self.no_extra_request(mark + 1, f'{label} 失败')
            reply = f'{self.prefix}-retry-{tag}'
            script2 = sc.typical_sse_script(
                self.model, (reply,), finish_reason='stop', include_usage=False,
                include_role=False)
            mark2, _ = self.retry(user, stream=True, script=script2)
            ui.wait_contains(session, reply, timeout=25,
                             reason=f'{label} 失败后重试未显示完整回复')
            self.wait_convo(self.saved + [('user', user), ('assistant', reply)],
                            timeout=20)
            self.server.wait_for_request_completed(mark2, timeout=15)
            self.saved.extend([('user', user), ('assistant', reply)])
            self.pass_scenario(f'{label}：too_large 失败、不保存、不自动重发；重试成功')
        # 完整 JSON 响应体 > 256 KiB（stream:true 的 200 JSON 兼容路径同样受该上限约束）。
        user = self.next_user('limit-json')
        mark, _ = self.send(
            user, stream=True,
            json_payload=sc.non_stream_over_limit_payload(self.model))
        ui.wait_hint(session, TOO_LARGE_HINTS,
                     '完整 JSON > 256 KiB 未显示固定失败文案', timeout=30)
        self.wait_turn(self.saved + [('user', user)], 'too_large', timeout=30,
                       interval=0.5)
        self.no_extra_request(mark + 1, '完整 JSON > 256 KiB 失败')
        reply = f'{self.prefix}-retry-limit-json'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=25,
                         reason='完整 JSON > 256 KiB 失败后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=20)
        self.server.wait_for_request_completed(mark2, timeout=15)
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('完整 JSON/非流式响应 > 256 KiB：too_large 失败、不保存；'
                           '重试成功')

    def quick_saved_round(self, tag):
        """建立长会话用的一轮快速成功流式回复（只保存一条助手消息）。"""
        session = self.session
        user = self.next_user(tag)
        reply = f'{self.prefix}-reply-{tag}'
        script = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark, record = self.send(user, stream=True, script=script)
        ui.wait_contains(session, reply, timeout=20,
                         reason=f'长会话准备轮 {tag} 未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)],
                        timeout=20)
        self.server.wait_for_request_completed(mark, timeout=15)
        self.no_extra_request(mark + 1, f'长会话准备轮 {tag}')
        self.saved.extend([('user', user), ('assistant', reply)])

    def scenario_long_eof(self):
        """F1 回归：长会话（5 轮已保存消息）后无终止 EOF，失败面板/重试须自动可见。"""
        session = self.session
        for index in range(5):
            self.quick_saved_round(f'long-{index}')
        user = self.next_user('long-eof')
        partial = f'{self.prefix}-long-eof-partial'
        script = sc.no_termination_script(self.model, content=partial)
        mark, _ = self.send(user, stream=True, script=script)
        # 不手动滚动：修复后失败文案与重试按钮应自动进入聊天视口。
        ui.wait_hint(session, NETWORK_HINTS,
                     '长会话 EOF 失败面板/文案未自动进入视口', timeout=12)
        ui._find_chat_text(session, ('重试',), True, 3,
                           '长会话 EOF 后重试按钮未自动进入视口',
                           require_full=True)
        ui.wait_hint(session, PARTIAL_HINTS,
                     '长会话 EOF 后未显示“未完成 · 未保存”残文标记', timeout=8)
        ui.wait_contains(session, partial, timeout=10, reason='长会话 EOF 残文不可见')
        self.capture('long-eof-failure')
        self.wait_turn(self.saved + [('user', user)], 'network')
        self.no_extra_request(mark + 1, '长会话 EOF 失败')
        reply = f'{self.prefix}-retry-long-eof'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=20,
                         reason='长会话 EOF 失败后手动重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)],
                        timeout=20)
        self.server.wait_for_request_completed(mark2, timeout=15)
        self.no_extra_request(mark2 + 1, '长会话 EOF 手动重试完成')
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('长会话（5 轮已保存）EOF 失败：失败面板与重试自动可见/可点，'
                           '残文未保存、不自动重发；手动重试成功')

    def scenario_scroll_up_not_forced(self):
        """用户上滚后，新增流式内容/完成不得把视口强制拉回底部。"""
        session = self.session
        device = session.device
        user = self.next_user('scroll-up')
        parts = [f'{self.prefix}-scroll-{index:02d}-' + 'x' * 120
                 for index in range(1, 25)]
        chunks = sc.typical_sse_script(
            self.model, tuple(parts), finish_reason='stop', include_usage=False,
            include_role=True)
        require(len(chunks) >= 27, '上滚场景脚本缺少 role/内容/finish/[DONE]')
        # role + 前 10 段到达后留 8 秒给上滚操作，再发送余下 14 段与终态。
        steps = [(0.0, chunks[0])]
        steps.extend((0.15, chunk) for chunk in chunks[1:11])
        steps.append((8.0, b''.join(chunks[11:])))
        mark, record = self.send(user, stream=True, script=steps)
        ui.wait_contains(session, parts[9], timeout=15, reason='上滚场景前 10 段未显示')
        user_node = None
        for _ in range(5):
            try:
                user_node = ui._find_chat_text(
                    session, (user,), False, 0.8, '上滚后未见较早用户消息',
                    require_full=True)
                break
            except TimeoutError:
                device.swipe(540, 500, 540, 1700, duration=0.35)
                time.sleep(0.4)
        require(user_node is not None, '上滚后未定位到较早的用户消息')
        before = node_bounds(user_node)
        self.capture('scroll-up-before-complete')
        # 后段内容与完成到达；用户此前已上滚，不得被强制拉回底部。
        self.server.wait_for_request_completed(mark, timeout=30)
        self.wait_convo(self.saved + [('user', user), ('assistant', ''.join(parts))],
                        timeout=20)
        after_node = ui._find_chat_text(
            session, (user,), False, 3, '完成后较早用户消息被强制滚出视口（被拉回底部）',
            require_full=True)
        after = node_bounds(after_node)
        require(after == before,
                f'完成后视口被强制改动：较早用户消息 bounds {before} -> {after}')
        self.capture('scroll-up-after-complete')
        self.no_extra_request(mark + 1, '上滚流式完成')
        self.saved.extend([('user', user), ('assistant', ''.join(parts))])
        self.pass_scenario('流式中用户上滚：后段到达与完成后不强制拉回底部（较早消息视口位置不变），'
                           '内容完整保存、无额外请求')

    def _timeout_retry(self, user, *, error_label, partial, timeout):
        session = self.session
        self.wait_turn(self.saved + [('user', user)], 'timeout',
                       timeout=timeout + 15, interval=2.0)
        ui.wait_hint(session, ui.ERROR_TIMEOUT_HINTS,
                     f'{error_label} 未显示固定超时文案', timeout=15)
        if partial:
            ui.wait_hint(session, PARTIAL_HINTS,
                         f'{error_label} 未显示未保存残文', timeout=10)
        reply = f'{self.prefix}-retry-{error_label}'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=25,
                         reason=f'{error_label} 后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=20)
        self.server.wait_for_request_completed(mark2, timeout=15)
        self.saved.extend([('user', user), ('assistant', reply)])

    def scenario_timeout_json_retry(self):
        """stream:true 的 200 JSON 用完整 JSON 90s 时限；超时后重试并丢弃迟到结果。"""
        user = self.next_user('timeout-json')
        reply = f'{self.prefix}-late-json'
        mark, _ = self.send(
            user, stream=True,
            json_payload=sc.json_completion(self.model, reply, finish_reason='stop'),
            delay=95.0)
        self._timeout_retry(user, error_label='stream-true-json', partial=False,
                            timeout=100)
        self.server.wait_for_request_completed(mark, timeout=20)
        time.sleep(1.0)
        self.wait_convo(self.saved, timeout=10)
        self.no_extra_request(self.server.count(), '200 JSON 超时旧尝试迟到')
        self.pass_scenario('stream:true 的 200 JSON 使用完整 JSON 90s 时限；超时失败、'
                           '不保存；手动重试成功且迟到旧结果不覆盖/不追加')

    def scenario_timeout_idle_retry(self):
        """实际 SSE：首段后无数据 90s 触发 idle 超时，保留未保存残文；重试成功。"""
        session = self.session
        user = self.next_user('timeout-idle')
        partial = f'{self.prefix}-idle-partial'
        chunks = sc.typical_sse_script(
            self.model, (partial,), finish_reason='stop', include_usage=False,
            include_role=True)
        require(len(chunks) >= 4, 'idle 场景脚本缺少 role/content/finish/[DONE]')
        steps = [(0.0, chunks[0]), (0.0, chunks[1]),
                 (95.0, b''.join(chunks[2:]))]
        mark, _ = self.send(user, stream=True, script=steps)
        self.wait_turn(self.saved + [('user', user)], 'timeout', timeout=115,
                       interval=2.0)
        ui.wait_hint(session, ui.ERROR_TIMEOUT_HINTS, 'SSE idle 超时未显示固定文案',
                     timeout=15)
        ui.wait_hint(session, PARTIAL_HINTS, 'SSE idle 超时未显示未保存残文', timeout=10)
        self.no_extra_request(mark + 1, 'SSE idle 超时失败')
        reply = f'{self.prefix}-retry-idle'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=25, reason='idle 超时后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=20)
        self.server.wait_for_request_completed(mark, timeout=15)
        self.server.wait_for_request_completed(mark2, timeout=15)
        time.sleep(1.0)
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=10)
        self.no_extra_request(self.server.count(), 'SSE idle 超时旧尝试迟到')
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('实际 SSE 无数据 90s：idle 超时、残文未保存、不自动重发；'
                           '手动重试成功且旧数据不覆盖')

    def scenario_timeout_total_retry(self):
        """实际 SSE：持续每 10s 出一点数据、总时长超过 300s；验证总时限而非 idle。"""
        session = self.session
        user = self.next_user('timeout-total')
        partial = f'{self.prefix}-total-partial'
        role = sc.sse_data(sc.completion_chunk(self.model, role='assistant',
                                                full_metadata=True))
        data = sc.sse_data(sc.completion_chunk(
            self.model, content=partial, full_metadata=True))
        finish = sc.sse_data(sc.completion_chunk(
            self.model, finish_reason='stop', full_metadata=True))
        done = sc.sse_done()
        # 31 个 10s 间隔 ≈ 310s；远低于 20 MiB/65,600 事件，idle 始终 < 90s。
        steps = [(0.0, role)] + [(10.0, data)] * 31 + [(0.0, finish + done)]
        mark, _ = self.send(user, stream=True, script=steps)
        self.wait_turn(self.saved + [('user', user)], 'timeout', timeout=330,
                       interval=2.0)
        ui.wait_hint(session, ui.ERROR_TIMEOUT_HINTS, 'SSE 总时限超时未显示固定文案',
                     timeout=15)
        # 长残文的徽标在残文气泡顶部；自动滚到失败面板/重试后可能需上滚，要求存在与可读，
        # 同时失败面板与重试仍必须出现在视口内（上一行已断言）。
        require(self.long_partial_badge_reachable('timeout-total'),
                'SSE 总时限超时未在界面/无障碍树标出未保存残文')
        self.scroll_back_to_retry()
        self.no_extra_request(mark + 1, 'SSE 总时限超时失败')
        reply = f'{self.prefix}-retry-total'
        script2 = sc.typical_sse_script(
            self.model, (reply,), finish_reason='stop', include_usage=False,
            include_role=False)
        mark2, _ = self.retry(user, stream=True, script=script2)
        ui.wait_contains(session, reply, timeout=25,
                         reason='总时限超时后重试未显示完整回复')
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=20)
        self.server.wait_for_request_completed(mark, timeout=30)
        self.server.wait_for_request_completed(mark2, timeout=15)
        time.sleep(1.0)
        self.wait_convo(self.saved + [('user', user), ('assistant', reply)], timeout=10)
        self.no_extra_request(self.server.count(), 'SSE 总时限旧尝试迟到')
        self.saved.extend([('user', user), ('assistant', reply)])
        self.pass_scenario('实际 SSE 总时限 300s：持续有数据也不重置总时限；超时失败、'
                           '残文未保存、不自动重发；手动重试成功')

    def run(self, selected=None):
        mapping = {
            'typical': self.scenario_streaming_early_save_and_reopen,
            'switch': self.scenario_settings_switch_and_nonstream,
            'partial': self.scenario_partial_error_retry,
            'truncated': self.scenario_truncated_retry,
            'filtered': self.scenario_filtered_no_partial_retry,
            'eof': self.scenario_no_termination_retry,
            'json200': self.scenario_json_200_compat,
            'strict': self.scenario_strict_400_off_retry_and_stream_false_sse,
            'eof-long': self.scenario_long_eof,
            'scroll-up': self.scenario_scroll_up_not_forced,
            'limits': self.scenario_limits,
            'timeout-json': self.scenario_timeout_json_retry,
            'timeout-idle': self.scenario_timeout_idle_retry,
            'timeout-total': self.scenario_timeout_total_retry,
        }
        names = list(selected) if selected else list(CORE_SCENARIOS)
        for name in names:
            require(name in mapping, f'未知流式验收场景：{name}')
        self.configure()
        for name in names:
            mapping[name]()
        return self.scenarios


CORE_SCENARIOS = (
    'typical', 'switch', 'partial', 'truncated', 'filtered', 'eof', 'json200',
    'strict',
)
ALL_SCENARIOS = CORE_SCENARIOS + (
    'eof-long', 'scroll-up', 'limits', 'timeout-json', 'timeout-idle',
    'timeout-total',
)


def execute(apk, out, serial, avd, chat_dir, selected=None):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} 流式验收 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    key = 'sk-mina-test-stream-' + secrets.token_urlsafe(24)
    model = 'mina-test-model-stream'
    status = 'FAIL'
    failure = None
    scenarios = []
    server = None
    try:
        session.prepare(uninstall=True)
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        old_save_hash = hashlib.sha256(session.private_read(OLD_SAVE_PATH)).hexdigest()
        server = FakeChatServer(chat_dir / 'server.pem', chat_dir / 'server.key',
                                key, model).start()
        session.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
        session.launch()
        ui.wait_chat_page(session)
        run = StreamingRun(session, server, out, key, model)
        scenarios = run.run(selected)
        session.collect_logs()
        session.verify_clean()
        require(session.private_read(OLD_SAVE_PATH) == OLD_SAVE,
                '旧 2048 存档在流式验收后发生变化')
        status = 'PASS'
    except Exception as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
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
        session.write_summary(status, failure, {
            'scenarios': scenarios,
            'oldSaveSha256': old_save_hash if 'old_save_hash' in locals() else None,
        })
    print(f'PASS {digest} 流式验收（{len(scenarios)} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--test-chat', type=Path, default=None)
    parser.add_argument(
        '--scenarios', default='',
        help='逗号分隔场景名；all=核心+长会话eof+限额+超时；默认只跑核心（不含数分钟超时）')
    args = parser.parse_args()
    selected = None
    if args.scenarios:
        if args.scenarios.strip() == 'all':
            selected = list(ALL_SCENARIOS)
        else:
            selected = [item.strip() for item in args.scenarios.split(',')
                        if item.strip()]
            require(selected, '--scenarios 不能为空')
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
        out = Path(tempfile.mkdtemp(prefix='streaming-', dir=artifacts))
        execute(args.apk, out, serial, avd, chat_dir, selected)


if __name__ == '__main__':
    main()

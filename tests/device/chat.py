"""调试包聊天设备验收：真实 UI/JNI/TLS/Keystore + 本地 HTTPS 假服务。

仅用于专用自动化 AVD。脚本会显式卸载同名包后安装调试包，经 adb reverse
把本机两个 HTTPS 假服务端口暴露到设备 127.0.0.1，覆盖设计 §6.3 的核心场景：
首页入口与无演示、未配置提示、设置默认预填与覆盖保存、发送成功、离开/返回、
失败重试不重复消息、401 后换密钥重试、换服务/切回的历史连续与旧 Key 不外发、
重启后“上次发送未完成”且不自动重发、跨源失败后用新配置重试、配置不可读/缺失后
重配历史保留并重试失败轮次、发送前写入失败、90 秒超时后立即重试丢弃迟到旧结果、
设置页不回显密钥、数据/日志/诊断无假密钥、旧 2048 存档哈希不变。

测试 CA/服务器私钥只在 .local/test-chat/（忽略目录）；首次或缺失时运行
`bash tests/device/setup_test_chat.sh` 生成。失败、超时都不算通过。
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
from harness import (PKG, Session, assert_chat_root, close_more_menu,
                     assert_touch_target, find_text_node, node_center,
                     open_more_menu, pkg_nodes, require, sha256, until)
import chat_ui as ui
from reasoning import ensure_settings_visible, scroll_settings_top, set_stream_switch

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
LONG_KEY_RANDOM_BYTES = 300
ENDPOINT = '/v1/chat/completions'
ALLOWED_EVENTS = frozenset({
    'start', 'maintenance_open', 'update_check', 'update_ready', 'update_failed',
    'rust_panic', 'jvm_crash', 'native_crash', 'anr',
})


def save_nonstream_settings(session):
    ui.hide_keyboard_if_shown(session)
    set_stream_switch(session, False)
    ensure_settings_visible(session, '保存')
    ui.save_settings(session)


class ChatRun:
    def __init__(self, session, server_a, server_b, out, keys, models, old_save_hash):
        self.session = session
        self.server_a = server_a
        self.server_b = server_b
        self.out = out
        self.keys = keys
        self.models = models
        self.old_save_hash = old_save_hash
        self.base_a = f'https://127.0.0.1:{server_a.port}/v1'
        self.base_b = f'https://127.0.0.1:{server_b.port}/v1'
        token = secrets.token_hex(5)
        self.user = {n: f'mina-test-user-{n}-{token}' for n in range(1, 13)}
        self.user[3] += ' 重试'
        self.user[4] = '重试'
        self.reply = {n: f'mina-test-reply-{n}-{token}' for n in range(1, 13)}
        self.stale_reply = f'mina-test-stale-reply-{token}'
        self.canary = f'mina-test-server-body-{token}'
        self.completed = []
        self.scenarios = []
        self.all_keys = tuple(self.keys[name] for name in
                              ('a1', 'a2', 'a3', 'b', 'b2', 'a4', 'a5', 'a6'))

    # ---- 通用断言与取证 ---------------------------------------------------
    def pass_scenario(self, name):
        self.scenarios.append(name)
        (self.out / 'scenarios.json').write_text(
            json.dumps(self.scenarios, ensure_ascii=False, indent=2) + '\n')
        print(f'PASS 场景：{name}', flush=True)

    def marks(self):
        return self.server_a.count(), self.server_b.count()

    def require_no_requests(self, mark_a, mark_b, context):
        time.sleep(0.8)
        added_a = self.server_a.count() - mark_a
        added_b = self.server_b.count() - mark_b
        require(added_a == 0 and added_b == 0,
                f'{context}：不应发起网络请求（新增 A {added_a} 个，B {added_b} 个）')

    def other_keys(self, current_name):
        return [value for name, value in self.keys.items() if name != current_name]

    def message_texts(self):
        return list(self.user.values()) + list(self.reply.values()) + [self.stale_reply]

    def assert_keys(self, record, current_key, forbidden_keys):
        haystack = '\n'.join(
            [record.path, record.body_text] +
            [f'{name}: {value}' for name, value in record.headers.items()])
        for key in forbidden_keys:
            require(key not in haystack, '请求中出现不应外发的旧密钥或其它服务密钥')
        for name, value in record.headers.items():
            if name.lower() != 'authorization':
                require(current_key not in value,
                        '假密钥出现在 Authorization 以外的请求头')
        require(current_key not in record.path and current_key not in record.body_text,
                '假密钥出现在请求 URL 或正文')

    def assert_request(self, record, *, key, model, user_text, forbidden_keys):
        require(not record.violations, f'假服务校验请求失败：{record.violations}')
        require(record.method == 'POST', '请求方法不是 POST')
        require(record.path == ENDPOINT, '请求路径不是 /v1/chat/completions')
        require(record.authorization == f'Bearer {key}',
                'Authorization 与当前配置的假密钥/格式不符')
        require(isinstance(record.json, dict), '请求体不是 JSON 对象')
        require(record.json.get('model') == model, '请求 model 与配置不符')
        require(record.json.get('stream') is False, '请求 stream 不是 false')
        expected = [{'role': role, 'content': content}
                    for role, content in self.completed]
        expected.append({'role': 'user', 'content': user_text})
        actual = record.messages()
        require(actual == expected,
                '请求 messages 顺序/内容不符：'
                f'期望角色 {[item["role"] for item in expected]}（{len(expected)} 条），'
                f'实际角色 {record.roles()}（{len(actual)} 条）')
        self.assert_keys(record, key, forbidden_keys)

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
                '对话消息与预期不符：'
                f'期望角色 {[role for role, _ in pairs]}，'
                f'实际角色 {[role for role, _ in actual]}，'
                f'条数 {len(actual)}（期望 {len(pairs)}）')
        serialized = json.dumps(convo, ensure_ascii=False)
        for key in self.all_keys:
            require(key not in serialized, '对话文件包含假密钥')

    def assert_no_turn(self, convo):
        require('turn' not in convo, '完成轮次后对话文件不应保留 turn')

    def assert_turn(self, convo, state, *, error=None, user_text=None, attempt_id=None):
        turn = convo.get('turn')
        require(isinstance(turn, dict), '对话文件缺少未完成轮次 turn')
        require(turn.get('state') == state,
                f'turn.state 不符：实际 {turn.get("state")}，期望 {state}')
        if error is not None:
            require(turn.get('error') == error,
                    f'turn.error 不符：实际 {turn.get("error")}，期望 {error}')
        if user_text is not None:
            last_user = next((item for item in reversed(convo.get('messages', []))
                              if item.get('role') == 'user'), None)
            require(last_user is not None
                    and turn.get('user_message_id') == last_user.get('id'),
                    'turn 未指向最后一条用户消息')
        if attempt_id is not None:
            require(turn.get('attempt_id') == attempt_id, 'turn.attempt_id 发生意外变化')

    def _read_convo(self):
        try:
            raw = self.session.private_read(CONVO_PATH)
        except RuntimeError:
            return None
        try:
            convo = json.loads(raw.decode('utf-8'))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return None
        return convo if isinstance(convo, dict) else None

    def wait_convo(self, pairs, timeout=10):
        last_error = []

        def look():
            convo = self._read_convo()
            if convo is None:
                return None
            try:
                self.assert_convo(convo, pairs)
                return convo
            except RuntimeError as error:
                last_error.append(str(error))
                return None

        try:
            return until(look, '对话文件状态不符合预期', timeout)
        except TimeoutError:
            detail = last_error[-1] if last_error else '文件不存在或不是合法 JSON'
            raise RuntimeError(f'对话文件状态不符合预期：{detail}') from None

    def wait_turn(self, pairs, state, *, error=None, user_text=None,
                  attempt_id=None, timeout=10, interval=0.15):
        last_error = []

        def look():
            convo = self._read_convo()
            if convo is None:
                return None
            try:
                self.assert_convo(convo, pairs)
                self.assert_turn(convo, state, error=error, user_text=user_text,
                                 attempt_id=attempt_id)
                return convo
            except RuntimeError as exc:
                last_error.append(str(exc))
                return None

        try:
            return until(look, '对话文件未进入预期轮次状态', timeout, interval=interval)
        except TimeoutError:
            detail = last_error[-1] if last_error else '文件不存在或不是合法 JSON'
            raise RuntimeError(f'对话文件未进入预期轮次状态：{detail}') from None

    # ---- 场景 -------------------------------------------------------------
    def scenario_chat_root(self):
        session = self.session
        device = session.device
        session.launch()
        assert_chat_root(device)
        require(session.device.app_current().get('package') == PKG,
                '冷启动未停留在应用对话主界面')
        self.require_no_requests(0, 0, '冷启动对话主界面')
        settings, maintenance = open_more_menu(device)
        require(settings.get('enabled') != 'false',
                '未配置状态“设置”菜单项应可用')
        require(node_center(settings)[1] < node_center(maintenance)[1],
                '“更多”菜单项顺序错误')
        close_more_menu(device)
        self.require_no_requests(0, 0, '打开并关闭更多菜单')
        self.pass_scenario('冷启动直达对话主界面；顶栏 mina+更多菜单含设置/更新与诊断，'
                           '返回只关闭菜单，无旧首页/演示且不联网')

    def scenario_unconfigured(self):
        session = self.session
        ui.wait_unconfigured(self.session)
        require(not ui.editable_nodes(session.device),
                '未配置状态不应显示消息输入框')
        require(ui.has_text(session.device, ui.UNCONFIGURED_HELP_HINTS, exact=False),
                '未配置引导缺少辅助说明“填写基础地址、模型名和 API Key 后即可开始对话”')
        require(ui.has_text(session.device, ('去设置',)),
                '未配置提示处缺少进入设置的入口')
        self.require_no_requests(0, 0, '未配置状态')
        ui.open_settings_from_guide(session)
        require(ui.field_texts(session)[0] == ui.DEFAULT_BASE_URL,
                '从去设置进入设置页失败')
        ui.leave_settings(session)
        self.pass_scenario('冷启动未配置：主界面显示“尚未连接模型”+辅助说明+去设置，'
                           '无输入框、不联网，可进入设置并返回对话')

    def scenario_navigation_and_return(self):
        session = self.session
        device = session.device
        # 维护页经“更多”进入；返回层级与返回对话语义；无“返回首页”。
        ui.open_maintenance(session)
        require(ui.has_text(device, ('返回对话',)),
                '维护页缺少“返回对话”')
        require(not ui.has_text(device, ('返回首页',)),
                '维护页仍出现旧“返回首页”')
        require(any((node.get('content-desc') or '').strip() == '返回对话'
                    for node in pkg_nodes(device)),
                '维护页顶栏返回图标内容描述应为“返回对话”')
        back = find_text_node(device, ('返回对话',))
        assert_touch_target(device, back, '返回对话')
        device.press('back')
        ui.wait_chat_page(session)
        assert_chat_root(device)
        # 设置页经“更多”进入；顶栏“返回对话”可返回主界面。
        ui.open_settings(session)
        require(ui.has_text(device, ('返回对话',)),
                '设置页返回缺少“返回对话”语义')
        back = find_text_node(device, ('返回对话',))
        require((back.get('content-desc') or back.get('text') or '').strip()
                == '返回对话',
                '设置页返回图标可读标签应为“返回对话”')
        assert_touch_target(device, back, '返回对话')
        device.click(*node_center(back))
        ui.wait_chat_page(session)
        assert_chat_root(device)
        self.pass_scenario('更多→更新与诊断/设置可达；维护页与设置页“返回对话”返回主界面，'
                           '无旧“返回首页”且返回触控目标≥48dp')

    def scenario_defaults_and_save(self):
        session = self.session
        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == ui.DEFAULT_BASE_URL,
                '设置页基础地址默认预填不是 https://api.deepseek.com')
        require(texts[1] == ui.DEFAULT_MODEL,
                '设置页模型名默认预填不是 deepseek-flash')
        require(ui.is_empty_key_field(texts[2]), 'API Key 输入框不应预填内容')
        require(not ui.saved_key_shown(session),
                '尚未保存密钥时不应显示“已保存”')
        self.require_no_requests(0, 0, '打开设置页')

        ui.set_settings_field(session, 'base', self.base_a)
        ui.set_settings_field(session, 'model', self.models['a'])
        paste_method = ui.paste_settings_key_from_system_clipboard(
            session, self.keys['a1'])
        ui.assert_key_input_visible(session, self.keys['a1'])
        pasted = ui.field_texts(session)
        require(len(pasted) >= 3 and pasted[2] == self.keys['a1'],
                '系统剪贴板粘贴后 API Key 输入框未完整显示较长的测试密钥')
        visible_key_length = len(pasted[2])
        # 设备验收阶段直接核对截图中的测试密钥可见性（不增加 OCR 等复杂度）。
        session.device.screenshot(str(self.out / 'key-visible.png'))
        save_nonstream_settings(session)
        ui.wait_empty(session)
        ui.chat_input_node(session)
        self.require_no_requests(0, 0, '保存设置')
        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == self.base_a, '重开设置页未预填已保存的基础地址')
        require(texts[1] == self.models['a'], '重开设置页未预填已保存的模型名')
        require(ui.is_empty_key_field(texts[2]), '重开设置页时 API Key 输入框应为空')
        require(ui.saved_key_shown(session),
                '已保存密钥时设置页未显示“已保存”')
        ui.ui_lacks(session, self.keys['a1'], '设置页回显了假密钥')
        (self.out / 'key-visible.json').write_text(json.dumps({
            'systemPasteMethod': paste_method,
            'fakeKeyLength': len(self.keys['a1']),
            'visibleKeyLength': visible_key_length,
            'visibleFullValue': True,
            'notPasswordMasked': True,
            'screenshot': 'key-visible.png',
            'clearedAfterSave': True,
            'echoedAfterReopen': False,
            'clipboardCleared': True,
        }, ensure_ascii=False, indent=2) + '\n')
        ui.leave_settings(session)
        self.pass_scenario('未配置→设置页默认预填→系统剪贴板粘贴较长的测试密钥并保存；'
                           '整串可见、保存清空不回显、不联网')

    def scenario_first_send(self):
        session = self.session
        self.server_a.respond_ok(self.reply[1])
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[1])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a1'], model=self.models['a'],
                            user_text=self.user[1],
                            forbidden_keys=self.other_keys('a1'))
        ui.wait_contains(session, self.reply[1], reason='发送成功后界面未显示助手回复')
        require(ui.chat_input_text(session) != self.user[1], '发送后输入框未清空')
        self.completed += [('user', self.user[1]), ('assistant', self.reply[1])]
        convo = self.wait_convo(list(self.completed))
        self.assert_no_turn(convo)
        settings = session.private_read(SETTINGS_PATH)
        require(self.keys['a1'].encode() not in settings, '设置文件包含假密钥明文')
        require(self.base_a.encode() not in settings, '设置文件包含明文基础地址')
        require(self.user[1].encode() not in settings, '设置文件包含消息正文')
        self.require_no_requests(mark_a + 1, mark_b, '首次发送成功后')
        self.pass_scenario('发送成功：请求方法/Authorization/模型/消息顺序/stream:false '
                           '正确，回复落盘后显示')

    def scenario_leave_return(self):
        session = self.session
        self.server_a.respond_ok(self.reply[2])
        self.server_a.hold_next()
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[2])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a1'], model=self.models['a'],
                            user_text=self.user[2],
                            forbidden_keys=self.other_keys('a1'))
        ui.wait_hint(session, ui.WAITING_HINTS, '等待回复时未显示“正在等待回复”')
        settings, maintenance = open_more_menu(session.device)
        require(settings.get('enabled') == 'false',
                '等待回复时“设置”菜单项应暴露禁用状态')
        require(maintenance.get('enabled') != 'false',
                '等待回复时“更新与诊断”菜单项应始终可用')
        session.device.click(*node_center(settings))
        time.sleep(0.5)
        require(ui.wait_hint(session, ui.WAITING_HINTS, '等待回复状态意外丢失') is not None
                and not ui.has_text(session.device, ui.SAVE_TEXTS),
                '等待回复时“设置”菜单项不应被激活')
        if ui.has_text(session.device, ('更新与诊断',)):
            close_more_menu(session.device)
        pending = self.wait_turn(self.completed + [('user', self.user[2])], 'pending',
                                 user_text=self.user[2])
        attempt_id = pending['turn'].get('attempt_id')
        require(isinstance(attempt_id, int), '等待中的 turn 缺少 attempt_id')

        ui.leave_to_background(session)
        self.server_a.release()
        ui.return_from_background(session)
        ui.wait_contains(session, self.reply[2], timeout=20,
                         reason='返回对话页后未看到继续请求的回复')
        self.completed += [('user', self.user[2]), ('assistant', self.reply[2])]
        convo = self.wait_convo(list(self.completed))
        self.assert_no_turn(convo)
        require(self.server_a.count() == mark_a + 1,
                f'离开/返回场景请求次数不符：期望 {mark_a + 1}，实际 {self.server_a.count()}')
        self.require_no_requests(mark_a + 1, mark_b, '离开对话页返回后')
        self.pass_scenario('离开对话页后请求继续、返回看到结果且只发送一次')

    def scenario_failure_retry(self):
        session = self.session
        self.server_a.respond_status(500, '{}')
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[3])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a1'], model=self.models['a'],
                            user_text=self.user[3],
                            forbidden_keys=self.other_keys('a1'))
        ui.wait_hint(session, ui.ERROR_SERVER_HINTS,
                     '5xx 失败后未显示固定原因“模型服务暂时不可用”')
        failed = self.wait_turn(self.completed + [('user', self.user[3])], 'failed',
                                error='server', user_text=self.user[3])
        require(sum(1 for item in failed['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[3]) == 1,
                '失败后用户消息出现重复')

        self.require_no_requests(mark_a + 1, mark_b, '5xx 失败后手动重试前')
        self.server_a.respond_ok(self.reply[3])
        ui.click_retry(session)
        retry = self.server_a.wait_for_request(mark_a + 1)
        self.assert_request(retry, key=self.keys['a1'], model=self.models['a'],
                            user_text=self.user[3],
                            forbidden_keys=self.other_keys('a1'))
        ui.wait_contains(session, self.reply[3], reason='重试成功后未显示助手回复')
        self.completed += [('user', self.user[3]), ('assistant', self.reply[3])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[3]) == 1,
                '重试后用户消息出现重复')
        self.require_no_requests(mark_a + 2, mark_b, '失败后重试')
        self.pass_scenario('消息含“重试”：失败后单击重试仅新增一次请求，用户消息不重复且历史完整')

    def scenario_401_replace_key(self):
        session = self.session
        self.server_a.respond_status(
            401, json.dumps({'error': {'message': self.canary}}))
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[4])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a1'], model=self.models['a'],
                            user_text=self.user[4],
                            forbidden_keys=self.other_keys('a1'))
        ui.wait_hint(session, ui.ERROR_AUTH_HINTS,
                     '401 后未显示固定原因“API Key 无效或没有访问权限”')
        ui.ui_lacks(session, self.canary, '服务端错误正文出现在界面')
        self.wait_turn(self.completed + [('user', self.user[4])], 'failed',
                       error='auth', user_text=self.user[4])
        self.require_no_requests(mark_a + 1, mark_b, '401 失败后换密钥前')

        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == self.base_a and texts[1] == self.models['a'],
                '失败后设置页未预填已保存的基础地址/模型名')
        require(ui.is_empty_key_field(texts[2]), '设置页回显了已保存密钥内容')
        require(ui.saved_key_shown(session),
                '已保存密钥时设置页未显示“已保存”')
        ui.ui_lacks(session, self.keys['a1'], '设置页出现旧假密钥明文')
        ui.set_settings_field(session, 'key', self.keys['a2'])
        save_nonstream_settings(session)
        self.require_no_requests(mark_a + 1, mark_b, '同源替换密钥保存')

        self.server_a.expect(key=self.keys['a2'])
        self.server_a.respond_ok(self.reply[4])
        ui.click_retry(session)
        retry = self.server_a.wait_for_request(mark_a + 1)
        forbidden = self.other_keys('a2')
        self.assert_request(retry, key=self.keys['a2'], model=self.models['a'],
                            user_text=self.user[4], forbidden_keys=forbidden)
        for item in self.server_a.requests_since(mark_a + 1):
            self.assert_keys(item, self.keys['a2'], forbidden)
        ui.wait_contains(session, self.reply[4], reason='换密钥重试后未显示助手回复')
        self.completed += [('user', self.user[4]), ('assistant', self.reply[4])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[4]) == 1,
                '401 换密钥重试后用户消息出现重复')
        self.require_no_requests(mark_a + 2, mark_b, '401 换密钥重试')
        self.pass_scenario('消息为“重试”：401 后同源换密钥单击重试仅新增一次请求，不重复用户消息，旧 Key 不再外发，'
                           '设置页不回显密钥')

    def scenario_switch_and_back(self):
        session = self.session
        ui.open_settings(session)
        ui.set_settings_field(session, 'base', self.base_b)
        ui.set_settings_field(session, 'model', self.models['b'])
        mark_a, mark_b = self.marks()
        ui.hide_keyboard_if_shown(session)
        ensure_settings_visible(session, '保存')
        ui.save_rejected(session, ui.ERROR_KEY_REQUIRED_HINTS)
        scroll_settings_top(session)
        self.require_no_requests(mark_a, mark_b, '换源未填密钥被拒绝')
        ui.set_settings_field(session, 'key', self.keys['b'])
        mark_a, mark_b = self.marks()
        save_nonstream_settings(session)
        self.require_no_requests(mark_a, mark_b, '切换到服务 B 保存')

        self.server_b.respond_ok(self.reply[5])
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[5])
        record = self.server_b.wait_for_request(mark_b)
        self.assert_request(record, key=self.keys['b'], model=self.models['b'],
                            user_text=self.user[5],
                            forbidden_keys=self.other_keys('b'))
        ui.wait_contains(session, self.reply[5], reason='切换到 B 后未显示助手回复')
        self.completed += [('user', self.user[5]), ('assistant', self.reply[5])]
        convo_b = self.wait_convo(list(self.completed))
        self.assert_no_turn(convo_b)
        require(self.server_a.count() == mark_a, '发往服务 B 的消息同时到达服务 A')
        self.require_no_requests(mark_a, mark_b + 1, '切换到服务 B 后发送')

        ui.open_settings(session)
        ui.set_settings_field(session, 'base', self.base_a)
        ui.set_settings_field(session, 'model', self.models['a'])
        ui.set_settings_field(session, 'key', self.keys['a3'])
        mark_a, mark_b = self.marks()
        save_nonstream_settings(session)
        self.require_no_requests(mark_a, mark_b, '切回服务 A 保存')
        self.server_a.expect(key=self.keys['a3'])
        self.server_a.respond_ok(self.reply[6])
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[6])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a3'], model=self.models['a'],
                            user_text=self.user[6],
                            forbidden_keys=self.other_keys('a3'))
        ui.wait_contains(session, self.reply[6], reason='切回 A 后未显示助手回复')
        self.completed += [('user', self.user[6]), ('assistant', self.reply[6])]
        convo_a = self.wait_convo(list(self.completed))
        self.assert_no_turn(convo_a)
        require(self.server_b.count() == mark_b, '切回服务 A 后服务 B 收到新请求')
        self.require_no_requests(mark_a + 1, mark_b, '切回服务 A 后发送')
        self.pass_scenario('换服务/切回：保存不触发发送，本机历史连续，'
                           '旧 Key 与新密钥都不发往另一服务')

    def scenario_restart_interrupted(self):
        session = self.session
        self.server_a.respond_ok(self.reply[7])
        self.server_a.hold_next()
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[7])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a3'], model=self.models['a'],
                            user_text=self.user[7],
                            forbidden_keys=self.other_keys('a3'))
        ui.wait_hint(session, ui.WAITING_HINTS, '等待回复时未显示“正在等待回复”')
        pending_pairs = list(self.completed) + [('user', self.user[7])]
        pending = self.wait_turn(pending_pairs, 'pending', user_text=self.user[7])
        attempt_before = pending['turn'].get('attempt_id')
        require(isinstance(attempt_before, int), '等待中的 turn 缺少 attempt_id')

        session.adb('shell', 'am', 'force-stop', PKG)
        self.server_a.release()
        self.require_no_requests(mark_a + 1, mark_b, '杀进程后')

        session.launch()
        assert_chat_root(session.device)
        self.require_no_requests(mark_a + 1, mark_b, '重启回到对话主界面')
        ui.wait_interrupted(session)
        ui.wait_contains(session, self.user[7],
                         reason='重启后未显示已保存的用户消息')
        ui.ui_lacks(session, self.reply[7], '重启后自动显示了未发送的回复')
        interrupted = self.wait_turn(pending_pairs, 'failed', error='interrupted',
                                     user_text=self.user[7],
                                     attempt_id=attempt_before)
        require(self.server_a.count() == mark_a + 1,
                '重启后未自动重发时请求次数发生意外变化')

        self.server_a.respond_ok(self.reply[7])
        mark_a2, mark_b2 = self.marks()
        ui.click_retry(session)
        retry = self.server_a.wait_for_request(mark_a2)
        self.assert_request(retry, key=self.keys['a3'], model=self.models['a'],
                            user_text=self.user[7],
                            forbidden_keys=self.other_keys('a3'))
        ui.wait_contains(session, self.reply[7], reason='手动重试后未显示助手回复')
        self.completed += [('user', self.user[7]), ('assistant', self.reply[7])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(done.get('last_attempt_id', 0) > attempt_before,
                '手动重试后 last_attempt_id 未递增')
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[7]) == 1,
                '重启后手动重试重复了用户消息')
        self.require_no_requests(mark_a2 + 1, mark_b2, '重启后手动重试')
        self.pass_scenario('杀进程后显示“上次发送未完成”，不自动重发，'
                           '手动重试不重复用户消息')

    def scenario_cross_source_failure_retry(self):
        session = self.session
        self.server_a.respond_status(500, '{}')
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[8])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a3'], model=self.models['a'],
                            user_text=self.user[8],
                            forbidden_keys=self.other_keys('a3'))
        ui.wait_hint(session, ui.ERROR_SERVER_HINTS,
                     '跨源重试前 A 失败未显示固定原因')
        self.wait_turn(self.completed + [('user', self.user[8])], 'failed',
                       error='server', user_text=self.user[8])

        ui.open_settings(session)
        ui.set_settings_field(session, 'base', self.base_b)
        ui.set_settings_field(session, 'model', self.models['b'])
        ui.set_settings_field(session, 'key', self.keys['b2'])
        mark_a_save, mark_b_save = self.marks()
        save_nonstream_settings(session)
        self.require_no_requests(mark_a_save, mark_b_save, '跨源失败后切换到 B 保存')

        self.server_b.expect(key=self.keys['b2'])
        self.server_b.respond_ok(self.reply[8])
        mark_a_retry, mark_b_retry = self.marks()
        ui.click_retry(session)
        retry = self.server_b.wait_for_request(mark_b_retry)
        self.assert_request(retry, key=self.keys['b2'], model=self.models['b'],
                            user_text=self.user[8],
                            forbidden_keys=self.other_keys('b2'))
        require(self.server_a.count() == mark_a_retry,
                '跨源失败后重试时服务 A 仍收到请求')
        ui.wait_contains(session, self.reply[8],
                         reason='跨源失败后重试未显示助手回复')
        self.completed += [('user', self.user[8]), ('assistant', self.reply[8])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[8]) == 1,
                '跨源失败后重试重复了用户消息')
        self.require_no_requests(mark_a_retry, mark_b_retry + 1,
                                 '跨源失败后重试')
        self.pass_scenario('服务 A 失败后切到服务 B + 新 Key 重试：'
                           'B 收到同一用户消息/当前模型/Key，A 不再收到请求')

    def scenario_config_recovery(self):
        session = self.session
        # 先在当前配置 B 上制造最新失败轮次，然后保留历史、破坏设置文件。
        self.server_b.respond_status(500, '{}')
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[9])
        record = self.server_b.wait_for_request(mark_b)
        self.assert_request(record, key=self.keys['b2'], model=self.models['b'],
                            user_text=self.user[9],
                            forbidden_keys=self.other_keys('b2'))
        ui.wait_hint(session, ui.ERROR_SERVER_HINTS,
                     '配置不可读前制造失败未显示固定原因')
        self.wait_turn(self.completed + [('user', self.user[9])], 'failed',
                       error='server', user_text=self.user[9])

        session.private_write(SETTINGS_PATH, b'mina-test-corrupt-settings-v1')
        mark_a, mark_b = self.marks()
        session.launch()
        assert_chat_root(session.device)
        self.require_no_requests(mark_a, mark_b, '配置不可读重启首页')
        ui.wait_config_unreadable(session)
        ui.wait_contains(session, self.user[9],
                         reason='配置不可读时未显示历史中的最后一条用户消息')
        require(not ui.editable_nodes(session.device),
                '配置不可读时不应显示消息输入框')
        require(not ui.retry_visible(session.device),
                '配置不可读时不应提供重试')
        self.require_no_requests(mark_a, mark_b, '配置不可读进入对话页')

        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == ui.DEFAULT_BASE_URL and texts[1] == ui.DEFAULT_MODEL,
                '配置不可读时设置页未预填默认地址/模型名')
        require(ui.is_empty_key_field(texts[2]),
                '配置不可读时 API Key 输入框应预填为空')
        require(not ui.saved_key_shown(session),
                '配置不可读时不应显示“已保存”密钥')
        ui.set_settings_field(session, 'base', self.base_a)
        ui.set_settings_field(session, 'model', self.models['a'])
        ui.set_settings_field(session, 'key', self.keys['a4'])
        mark_a_save, mark_b_save = self.marks()
        save_nonstream_settings(session)
        self.require_no_requests(mark_a_save, mark_b_save, '配置不可读后重新配置保存')
        self.server_a.expect(key=self.keys['a4'])
        self.server_a.respond_ok(self.reply[9])
        mark_a_retry, mark_b_retry = self.marks()
        ui.click_retry(session)
        retry = self.server_a.wait_for_request(mark_a_retry)
        self.assert_request(retry, key=self.keys['a4'], model=self.models['a'],
                            user_text=self.user[9],
                            forbidden_keys=self.other_keys('a4'))
        require(self.server_b.count() == mark_b_retry,
                '配置不可读重配后重试仍发往旧服务 B')
        ui.wait_contains(session, self.reply[9],
                         reason='配置不可读重配后重试未显示助手回复')
        self.completed += [('user', self.user[9]), ('assistant', self.reply[9])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[9]) == 1,
                '配置不可读重配后重试重复了用户消息')
        self.require_no_requests(mark_a_retry + 1, mark_b_retry,
                                 '配置不可读后重配重试')

        # 配置缺失：历史仍显示、无输入、设置页默认预填，重配后可继续发送。
        mark_a, mark_b = self.marks()
        session.private_remove(SETTINGS_PATH)
        session.launch()
        assert_chat_root(session.device)
        self.require_no_requests(mark_a, mark_b, '配置缺失重启首页')
        ui.wait_unconfigured(session)
        ui.wait_contains(session, self.reply[9],
                         reason='配置缺失时未显示已保存的历史')
        require(not ui.editable_nodes(session.device),
                '配置缺失时不应显示消息输入框')
        require(not ui.retry_visible(session.device),
                '配置缺失时不应提供重试')
        self.require_no_requests(mark_a, mark_b, '配置缺失进入对话页')

        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == ui.DEFAULT_BASE_URL and texts[1] == ui.DEFAULT_MODEL,
                '配置缺失时设置页未预填默认地址/模型名')
        require(ui.is_empty_key_field(texts[2]),
                '配置缺失时 API Key 输入框应预填为空')
        require(not ui.saved_key_shown(session),
                '配置缺失时不应显示“已保存”密钥')
        ui.set_settings_field(session, 'base', self.base_a)
        ui.set_settings_field(session, 'model', self.models['a'])
        ui.set_settings_field(session, 'key', self.keys['a5'])
        mark_a_save, mark_b_save = self.marks()
        save_nonstream_settings(session)
        self.require_no_requests(mark_a_save, mark_b_save, '配置缺失后重新配置保存')
        self.server_a.expect(key=self.keys['a5'])
        self.server_a.respond_ok(self.reply[10])
        mark_a_send, mark_b_send = self.marks()
        ui.send_message(session, self.user[10])
        record = self.server_a.wait_for_request(mark_a_send)
        self.assert_request(record, key=self.keys['a5'], model=self.models['a'],
                            user_text=self.user[10],
                            forbidden_keys=self.other_keys('a5'))
        ui.wait_contains(session, self.reply[10],
                         reason='配置缺失重配后发送未显示助手回复')
        self.completed += [('user', self.user[10]), ('assistant', self.reply[10])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        self.require_no_requests(mark_a_send + 1, mark_b_send,
                                 '配置缺失重配后发送')
        self.pass_scenario('配置不可读/缺失：历史可见且无输入，设置页默认预填；'
                           '重配后历史保留，失败轮次用新配置重试，缺失重配后可发送')

    def scenario_presend_write_failure(self):
        session = self.session
        self.server_a.respond_ok(self.reply[11])
        mark_a, mark_b = self.marks()
        ui.set_chat_input(session, self.user[11])
        mode = session.private_mode('no_backup/chat')
        require(re.fullmatch(r'[0-7]{3,4}', mode),
                f'无法读取 chat 目录权限：{mode!r}')
        try:
            session.private_chmod('no_backup/chat', '555')
            ui.click_send(session)
            try:
                ui.wait_notice(session, ui.ERROR_NOT_SAVED_HINTS,
                               '发送前写入失败未显示“消息未保存，未发送”', timeout=4)
            except TimeoutError:
                # 只读目录下首次点击偶尔在 WebView 布局/输入状态切换时被吞掉；
                # 重试一次点击，期间仍不允许任何请求成功或草稿被清空。
                ui.click_send(session)
                ui.wait_notice(session, ui.ERROR_NOT_SAVED_HINTS,
                               '发送前写入失败未显示“消息未保存，未发送”')
            require(ui.chat_input_text(session) == self.user[11],
                    '发送前写入失败后输入框未保留原草稿')
            bubbles = [node for node in pkg_nodes(session.device)
                       if not (node.get('class') or '').endswith('EditText')
                       and (node.get('text') or '').strip() == self.user[11]]
            require(not bubbles, '发送前写入失败却新增了消息气泡')
            self.require_no_requests(mark_a, mark_b, '发送前写入失败')
            convo = self._read_convo()
            require(convo is not None, '发送前写入失败后无法读取对话文件')
            self.assert_convo(convo, list(self.completed))
            self.assert_no_turn(convo)
        finally:
            session.private_chmod('no_backup/chat', mode)

        mark_a2, mark_b2 = self.marks()
        ui.click_send(session)
        record = self.server_a.wait_for_request(mark_a2)
        self.assert_request(record, key=self.keys['a5'], model=self.models['a'],
                            user_text=self.user[11],
                            forbidden_keys=self.other_keys('a5'))
        ui.wait_contains(session, self.reply[11],
                         reason='恢复可写后重新发送未显示助手回复')
        self.completed += [('user', self.user[11]), ('assistant', self.reply[11])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        self.require_no_requests(mark_a2 + 1, mark_b2, '恢复可写后发送')
        self.pass_scenario('发送前写入失败：服务端无请求、输入保留、无新气泡；'
                           '恢复可写后重新发送成功')

    def scenario_timeout_late_result(self):
        session = self.session
        self.server_a.respond_ok(self.stale_reply)
        self.server_a.hold_next()
        mark_a, mark_b = self.marks()
        ui.send_message(session, self.user[12])
        record = self.server_a.wait_for_request(mark_a)
        self.assert_request(record, key=self.keys['a5'], model=self.models['a'],
                            user_text=self.user[12],
                            forbidden_keys=self.other_keys('a5'))
        ui.wait_hint(session, ui.WAITING_HINTS,
                     '超时场景等待时未显示“正在等待回复”')
        pending_pairs = list(self.completed) + [('user', self.user[12])]
        pending = self.wait_turn(pending_pairs, 'pending', user_text=self.user[12])
        attempt_before = pending['turn'].get('attempt_id')
        require(isinstance(attempt_before, int), '等待中的 turn 缺少 attempt_id')

        failed = self.wait_turn(pending_pairs, 'failed', error='timeout',
                                user_text=self.user[12], timeout=115, interval=1.0)
        ui.wait_hint(session, ui.ERROR_TIMEOUT_HINTS,
                     '90 秒超时后未显示固定原因“等待模型回复超时”')
        require(sum(1 for item in failed['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[12]) == 1,
                '超时失败后用户消息出现重复')
        require(self.server_a.count() == mark_a + 1,
                '超时后请求次数不符（旧请求可能被自动重发）')

        self.server_a.respond_ok(self.reply[12])
        mark_a2, mark_b2 = self.marks()
        ui.click_retry(session)
        retry = self.server_a.wait_for_request(mark_a2)
        self.assert_request(retry, key=self.keys['a5'], model=self.models['a'],
                            user_text=self.user[12],
                            forbidden_keys=self.other_keys('a5'))
        ui.wait_contains(session, self.reply[12],
                         reason='超时后立即重试未显示新的助手回复')
        self.completed += [('user', self.user[12]), ('assistant', self.reply[12])]
        done = self.wait_convo(list(self.completed))
        self.assert_no_turn(done)
        require(done.get('last_attempt_id', 0) > attempt_before,
                '超时后重试的 last_attempt_id 未递增')
        require(sum(1 for item in done['messages']
                    if item.get('role') == 'user'
                    and item.get('text') == self.user[12]) == 1,
                '超时后重试重复了用户消息')
        require(self.stale_reply not in json.dumps(done, ensure_ascii=False),
                '旧尝试的迟到回复写入对话文件并覆盖了新结果')
        before_late = session.private_read(CONVO_PATH)

        # 放行旧请求：它已超时/断开，迟到结果必须被丢弃，不能改对话文件或界面。
        self.server_a.release()
        self.server_a.wait_for_request_completed(mark_a, timeout=20)
        time.sleep(2.0)
        after_late = session.private_read(CONVO_PATH)
        require(after_late == before_late, '旧尝试迟到结果改变了对话文件')
        ui.ui_lacks(session, self.stale_reply, '旧尝试迟到结果覆盖了界面新结果')
        require(self.server_a.count() == mark_a2 + 1,
                '超时重试后的请求次数不符')
        self.require_no_requests(mark_a2 + 1, mark_b2, '超时后立即重试')
        self.pass_scenario('90 秒超时后立即重试：新结果保留，旧请求迟到结果被丢弃，'
                           '用户消息不重复且不自动重发')

    def scenario_settings_save_failure(self):
        session = self.session
        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == self.base_a and texts[1] == self.models['a'],
                '保存失败测试前设置页预填与已保存配置不符')
        require(ui.is_empty_key_field(texts[2]),
                '保存失败测试前 API Key 输入框应为空')
        ui.set_settings_field(session, 'key', self.keys['a6'])
        require(ui.field_texts(session)[2] == self.keys['a6'],
                '保存前新输入的 API Key 未完整可见')
        mode = session.private_mode('no_backup/chat')
        require(re.fullmatch(r'[0-7]{3,4}', mode),
                f'无法读取 chat 目录权限：{mode!r}')
        mark_a, mark_b = self.marks()
        try:
            session.private_chmod('no_backup/chat', '555')
            ui.hide_keyboard_if_shown(session)
            ensure_settings_visible(session, '保存')
            ui.save_settings_failed(session, ui.ERROR_SETTINGS_SAVE_FAILED_HINTS)
            scroll_settings_top(session)
            ui.assert_key_input_visible(session, self.keys['a6'])
            require(ui.saved_key_shown(session),
                    '设置保存失败后旧密钥的“已保存”状态不应丢失')
            require(not ui.on_chat_page(session.device),
                    '设置保存失败后不应离开设置页')
            self.require_no_requests(mark_a, mark_b, '设置保存失败')
        finally:
            session.private_chmod('no_backup/chat', mode)
        save_nonstream_settings(session)
        self.require_no_requests(mark_a, mark_b, '恢复可写后重新保存设置')
        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == self.base_a and texts[1] == self.models['a'],
                '重新保存后设置页预填与配置不符')
        require(ui.is_empty_key_field(texts[2]),
                '重新保存成功后 API Key 输入框应清空')
        require(ui.saved_key_shown(session), '重新保存后应显示“已保存”')
        ui.ui_lacks(session, self.keys['a6'], '保存成功后设置页回显了新密钥')
        (self.out / 'key-save-failure.json').write_text(json.dumps({
            'errorText': '保存失败，请稍后重试',
            'keyRetainedOnFailure': True,
            'notPasswordMasked': True,
            'saveSucceededAfterRestore': True,
            'clearedAfterSave': True,
            'echoedAfterReopen': False,
        }, ensure_ascii=False, indent=2) + '\n')
        ui.leave_settings(session)
        self.pass_scenario('设置保存失败：新输入的可见 Key 保留、旧“已保存”状态保留；'
                           '恢复可写后重试保存成功并清空、不回显')

    def scenario_privacy(self):
        session = self.session
        ui.open_settings(session)
        texts = ui.field_texts(session)
        require(texts[0] == self.base_a and texts[1] == self.models['a'],
                '最终设置页预填与已保存配置不符')
        require(ui.is_empty_key_field(texts[2]), '设置页回显了已保存密钥内容')
        require(ui.saved_key_shown(session),
                '已保存密钥时设置页未显示“已保存”')
        for key in self.all_keys:
            ui.ui_lacks(session, key, '设置页出现假密钥')
        ui.leave_settings(session)
        for key in self.all_keys:
            ui.ui_lacks(session, key, '对话页出现假密钥')

        files = session.private_list()
        scoped = [name for name in files
                  if name.startswith('files/') or name.startswith('no_backup/')]
        for required in (OLD_SAVE_PATH, CONVO_PATH, SETTINGS_PATH, EVENTS_PATH):
            require(required in scoped, f'缺少应用私有文件：{required}')
        contents = {name: session.private_read(name) for name in scoped}

        for name, data in contents.items():
            for key in self.all_keys:
                require(key.encode() not in data,
                        f'应用私有文件含假密钥明文：{name}')
            require(self.canary.encode() not in data,
                    f'应用私有文件含服务端错误正文：{name}')
        # 整个应用私有目录（含 WebView 本地数据）用固定测试前缀再扫一遍，避免只在
        # files/ 与 no_backup/ 中通过而把密钥或错误正文留在别处。
        leaked_key_paths = session.private_grep_files('sk-mina-test-')
        require(not leaked_key_paths,
                f'应用私有目录含假密钥明文：{"、".join(leaked_key_paths)}')
        leaked_canary_paths = session.private_grep_files('mina-test-server-body-')
        require(not leaked_canary_paths,
                f'应用私有目录含服务端错误正文：{"、".join(leaked_canary_paths)}')

        settings = contents[SETTINGS_PATH]
        for label, needle in (('基础地址 A', self.base_a), ('基础地址 B', self.base_b),
                              ('默认基础地址', ui.DEFAULT_BASE_URL),
                              ('模型名 A', self.models['a']), ('模型名 B', self.models['b']),
                              ('服务端错误正文', self.canary),
                              ('Authorization', 'Authorization'), ('Bearer', 'Bearer')):
            require(needle.encode() not in settings, f'设置文件含未加密的{label}')
        for text in self.message_texts():
            require(text.encode() not in settings, '设置文件含消息正文')

        convo = contents[CONVO_PATH]
        for label, needle in (('基础地址 A', self.base_a), ('基础地址 B', self.base_b),
                              ('默认基础地址', ui.DEFAULT_BASE_URL),
                              ('模型名 A', self.models['a']), ('模型名 B', self.models['b']),
                              ('服务端错误正文', self.canary),
                              ('Authorization', 'Authorization'), ('Bearer', 'Bearer')):
            require(needle.encode() not in convo,
                    f'对话文件不应记录{label}')
        convo_obj = json.loads(convo.decode('utf-8'))
        self.assert_convo(convo_obj, list(self.completed))
        for _, text in self.completed:
            require(text.encode() in convo, '对话文件缺少已完成的测试消息')
        require(self.stale_reply.encode() not in convo,
                '对话文件含旧尝试的迟到回复')
        (self.out / 'conversation-final.json').write_bytes(convo)

        events = contents[EVENTS_PATH]
        try:
            journal = json.loads(events.decode('utf-8'))
        except (UnicodeDecodeError, json.JSONDecodeError):
            raise RuntimeError('诊断事件文件不是合法 JSON')
        require(isinstance(journal, list), '诊断事件文件不是事件数组')
        names = []
        for item in journal:
            require(isinstance(item, dict) and set(item) == {'at', 'code', 'event'},
                    '诊断事件字段不符合白名单')
            require(item.get('event') in ALLOWED_EVENTS,
                    f'诊断事件含非白名单事件：{item.get("event")}')
            names.append(item.get('event'))
        require(names.count('start') >= 2, f'诊断事件缺少两段进程的启动记录：{names}')
        for needle in names:
            require(needle not in ('demo_open', 'demo_save_failed'),
                    '诊断事件仍含演示事件')
        for text in self.message_texts() + \
                    [self.canary, self.base_a, self.base_b, ui.DEFAULT_BASE_URL,
                     'Authorization', 'Bearer']:
            require(text.encode() not in events, '诊断事件含聊天内容、密钥或服务地址')

        session.collect_logs()
        session.verify_clean()
        logs = session.logs
        for key in self.all_keys:
            require(key not in logs, 'logcat 出现假密钥')
        require('sk-mina-test-' not in logs, 'logcat 出现假密钥前缀')
        for text in self.message_texts() + \
                    [self.canary, self.base_a, self.base_b, ui.DEFAULT_BASE_URL]:
            require(text not in logs, 'logcat 出现请求/响应内容或消息正文')
        require('Bearer' not in logs, 'logcat 出现 Authorization 请求头')
        require('Authorization' not in logs, 'logcat 出现 Authorization 字样')

        saved = session.private_read(OLD_SAVE_PATH)
        require(saved == OLD_SAVE, '旧 2048 存档内容在聊天操作后发生变化')
        require(hashlib.sha256(saved).hexdigest() == self.old_save_hash,
                '旧 2048 存档哈希在聊天操作后发生变化')

        (self.out / 'privacy.json').write_text(json.dumps({
            'checkedPrivateFiles': scoped,
            'fakeKeysInFiles': 0,
            'fakeKeysInLogs': 0,
            'serverErrorBodyInFilesOrLogs': False,
            'wholeAppDataKeyPrefixScan': 'clean',
            'messageTextAbsentFromSettingsEventsLogs': True,
            'completedRounds': len(self.completed) // 2,
            'staleAttemptIgnored': True,
            'diagnosticEvents': names,
            'oldSaveSha256': self.old_save_hash,
            'oldSaveUnchanged': True,
        }, ensure_ascii=False, indent=2) + '\n')
        self.pass_scenario('设置页不回显密钥；应用文件/日志/诊断无假密钥与消息正文；'
                           '旧 2048 存档哈希不变')

    def run(self):
        self.scenario_chat_root()
        self.scenario_unconfigured()
        self.scenario_navigation_and_return()
        self.scenario_defaults_and_save()
        self.scenario_first_send()
        self.scenario_leave_return()
        self.scenario_failure_retry()
        self.scenario_401_replace_key()
        self.scenario_switch_and_back()
        self.scenario_restart_interrupted()
        self.scenario_cross_source_failure_retry()
        self.scenario_config_recovery()
        self.scenario_presend_write_failure()
        self.scenario_timeout_late_result()
        self.scenario_settings_save_failure()
        self.scenario_privacy()
        return self.scenarios


def validate_materials(chat_dir):
    for name in ('ca.pem', 'server.pem', 'server.key'):
        require((chat_dir / name).is_file(),
                f'缺少测试材料 {chat_dir / name}；先运行 bash tests/device/setup_test_chat.sh')
    require(DEBUG_CA.is_file(), f'缺少调试 CA 资源：{DEBUG_CA}')
    require(DEBUG_CA.read_bytes() == (chat_dir / 'ca.pem').read_bytes(),
            '调试资源 CA 与本地测试 CA 不一致；运行 bash tests/device/setup_test_chat.sh '
            '同步（--force 可重新生成）')


def execute(apk, out, serial, avd, chat_dir, run_class=ChatRun):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} 调试包聊天验收 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    keys = {
        'a1': 'sk-mina-test-a1-' + secrets.token_urlsafe(LONG_KEY_RANDOM_BYTES),
        'a2': 'sk-mina-test-a2-' + secrets.token_urlsafe(18),
        'a3': 'sk-mina-test-a3-' + secrets.token_urlsafe(18),
        'b': 'sk-mina-test-b-' + secrets.token_urlsafe(18),
        'b2': 'sk-mina-test-b2-' + secrets.token_urlsafe(18),
        'a4': 'sk-mina-test-a4-' + secrets.token_urlsafe(18),
        'a5': 'sk-mina-test-a5-' + secrets.token_urlsafe(18),
        'a6': 'sk-mina-test-a6-' + secrets.token_urlsafe(24),
    }
    models = {'a': 'mina-test-model-a', 'b': 'mina-test-model-b'}
    status = 'FAIL'
    failure = None
    scenarios = []
    try:
        session.prepare(uninstall=True)
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        seeded = session.private_read(OLD_SAVE_PATH)
        require(seeded == OLD_SAVE, '播种旧 2048 存档失败')
        old_save_hash = hashlib.sha256(seeded).hexdigest()
        server_pem = chat_dir / 'server.pem'
        server_key = chat_dir / 'server.key'
        with FakeChatServer(server_pem, server_key, keys['a1'], models['a']) as server_a, \
                FakeChatServer(server_pem, server_key, keys['b'], models['b']) as server_b:
            reversed_ports = []
            try:
                for server in (server_a, server_b):
                    session.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
                    reversed_ports.append(server.port)
                run = run_class(session, server_a, server_b, out, keys, models,
                                old_save_hash)
                scenarios = run.run()
                session.collect_logs()
                session.verify_clean()
                status = 'PASS'
            finally:
                (out / 'requests-a.json').write_text(
                    json.dumps(server_a.evidence(), ensure_ascii=False, indent=2) + '\n')
                (out / 'requests-b.json').write_text(
                    json.dumps(server_b.evidence(), ensure_ascii=False, indent=2) + '\n')
                for port in reversed_ports:
                    session.adb('reverse', '--remove', f'tcp:{port}', check=False)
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
        session.write_summary(status, failure, {'scenarios': scenarios})
    print(f'PASS {digest} 调试包聊天验收（{len(scenarios)} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main(run_class=ChatRun, description=__doc__, prefix='chat-'):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--out', type=Path, help='证据根目录，每次建立唯一子目录')
    parser.add_argument('--test-chat', type=Path, default=None,
                        help='测试 CA/服务器证书目录（默认 MINA_TEST_CHAT 或 .local/test-chat）')
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    if run_class is not ChatRun:
        require((avd, serial) == ('mina_api34', 'emulator-5554'), '专项仅允许专用自动化 AVD')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）；'
            f'聊天验收只允许专用自动化 AVD，目标不能是 {avd}/{serial}')
    require(args.apk.is_file(), f'APK 不存在：{args.apk}')
    chat_dir = args.test_chat or Path(os.environ.get('MINA_TEST_CHAT') or DEFAULT_TEST_CHAT)
    chat_dir = chat_dir.expanduser().resolve()
    validate_materials(chat_dir)
    configured = os.environ.get('MINA_ARTIFACTS')
    artifacts = Path(configured).expanduser() if configured else DEFAULT_ARTIFACTS
    if not artifacts.is_absolute():
        artifacts = ROOT / artifacts
    artifacts = artifacts.resolve()
    lock_dir = Path(os.environ.get('ANDROID_AVD_HOME') or artifacts)
    if args.out:
        artifacts = args.out.expanduser().resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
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
        out = Path(tempfile.mkdtemp(prefix=prefix, dir=artifacts))
        execute(args.apk, out, serial, avd, chat_dir, run_class)


if __name__ == '__main__':
    main()

"""#27 专用自动化 AVD：调试 APK + 两个本地 HTTPS 假服务，清除前后核对 UI、文件和实收。

复用 chat.py 的设备隔离、卸载安装、锁和证据。受控服务只在已写出请求后控制放行；
写出前撤销、应用内部回调排序、目录同步失败和掉电另由 JVM/Rust 注入验证。本脚本
还在专用模拟器上用只读目录、root 所有的对话主文件和“对话目录变成文件”覆盖未开始、
未完成（重试与重启首屏）和待核实（重新检查）状态；不改产品，只用假数据。
"""

import secrets
import threading
import time

import chat
import chat_ui as ui
import reasoning
import role
import streaming_cases as sc
from harness import (PKG, assert_touch_target, close_more_menu, find_text_node,
                     node_bounds, node_center, open_more_menu, require, until)

CLEAR = '清除本机历史…'
SUCCESS = '本机历史已清除'
NOT_STARTED = '未能开始清除，历史仍保留。请稍后重试。'
INCOMPLETE = '清除未完成，可能仍有本机数据。请检查存储空间后重试。'
RETRY_CLEAR = '重试清除'
PENDING = '暂时无法确认本机历史状态'
RECHECK = '重新检查'
CHAT_DIR = 'no_backup/chat'
MARKER_PATH = chat.CONVO_PATH + '.clear'
APP_DATA = f'/data/user/0/{PKG}'


class ClearRun(chat.ChatRun):
    def reveal(self, label, *, exact=True, timeout=10):
        """按需纵滚菜单/确认框/面板，返回可见元素。"""
        web = reasoning._webview_bounds(self.device)
        width, height = self.device.window_size()
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                node = find_text_node(self.device, (label,), timeout=0.5, exact=exact)
            except TimeoutError:
                node = None
            if node is not None:
                x0, y0, x1, y1 = node_bounds(node)
                cx, cy = (x0 + x1) // 2, (y0 + y1) // 2
                if x1 > x0 and y1 > y0 and (
                        web is None or (web[0] <= cx <= web[2] and web[1] <= cy <= web[3])):
                    return node
                above = web is not None and cy < web[1]
            else:
                above = False
            if above:
                self.device.swipe(width // 2, int(height * 0.35),
                                  width // 2, int(height * 0.75), duration=0.3)
            else:
                self.device.swipe(width // 2, int(height * 0.75),
                                  width // 2, int(height * 0.35), duration=0.3)
            time.sleep(0.3)
        raise TimeoutError(f'滚动后未找到可见元素：{label}')

    def tap(self, label):
        node = self.reveal(label)
        require(node.get('enabled') == node.get('clickable') == 'true', f'{label} 不可操作')
        assert_touch_target(self.device, node, label)
        self.device.click(*node_center(node))

    def focused(self, label):
        until(lambda: find_text_node(self.device, (label,)).get('focused') == 'true',
              f'焦点未落在{label}', 5)

    def hint(self, labels, timeout=10):
        return find_text_node(self.device, labels, timeout=timeout, exact=False)

    def dialog(self, *, waiting=False, focus_cycle=False):
        settings, maintenance = open_more_menu(self.device)
        require((settings.get('enabled') == 'false') == waiting, '等待时设置禁用状态不符')
        recent = find_text_node(self.device, ('最近请求',))
        require(recent.get('enabled') == maintenance.get('enabled') == 'true', '菜单误禁用')
        clear = find_text_node(self.device, (CLEAR,))
        require(clear.get('enabled') != 'false', '清除菜单项被误禁用')
        require(node_center(clear)[1] > node_center(maintenance)[1], '清除应为菜单末项')
        self.tap(CLEAR)
        self.focused('取消')
        until(lambda: not ui.keyboard_shown(self.session), '确认时未收起键盘', 5)
        for text in ('清除本机历史？', '将删除全部聊天、草稿、未完成的回复、最近请求及相关副本，无法恢复。',
                     '保留角色设定、模型设置和 API Key。角色设定仍会影响回复。',
                     '进行中的回复会停止显示。已发往外部服务的数据无法撤回。'):
            require(ui.has_text(self.device, (text,), exact=False), '确认框缺少范围或后果说明')
        if focus_cycle:
            self.device.press(61)  # KEYCODE_TAB：焦点应限于对话框并在取消/确认间循环
            self.focused('确认清除')
            self.device.press(61)
            self.focused('取消')

    def locked_menu(self, reason):
        """清除中/未完成/待核实：更多菜单仅更新与诊断可用。"""
        settings, maintenance = open_more_menu(self.device)
        require(settings.get('enabled') == 'false', '清除锁定中设置应禁用')
        require(find_text_node(self.device, ('最近请求',)).get('enabled') == 'false',
                '清除锁定中回看应禁用')
        require(maintenance.get('enabled') != 'false', '清除锁定中更新与诊断应可用')
        clear = find_text_node(self.device, (CLEAR,))
        require(clear.get('enabled') == 'false', '清除锁定中重复清除应禁用')
        require(ui.has_text(self.device, (reason,), exact=False), '菜单缺少清除状态说明')
        close_more_menu(self.device)

    def recent(self, user=None, old=None):
        open_more_menu(self.device)
        self.tap('最近请求')
        if user is None:
            find_text_node(self.device, ('暂无请求详情',))
        else:
            selector = find_text_node(self.device, ('第 1 轮',), exact=False)
            require('第 1 轮' in ((selector.get('text') or '')
                                  + (selector.get('content-desc') or '')),
                    '最近请求未显示清除后的首轮')
            firsts = [node for node in ui.all_nodes(self.device)
                      if (node.get('class') or '') == 'android.widget.Button'
                      and (node.get('text') or '').strip() == '首次']
            require(len(firsts) == 1, '最近请求应只剩清除后的一次首次尝试')
            require(not ui.has_text(self.device, ('重试',), exact=False),
                    '最近请求仍含清除前的旧尝试')
            find_text_node(self.device, ('请求内容',))
            find_text_node(self.device, ('无历史',))
            for label, value in [('角色设定', self.prompt), ('本次输入', user)]:
                node, _ = reasoning.ensure_settings_visible(self.session, label, exact=False)
                self.device.click(*node_center(node))
                reasoning.ensure_settings_visible(self.session, value)
            if old is not None:
                ui.ui_lacks(self.session, old, '最近请求仍显示清除前内容')
        self.device.press('back')
        ui.wait_chat_page(self.session)

    def clear(self, *, waiting=False, configured=True):
        s = self.session
        before = s.private_read(chat.SETTINGS_PATH) if configured else None
        events = (s.private_read(chat.EVENTS_PATH)
                  if chat.EVENTS_PATH in s.private_list() else None)
        self.dialog(waiting=waiting)
        self.tap('确认清除')
        find_text_node(self.device, (SUCCESS,))
        self.focused('更多')
        if configured:
            ui.wait_empty(s)
            require(s.private_read(chat.SETTINGS_PATH) == before, '清除改写了主动设置')
            require(ui.chat_input_text(s) in ('', '输入消息…'), '清除后遗留草稿')
        else:
            ui.wait_unconfigured(s)
        require(not ui.retry_visible(self.device), '清除后仍有重试入口')
        require(not any(p.startswith(chat.CONVO_PATH) for p in s.private_list()),
                '对话文件或副本残留')
        require(s.private_read(chat.OLD_SAVE_PATH) == chat.OLD_SAVE, '清除改动旧存档')
        if events is not None:
            require(s.private_read(chat.EVENTS_PATH) == events, '清除改动诊断事件')
        self.completed.clear()
        self.require_no_requests(*self.expected, '清除')

    def configure(self, name, stream, *, first=False):
        s = self.session
        ui.open_settings(s)
        ui.set_settings_field(s, 'base', self.base_a if name == 'a' else self.base_b)
        ui.set_settings_field(s, 'model', self.models[name])
        ui.hide_keyboard_if_shown(s)
        if name == 'b':
            reasoning.ensure_settings_visible(s, '保存')
            ui.save_rejected(s, ui.ERROR_KEY_REQUIRED_HINTS)
            reasoning.scroll_settings_top(s)
        if first or name == 'b':
            ui.set_settings_field(s, 'key', self.keys['a1' if name == 'a' else 'b'])
            ui.hide_keyboard_if_shown(s)
        reasoning.set_stream_switch(s, stream)
        if first:
            role.set_field(s, role.ROLE_LABEL, self.prompt)
        reasoning.ensure_settings_visible(s, '保存')
        ui.save_settings(s)
        self.server = self.server_a if name == 'a' else self.server_b
        self.server.expect(stream=stream, role_prompt=self.prompt, reasoning_effort=None)
        self.stream = stream
        self.require_no_requests(*self.expected, '设置保存')

    def send(self, user):
        index = 0 if self.server is self.server_a else 1
        mark = self.expected[index]
        ui.send_message(self.session, user)
        record = self.server.wait_for_request(mark, timeout=20)
        self.expected[index] += 1
        require(not record.violations, '实收的身份、模型、参数或角色不符')
        messages = [('system', self.prompt), *self.completed, ('user', user)]
        require(record.messages() == [{'role': r, 'content': t} for r, t in messages],
                '实收内容与清除后预期不符')
        self.require_no_requests(*self.expected, '发送次数')
        return mark, record

    def round_trip(self, n):
        user, reply = self.user[n], self.reply[n]
        if self.stream:
            self.server.respond_sse(sc.typical_sse_script(self.server.expected_model, [reply]))
        else:
            self.server.respond_ok(reply)
        self.send(user)
        ui.wait_contains(self.session, reply)
        self.completed.extend([('user', user), ('assistant', reply)])
        self.assert_no_turn(self.wait_convo(self.completed))

    def higher_version(self):
        s = self.session
        higher = b'{"version":2,"last_attempt_id":9,"messages":[],"future":true}'
        s.private_write(chat.CONVO_PATH, higher)
        s.launch()
        settings, _ = open_more_menu(self.device)
        require(settings.get('enabled') != 'false', '更高版本时设置应可用')
        clear = find_text_node(self.device, (CLEAR,))
        require(clear.get('enabled') == 'false', '更高版本存档时清除应禁用')
        require(ui.has_text(self.device, ('本机对话来自更新版本',), exact=False),
                '缺少更高版本禁用清除的说明')
        require(ui.has_text(self.device, ('先更新应用',), exact=False),
                '缺少更高版本时“先更新应用”的行动提示')
        require(s.private_read(chat.CONVO_PATH) == higher, '更高版本存档被改动')
        close_more_menu(self.device)
        s.private_remove(chat.CONVO_PATH)
        s.launch()
        ui.wait_unconfigured(s)
        self.pass_scenario('更高版本存档保留并禁用清除；移除后正常启动')

    def storage_failure(self):
        s = self.session
        mode = s.private_mode(chat.CONVO_PATH)
        original = s.private_read(chat.CONVO_PATH)
        s.private_chmod(chat.CONVO_PATH, '000')
        try:
            s.launch()
            settings, maintenance = open_more_menu(self.device)
            require(settings.get('enabled') != 'false', '存储读取失败时设置应可用')
            require(find_text_node(self.device, ('最近请求',)).get('enabled') != 'false',
                    '存储读取失败时回看应可用')
            clear = find_text_node(self.device, (CLEAR,))
            require(clear.get('enabled') == 'false', '存储读取失败时清除应禁用')
            require(ui.has_text(self.device, ('无法读取本机对话',), exact=False),
                    '缺少存储读取失败禁用清除的说明')
            require(ui.has_text(self.device, ('检查存储',), exact=False),
                    '缺少存储读取失败时“检查存储”的行动提示')
            close_more_menu(self.device)
        finally:
            s.private_chmod(chat.CONVO_PATH, mode)
        require(s.private_read(chat.CONVO_PATH) == original, '存储读取失败改动了对话文件')
        s.launch()
        ui.wait_contains(s, self.reply[1])
        self.pass_scenario('对话存储读取失败时保留文件、禁用清除并提示；恢复后历史完整')

    def cancel_and_failure(self):
        s = self.session
        self.round_trip(1)
        self.recent(self.user[1])
        self.storage_failure()
        draft = self.user[2]
        ui.set_chat_input(s, draft)
        node = ui.chat_input_node(s)
        s.device.click(*node_center(node))
        until(lambda: ui.keyboard_shown(s), '键盘未弹出，无法验证确认前收起', 5)
        original = s.private_read(chat.CONVO_PATH)
        for index, action in enumerate(('取消', 'back', 'escape', 'outside')):
            self.dialog(focus_cycle=(index == 0))
            if action == '取消':
                self.tap(action)
            elif action == 'outside':
                self.device.click(10, self.device.window_size()[1] // 2)
            elif action == 'escape':
                self.device.press(111)  # KEYCODE_ESCAPE；u2 的 press('escape') 不会送达
            else:
                self.device.press(action)
            self.focused('更多')
            require(ui.chat_input_text(s) == draft, '取消丢失草稿')
            require(s.private_read(chat.CONVO_PATH) == original, '取消改变历史')
        self.dialog()
        mode = s.private_mode(CHAT_DIR)
        try:
            s.private_chmod(CHAT_DIR, '555')
            self.tap('确认清除')
            self.hint((NOT_STARTED,))
            self.focused('更多')
            require(s.private_read(chat.CONVO_PATH) == original, '标记写入前丢失历史')
            require(ui.chat_input_text(s) == draft, '未开始时丢失草稿')
        finally:
            s.private_chmod(CHAT_DIR, mode)
        self.clear()
        self.recent()
        self.pass_scenario('取消、返回、Escape、外部点击保留历史与草稿；只读目录未开始，恢复后重新确认清除')

    def failed_stream(self):
        s = self.session
        self.server.respond_sse(sc.no_termination_script(self.models['a'], self.reply[3]))
        self.send(self.user[3])
        self.wait_turn([('user', self.user[3])], 'failed', error='network')
        ui.wait_contains(s, self.reply[3])
        until(lambda: ui.retry_visible(self.device), '失败轮缺少重试', 10)
        self.dialog()
        self.tap('取消')
        ui.wait_contains(s, self.reply[3])
        require(ui.retry_visible(self.device), '取消后重试丢失')
        self.clear()
        self.recent()
        ui.ui_lacks(s, self.reply[3], '残文重新出现')
        self.pass_scenario('失败残文和重试取消后仍在，确认后残文、重试和最近请求清空')

    def cancel_while_waiting(self):
        s, server = self.session, self.server
        gate = threading.Event()
        frames = sc.typical_sse_script(server.expected_model, [self.reply[11]], include_role=False)
        server.respond_sse_script([frames[0], (gate, b''.join(frames[1:]))])
        mark, _ = self.send(self.user[11])
        ui.wait_contains(s, self.reply[11])
        self.dialog(waiting=True)
        gate.set()
        pairs = [('user', self.user[11]), ('assistant', self.reply[11])]
        self.wait_convo(pairs)
        server.wait_for_request_completed(mark)
        require(not ui.retry_visible(self.device), '取消前回复未正常完成')
        self.tap('取消')
        self.focused('更多')
        ui.wait_contains(s, self.reply[11])
        self.completed.extend(pairs)
        self.pass_scenario('等待中打开确认框并取消；期间到达的回复照常保存显示，焦点回更多')
        self.clear()

    def late(self, old, new):
        server, s = self.server, self.session
        gate = threading.Event()
        if self.stream:
            frames = sc.typical_sse_script(server.expected_model, [self.reply[old], self.stale_reply],
                                           include_role=False)
            server.respond_sse_script([frames[0], (gate, b''.join(frames[1:]))])
        else:
            server.respond_ok(self.stale_reply)
            server.hold_next()
        try:
            mark, record = self.send(self.user[old])
            if self.stream:
                ui.wait_contains(s, self.reply[old])
            else:
                ui.wait_hint(s, ui.WAITING_HINTS, '未进入等待状态')
            self.clear(waiting=True)
            self.round_trip(new)
            require(not record.completed, '旧回复过早结束，不能证明迟到顺序')
            saved = s.private_read(chat.CONVO_PATH)
        finally:
            gate.set()
            server.release()
        server.wait_for_request_completed(mark)
        self.recent(self.user[new], old=self.user[old])
        require(s.private_read(chat.CONVO_PATH) == saved, '迟到回复改写新历史')
        ui.ui_lacks(s, self.stale_reply, '迟到结果覆盖新回复')
        self.require_no_requests(*self.expected, '放行旧请求后')
        self.pass_scenario(('流式' if self.stream else '整包') + '在途清除后立即发送，旧服务端迟到不改新历史')

    def narrow(self):
        s = self.session
        require('Override' not in s.adb('shell', 'wm', 'size'), '小屏验收前已有尺寸覆盖')
        density = int(s.adb('shell', 'wm', 'density').split()[-1])
        font = s.adb('shell', 'settings', 'get', 'system', 'font_scale')
        try:
            s.adb('shell', 'wm', 'size', f'{2 * density}x2400')
            s.adb('shell', 'settings', 'put', 'system', 'font_scale', '2.0')
            s.launch()
            ui.wait_contains(s, self.reply[9])
            self.dialog()
            self.device.press('back')
            self.focused('更多')
            self.clear()
        finally:
            s.adb('shell', 'settings', 'put', 'system', 'font_scale', font)
            s.adb('shell', 'wm', 'size', 'reset')
        self.pass_scenario('320dp/200% 确认、返回和清除；触控目标与无障碍树焦点')

    def pending_verification(self):
        s = self.session
        before = s.private_read(chat.SETTINGS_PATH)
        self.round_trip(12)
        s.adb('shell', 'am', 'force-stop', PKG)
        # 标记存在但不可读：无法判断是否已提交清除，进入待核实；设置与对话文件本身可读。
        s.private_write(MARKER_PATH, b'')
        s.private_chmod(MARKER_PATH, '000')
        try:
            s.launch()
            self.hint((PENDING,))
            require(not ui.has_text(self.device, (SUCCESS,), exact=False), '待核实不应报成功')
            ui.ui_lacks(s, self.reply[12], '待核实时仍显示旧正文')
            self.locked_menu(PENDING)
            self.tap(RECHECK)
            until(self.recheck_ready, '重新检查未恢复可用', 10)
            self.hint((PENDING,))
            require(not ui.has_text(self.device, (SUCCESS,), exact=False), '待核实重查不应报成功')
            ui.ui_lacks(s, self.reply[12], '待核实时仍显示旧正文')
            s.private_remove(MARKER_PATH)
            self.tap(RECHECK)
            self.focused('更多')
            ui.wait_contains(s, self.reply[12])
            require(not ui.has_text(self.device, (SUCCESS,), exact=False), '恢复现状不应播报清除成功')
            require(s.private_read(chat.SETTINGS_PATH) == before, '待核实恢复改写了设置')
            self.pass_scenario('清除状态无法确认时进入待核实并仅可重新检查；恢复后按现状加载且不报成功')
        finally:
            s.adb('shell', 'run-as', PKG, 'rm', '-f', MARKER_PATH, check=False)

    def recheck_ready(self):
        try:
            return find_text_node(self.device, (RECHECK,), timeout=1).get('enabled') != 'false'
        except TimeoutError:
            return False

    def incomplete_and_restart(self):
        s = self.session
        before = s.private_read(chat.SETTINGS_PATH)
        uid = s.adb('shell', 'run-as', PKG, 'id', '-u').strip()
        require(s.adb('shell', 'id', '-u').strip() == '0', '部分删除故障注入需要专用模拟器 root')
        chat_abs = f'{APP_DATA}/{CHAT_DIR}'
        convo_abs = f'{APP_DATA}/{chat.CONVO_PATH}'
        self.dialog()
        s.adb('shell', 'chown', '0:0', chat_abs)
        s.adb('shell', 'chmod', '1777', chat_abs)
        s.adb('shell', 'chown', '0:0', convo_abs)
        try:
            self.tap('确认清除')
            self.hint((INCOMPLETE,))
            require(not ui.has_text(self.device, (SUCCESS,), exact=False), '未完成不应报成功')
            ui.ui_lacks(s, self.reply[12], '未完成时仍显示旧正文')
            require(MARKER_PATH in s.private_list(), '未完成时缺少清除标记')
            require(chat.CONVO_PATH in s.private_list(), '故障注入未保留旧主文件')
            require(s.private_read(chat.SETTINGS_PATH) == before, '未完成改写了设置')
            self.locked_menu(INCOMPLETE)
            ui.leave_to_background(s)
            ui.return_from_background(s)
            self.hint((INCOMPLETE,))
            ui.ui_lacks(s, self.reply[12], '返回后显示旧正文')
            s.launch()
            self.hint((INCOMPLETE,))
            ui.ui_lacks(s, self.reply[12], '重启首屏显示旧正文')
            require(not ui.has_text(self.device, (SUCCESS,), exact=False), '重启后误报成功')
            require(MARKER_PATH in s.private_list(), '重启后标记丢失')
            self.locked_menu(INCOMPLETE)
            s.adb('shell', 'chown', f'{uid}:{uid}', chat_abs)
            s.adb('shell', 'chmod', '755', chat_abs)
            s.adb('shell', 'chown', f'{uid}:{uid}', convo_abs)
            self.tap(RETRY_CLEAR)
            find_text_node(self.device, (SUCCESS,))
            self.focused('更多')
            ui.wait_empty(s)
            require(s.private_read(chat.SETTINGS_PATH) == before, '重试清除改写了设置')
            require(not any(p.startswith(chat.CONVO_PATH) for p in s.private_list()),
                    '重试清除后仍有对话文件或标记')
            self.completed.clear()
            self.require_no_requests(*self.expected, '未完成与重试清除')
            self.recent()
            self.pass_scenario('主文件无法删除时进入未完成并保留标记与设置；重启不显示旧正文；重试清除成功')
        finally:
            s.adb('shell', 'chown', f'{uid}:{uid}', chat_abs, check=False)
            s.adb('shell', 'chmod', '755', chat_abs, check=False)
            s.adb('shell', 'chown', f'{uid}:{uid}', convo_abs, check=False)

    def effort_retained(self):
        s = self.session
        ui.open_settings(s)
        ui.set_settings_field(s, 'base', reasoning.TARGET_BASE)
        ui.set_settings_field(s, 'model', reasoning.TARGET_MODEL)
        ui.set_settings_field(s, 'key', self.keys['b2'])
        ui.hide_keyboard_if_shown(s)
        reasoning.set_stream_switch(s, True)
        reasoning.wait_effort_ui(s)
        reasoning.select_effort(s, 'high')
        role.role_readback(s, self.prompt)
        reasoning.save_settings_robust(s)
        ui.wait_chat_page(s)
        self.stream = True
        self.require_no_requests(*self.expected, '换到目标配置')
        self.clear()
        ui.open_settings(s)
        reasoning.scroll_settings_top(s)
        base, model, key = ui.field_texts(s)
        require((base, model) == (reasoning.TARGET_BASE, reasoning.TARGET_MODEL),
                '目标配置的基础地址或模型丢失')
        require(ui.is_empty_key_field(key) and ui.saved_key_shown(s), '密钥丢失或回显')
        reasoning.ensure_settings_visible(s, '流式输出')
        require(reasoning.stream_switch_state(s) == 'true', '流式设置丢失')
        reasoning.effort_readback(s, 'high')
        role.role_readback(s, self.prompt)
        reasoning.scroll_settings_top(s)
        reasoning.assert_key_hidden(s, self.keys['b2'])
        ui.leave_settings(s)
        self.pass_scenario('目标配置清除后保留基础地址、模型、密钥、流式、思考强度与角色；密钥不回显')

    def ensure_root(self):
        s = self.session
        if s.adb('shell', 'id', '-u').strip() == '0':
            root = True
        else:
            s.adb('root')
            time.sleep(1)
            s.adb('wait-for-device')
            root = s.adb('shell', 'id', '-u').strip() == '0'
        require(root, '专用模拟器无法取得 root，未完成/待核实用例无法执行')
        for server in (self.server_a, self.server_b):
            s.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
        import uiautomator2 as u2
        for attempt in range(3):
            try:
                s.device = u2.connect(s.serial)
                break
            except Exception:
                if attempt == 2:
                    raise
                time.sleep(2)
        self.device = s.device

    def run(self):
        s = self.session
        self.expected = [0, 0]
        self.prompt = 'manual-role-' + secrets.token_hex(5)
        self.ensure_root()
        s.launch()
        ui.wait_unconfigured(s)
        s.private_mkdir(CHAT_DIR)
        for suffix in ('.tmp', '.corrupt-1', '.corrupt-2'):
            s.private_write(chat.CONVO_PATH + suffix, self.canary.encode())
        self.clear(configured=False)
        ui.open_maintenance(s)
        ui.leave_maintenance_to_chat(s)
        self.pass_scenario('未配置空态清除临时文件和多份隔离副本，维护入口与系统返回可用')
        self.higher_version()
        self.configure('a', True, first=True)
        self.cancel_and_failure()
        self.failed_stream()
        self.cancel_while_waiting()
        self.late(5, 6)
        self.configure('a', False)
        self.late(7, 8)
        s.launch()
        ui.wait_contains(s, self.reply[8])
        self.recent()
        ui.open_settings(s)
        reasoning.scroll_settings_top(s)
        base, model, key = ui.field_texts(s)
        require((base, model) == (self.base_a, self.models['a']), '基础地址或模型丢失')
        require(ui.is_empty_key_field(key) and ui.saved_key_shown(s), '密钥丢失或回显')
        reasoning.ensure_settings_visible(s, '流式输出')
        require(reasoning.stream_switch_state(s) == 'false', '流式配置丢失')
        role.role_readback(s, self.prompt)
        ui.leave_settings(s)
        self.round_trip(10)
        self.configure('b', False)
        self.round_trip(9)
        self.pass_scenario('重启与换源实收仅含主动角色和新历史；密钥仍可用、换源必须重填')
        self.narrow()
        s.launch()
        ui.wait_empty(s)
        self.recent()
        self.pending_verification()
        self.incomplete_and_restart()
        self.effort_retained()
        s.launch()
        ui.wait_empty(s)
        self.recent()
        self.require_no_requests(*self.expected, '最终重启后')
        s.collect_logs()
        markers = [self.prompt, self.canary, self.stale_reply, *self.all_keys,
                   self.user[1], self.reply[1], self.user[2], self.user[3], self.reply[3],
                   self.user[5], self.reply[5], self.user[7], self.reply[7],
                   self.user[11], self.reply[11], self.user[12], self.reply[12]]
        for marker in markers:
            require(marker not in s.logs, '进程日志出现测试标记')
            require(not s.private_grep_files(marker), '应用私有目录残留测试标记')
        self.pass_scenario('重启空态和最近请求为空，私有目录与日志无抽查标记')
        return self.scenarios


if __name__ == '__main__':
    chat.main(ClearRun, __doc__, 'clear-')

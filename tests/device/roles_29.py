"""#29：专用 AVD 上通过设置页和两个本地 HTTPS 假服务验证角色隔离。"""

import json
import re
import time

import chat
import chat_ui as ui
import streaming_cases as sc
from harness import (PKG, chat_header, close_more_menu, find_text_node, node_center,
                     open_more_menu, pkg_nodes, require, until)


def _role(session, name):
    labels = (f'当前角色：{name}，切换角色', f'当前角色：{name}，等待回复，切换角色')
    until(lambda: ui.has_text(session.device, labels)
          and not ui.has_text(session.device, ('正在读取对话…', '正在读取本机对话与配置')),
          '未完成角色切换或设置保存')


def _list(session):
    device = session.device
    header, = until(lambda: [n for n in chat_header(device) or []
                             if n.get('enabled') == n.get('clickable') == 'true'],
                    '角色列表入口不可用')
    device.click(*node_center(header))
    return find_text_node(device, ('新建角色',), exact=False)


def switch(session, name):
    """从对话页选中角色，包括等待期间切到其他角色。"""
    _list(session)
    ui.click_text(session, (name, name + ' 等待回复', name + '等待回复', name + '\n等待回复'))
    until(lambda: not ui.has_text(session.device, ('新建角色',), exact=False), '角色列表未关闭')
    _role(session, name)


def _field(session, field, *, label=False):
    """按表单顺序向下查找 WebView 控件，不根据第几个输入框猜字段。"""
    device = session.device
    w, h = device.window_size()
    for _ in range(10):
        for node in pkg_nodes(device):
            if label:
                if field not in (node.get('text'), node.get('content-desc')):
                    continue
            elif node.get('resource-id', '').split('/')[-1] != field:
                continue
            x, y = node_center(node)
            if 0 < x < w and h * .08 < y < h * .94:
                return node if label else device(resourceId=node.get('resource-id'))
        device.swipe(int(w * .88), int(h * .76), int(w * .88), int(h * .46), duration=.35)
        time.sleep(.3)
    raise RuntimeError(f'设置页未找到可操作字段：{field}')


def _fill(session, field, value):
    target = _field(session, field)
    if target.get_text() != value:
        target.set_text(value)
        until(lambda: target.get_text() == value or (not value and target.get_text() in
              ('例如：说话温和、简洁的陪伴者。', None)), f'{field} 输入未生效', 5)
        ui.hide_keyboard_if_shown(session)


def _edit(session, create):
    device = session.device
    if create:
        device.click(*node_center(_list(session)))
    else:
        settings, _ = open_more_menu(device)
        require(settings.get('enabled') == 'true', '设置入口不可用')
        device.click(*node_center(settings))
    find_text_node(device, ('头像',))


def configure(session, *, name, base, model, key, prompt, stream=False, create=False,
              avatar=None, paste=False):
    """从对话页编辑或创建角色。key=None 仅选用已有服务，保留凭据。"""
    require(re.fullmatch(r'https://127\.0\.0\.1:[0-9]+/v1', base), '只允许本地 HTTPS 假服务')
    _edit(session, create)
    device = session.device
    _fill(session, 'role-settings-name', name)
    if avatar:
        ui.click_text(session, (avatar,))
    service = _field(session, 'role-settings-service')

    def choose(choice):
        service.click()
        option = device(className='android.widget.CheckedTextView', text=choice)
        require(option.wait(timeout=5), '模型服务选择项不存在')
        option.click()

    # WebView 的原生 select 不保证把选项标签放在控件 text 上。
    # 新建角色初始即为 New；只有此模式会渲染可编辑地址。发布包不依赖 CDP。
    if key is not None:
        if not create:
            choose('新建服务…')
        _fill(session, 'role-settings-base-url', base)
        if paste:
            _field(session, 'role-settings-api-key')
            ui.paste_settings_key_from_system_clipboard(session, key)
            ui.hide_keyboard_if_shown(session)
        else:
            _fill(session, 'role-settings-api-key', key)
    else:
        from context_26_helpers import WebView

        with WebView(session) as v:
            selected = '''(()=>{const s=q('#role-settings-service');
                          return s.value.startsWith('existing:') && !q('#role-settings-base-url') &&
                          s.selectedOptions[0]?.textContent.trim()===''' + json.dumps(base) + '})()'
            if not v.js(selected):
                choose(base)
                v.wait(selected, '未切换到指定的已保存服务')
        require(ui.is_empty_key_field(_field(session, 'role-settings-api-key').get_text() or ''),
                '选择已保存服务后回显了密钥')
    _fill(session, 'role-settings-model', model)
    _field(session, '仅 DeepSeek 官方 Flash 支持此设置。', label=True)
    toggle = _field(session, 'settings-streaming')
    require(toggle.info['checkable'], '流式开关缺少可读状态')
    if toggle.info['checked'] != stream:
        toggle.click()
        until(lambda: toggle.info['checked'] == stream, '流式输出设置未生效')
    _fill(session, 'settings-role', prompt or '')
    device.click(*node_center(_field(session, '保存', label=True)))
    _role(session, name)
    if create:
        ui.wait_empty(session, name=name)
    return name


class RolesRun(chat.ChatRun):
    def attempt(self, side, number, *, retry=False, fail=False, hold=False, stream=False, via=None):
        route = via or side
        server = self.server_a if route == 'a' else self.server_b
        key = 'a1' if route == 'a' else 'b'
        model = self.models[side]
        prompt = self.prompts[side]
        server.expect(role_prompt=prompt, model=model, stream=stream, key=self.keys[key])
        if fail:
            server.respond_status(503, self.canary)
        elif stream:
            server.respond_sse_script(sc.typical_sse_script(model, [self.reply[number]]))
        else:
            server.respond_ok(self.reply[number])
        if hold:
            server.hold_next()
        index = server.mark()
        if retry:
            ui.click_retry(self.session)
        else:
            ui.send_message(self.session, self.user[number])
        record = server.wait_for_request(index)
        require(not record.violations, f'本地请求不符合角色设置：{record.violations}')
        self.assert_keys(record, self.keys[key], self.other_keys(key))
        expected = [('system', prompt), *self.history[side], ('user', self.user[number])]
        require(record.messages() == [{'role': r, 'content': v} for r, v in expected],
                '角色设定、历史或当前消息不符')
        self.counts[route] += 1
        if not hold:
            if fail:
                ui.wait_contains(self.session, '模型服务暂时不可用')
                require(ui.retry_visible(self.session.device), '失败后无重试入口')
                require(not ui.hierarchy_contains(self.session, self.canary), '回显服务端错误正文')
            else:
                self.accept(side, number)
            self.check_counts()

    def accept(self, side, number):
        ui.wait_contains(self.session, self.reply[number])
        self.history[side].extend([('user', self.user[number]), ('assistant', self.reply[number])])

    def check_counts(self):
        self.require_no_requests(self.counts['a'], self.counts['b'], '逐角色实收次数')

    def absent(self, *markers):
        tree = self.session.device.dump_hierarchy()
        require(all(m not in tree for m in (*markers, *self.all_keys)), '界面泄漏密钥或其他角色数据')

    def save_failure(self):
        from context_26_helpers import WebView

        s = self.session
        original = s.private_read(chat.SETTINGS_PATH)
        mode = s.private_mode('no_backup/chat')
        require(re.fullmatch(r'[0-7]{3,4}', mode), '无法读取设置目录权限')
        ui.set_chat_input(s, self.user[9])
        ui.hide_keyboard_if_shown(s)
        _edit(s, False)
        self.absent()
        replacement = self.keys['a6']
        _fill(s, 'role-settings-api-key', replacement)
        ui.assert_key_input_visible(s, replacement)
        save = _field(s, '保存', label=True)
        try:
            s.private_chmod('no_backup/chat', '555')
            s.device.click(*node_center(save))
            find_text_node(s.device, ui.ERROR_SETTINGS_SAVE_FAILED_HINTS, exact=False)
            with WebView(s) as v:
                require(v.js('''q('#role-settings-api-key').value === ''' + json.dumps(replacement) +
                             ''' && !q('#role-settings-api-key').disabled &&
                             q('#role-settings-api-key').placeholder==='已保存，留空保持不变' &&
                             !q('.settings-save').disabled'''), '保存失败后新 Key 或旧凭据状态丢失')
            require(s.private_read(chat.SETTINGS_PATH) == original, '失败保存覆盖旧配置')
            self.check_counts()
        finally:
            s.private_chmod('no_backup/chat', mode)
        s.device.press('back')
        ui.click_text(s, ('放弃更改',))
        _role(s, '阿禾')
        require(ui.chat_input_text(s) == self.user[9], '设置返回丢失草稿')
        self.absent()
        s.device(className='android.widget.EditText', instance=0).set_text('')
        until(lambda: ui.chat_input_text(s) in ('', '输入消息…'), '设置返回后草稿未清空')
        self.check_counts()

    def busy(self):
        s = self.session
        d = s.device
        try:
            self.absent(self.user[8])
            self.attempt('a', 1, hold=True)
            switch(s, '小满')
            ui.wait_contains(s, '阿禾正在等回复，结束后可发送')
            require(not ui.retry_visible(d), '另一个角色等待时仍可重试')
            require(ui.chat_input_node(s).get('enabled') == 'false', '等待中可输入')
            require(ui.chat_input_text(s) == self.user[8], '等待时切回未保留非空草稿')
            require(find_text_node(d, ('发送',)).get('enabled') == 'false', '等待中可发送')
            settings, _ = open_more_menu(d)
            require(settings.get('enabled') == 'false', '等待中设置未禁用')
            close_more_menu(d)
            require(_list(s).get('enabled') == 'false', '等待中可新建角色')
            d.press('back')
            until(lambda: not ui.has_text(d, ('新建角色',), exact=False), '角色列表未关闭')
            self.check_counts()
        finally:
            self.server_a.release()
        until(lambda: ui.retry_visible(d), '原角色回复结束后当前角色未恢复重试')
        _role(s, '小满')
        self.absent(self.user[1], self.reply[1])
        require(ui.chat_input_text(s) == self.user[8] and
                find_text_node(d, ('发送',)).get('enabled') == 'true', '等待结束后草稿或发送未恢复')
        d(className='android.widget.EditText', instance=0).set_text('')
        until(lambda: ui.chat_input_text(s) in ('', '输入消息…') and
              find_text_node(d, ('发送',)).get('enabled') == 'false', '重试前未清空草稿')
        self.attempt('b', 2, retry=True)
        switch(s, '阿禾')
        self.accept('a', 1)
        self.absent(self.user[2], self.reply[2])
        self.pass_scenario('单在途、跨角色禁用、迟返归属与原失败轮手动重试')

    def review(self, side, server, other):
        from context_26_helpers import WebView, compare_messages

        with WebView(self.session) as v:
            v.wait('!q(".chat-waiting,.chat-retry,.chat-bubble-streaming")', '回看前回复尚未完成')
            v.menu('最近请求')
            detail = v.expanded()
            compare_messages(detail, server.wait_for_request(self.counts[side] - 1).messages())
            require(detail['overview'] == self.models[side] + ' · 流式开 · 思考不适用（未传参数） · 自定义',
                    '最近请求未显示当前角色的模型和参数')
            forbidden = [*self.all_keys, self.prompts[other], self.base_a, self.base_b,
                         *(text for _, text in self.history[other])]
            require(not any(x in detail['html'] for x in forbidden), '请求详情泄漏凭据、地址或其他角色内容')
            v.back()
        self.check_counts()

    def corrupt_settings(self):
        s = self.session
        s.adb('shell', 'am', 'force-stop', PKG)
        original = s.private_read(chat.SETTINGS_PATH)
        require(original and not any(k.encode() in original for k in self.all_keys), '设置文件缺失或含明文密钥')
        damaged = b'mina-test-roles-unreadable'
        try:
            s.private_write(chat.SETTINGS_PATH, damaged)
            s.launch()
            find_text_node(s.device, ('无法确认角色与设置，请重新检查',))
            self.absent('小满', '禾苗', self.user[1], self.user[2], self.reply[5], self.reply[6])
            require(not ui.editable_nodes(s.device) and not ui.retry_visible(s.device),
                    '设置异常时仍显示输入或重试')
            require(s.private_read(chat.SETTINGS_PATH) == damaged, '异常设置被覆盖')
        finally:
            s.adb('shell', 'am', 'force-stop', PKG)
            s.private_write(chat.SETTINGS_PATH, original)
        s.launch()
        _role(s, '小满')
        ui.wait_contains(s, self.reply[7])
        switch(s, '禾苗')
        ui.wait_contains(s, self.reply[5])
        self.check_counts()
        self.pass_scenario('损坏设置保留原文件并阻止访问；还原后两份历史仍在')

    def narrow(self):
        from context_26_helpers import WebView

        s = self.session
        require('Override' not in s.adb('shell', 'wm', 'size'), '尺寸已被覆盖，不能安全还原')
        density = int(s.adb('shell', 'wm', 'density').split()[-1])
        try:
            s.adb('shell', 'wm', 'size', f'{density * 2}x2400')
            s.launch()
            _role(s, '禾苗')
            with WebView(s) as v:
                v.wait('Math.abs(innerWidth-320)<=1', '未进入 320dp 窄屏')
                for name, side, avatar in [('禾苗', 'a', 'leaf'), ('小满', 'b', 'moon')]:
                    if side == 'b':
                        switch(s, name)
                    _edit(s, False)
                    expected = [name, avatar, self.models[side], self.prompts[side],
                                self.base_a if side == 'a' else self.base_b]
                    v.wait('''[q('#role-settings-name')?.value,
                               q('[name=role-settings-avatar]:checked')?.value,
                               q('#role-settings-model')?.value, q('#settings-role')?.value,
                               q('#role-settings-service')?.selectedOptions[0]?.textContent]
                               .every((x,i)=>x===''' + json.dumps(expected) + '[i])',
                           '角色名称、头像、模型、设定或服务未保留')
                    require(v.js('''q('#role-settings-api-key').value==='' &&
                               q('#role-settings-api-key').placeholder==='已保存，留空保持不变' &&
                               q('#settings-streaming').getAttribute('aria-checked')==='true' &&
                               q('#role-settings-effort-default').checked &&
                               all('[name=role-settings-effort]:disabled').length===4'''),
                            '密钥占位、全局流式或非目标思考强度不符')
                    self.absent()
                    _field(s, '保存', label=True)
                    v.wait('''(()=>{const b=q('.settings-save'), r=b.getBoundingClientRect();
                              return r.height>=48 && r.left>=0 && r.right<=innerWidth &&
                              b.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2))})()''',
                           '窄屏保存按钮不可达')
                    s.device.press('back')
                    v.wait('document.activeElement===q(\'button[aria-label="更多"]\') && !!q(\'.top-bar\')',
                           '返回焦点未落到更多')
                    _role(s, name)
        finally:
            s.adb('shell', 'wm', 'size', 'reset')
            require('Override' not in s.adb('shell', 'wm', 'size'), '未恢复尺寸')
        self.check_counts()
        self.pass_scenario('320dp 设置滚动与返回焦点、头像和服务回读、Key 不回显、非目标思考档位')

    def run(self):
        s = self.session
        self.history = {'a': [], 'b': []}
        self.counts = {'a': 0, 'b': 0}
        self.prompts = {'a': '本地设定甲', 'b': '本地设定乙'}
        s.launch()
        ui.wait_unconfigured(s)
        configure(s, name='小满', base=self.base_b, model=self.models['b'], key=self.keys['b'],
                  prompt=self.prompts['b'], create=True, avatar='月')
        switch(s, 'mina')
        ui.wait_unconfigured(s)
        require(not ui.retry_visible(s.device) and not ui.has_text(s.device, ('发送',)),
                '未配置角色可发送或重试')
        configure(s, name='阿禾', base=self.base_a, model=self.models['a'], key=self.keys['a1'],
                  prompt=self.prompts['a'], avatar='叶', paste=True)
        ui.wait_empty(s, name='阿禾')
        self.check_counts()
        self.pass_scenario('新建独立服务，未配置 mina 不自动绑定；系统剪贴板完整粘贴长 Key 并清理')
        switch(s, '小满')
        self.attempt('b', 2, fail=True)
        ui.set_chat_input(s, self.user[8])
        ui.hide_keyboard_if_shown(s)
        require(find_text_node(s.device, ('发送',)).get('enabled') == 'true', '非空草稿无法发送')
        switch(s, '阿禾')
        open_more_menu(s.device)
        ui.click_text(s, ('最近请求',))
        find_text_node(s.device, ('暂无请求详情',))
        self.absent(self.user[2], self.models['b'])
        s.device.press('back')
        _role(s, '阿禾')
        self.save_failure()
        self.busy()
        self.pass_scenario('只读保存失败保留新 Key；放弃后草稿保留，旧配置与长 Key 仍可实收')
        self.attempt('a', 3, fail=True)
        configure(s, name='阿禾', base=self.base_b, key=None, model=self.models['a'],
                  prompt=self.prompts['a'])
        self.attempt('a', 3, retry=True, via='b')
        self.models['a'] += '-changed'
        self.prompts['a'] += '修改'
        configure(s, name='禾苗', base=self.base_a, key=None, model=self.models['a'],
                  prompt=self.prompts['a'], stream=True)
        self.attempt('a', 5, stream=True)
        self.pass_scenario('同一角色在服务 A 失败后改用 B 重试，再切回 A，凭据随服务、历史随角色')
        switch(s, '小满')
        self.attempt('b', 6, stream=True)
        self.review('b', self.server_b, 'a')
        switch(s, '禾苗')
        self.review('a', self.server_a, 'b')
        switch(s, '小满')
        self.pass_scenario('改名换模型和设定后历史连续；双方流式请求、独立凭据和完整消息实收')
        try:
            self.attempt('b', 7, hold=True, stream=True)
            s.launch()
        finally:
            self.server_b.release()
        _role(s, '小满')
        ui.wait_interrupted(s)
        self.absent(self.reply[7], self.user[5])
        self.check_counts()
        self.attempt('b', 7, retry=True, stream=True)
        self.pass_scenario('进程重启选中原角色，未完成轮次不自动重发，手动重试沿用原历史')
        self.corrupt_settings()
        self.narrow()
        require(s.private_read(chat.OLD_SAVE_PATH) == chat.OLD_SAVE, '旧 2048 存档变化')
        require(chat.EVENTS_PATH in s.private_list(), '未找到诊断事件文件')
        s.collect_logs()
        require(all(pid.isdigit() for pid in s.pids) and s.logs.strip(), '进程或日志采样为空')
        events = s.private_read(chat.EVENTS_PATH)
        require(events, '诊断事件为空')
        markers = [text for turns in self.history.values() for _, text in turns]
        for marker in (*markers, self.user[8], self.user[9], *self.prompts.values(), self.canary, *self.all_keys):
            require(marker not in s.logs and marker.encode() not in events, '日志或诊断含私聊、设定或凭据')
        for key in (self.keys['a1'], self.keys['b'], self.keys['a6']):
            require(key not in s.logs and not s.private_grep_files(key), '日志或私有目录残留明文密钥')
        self.pass_scenario('旧 2048 文件不变，日志及应用私有目录无两个服务的明文密钥')
        return self.scenarios


if __name__ == '__main__':
    chat.main(RolesRun, __doc__, 'roles-29-')

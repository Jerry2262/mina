"""#27 专用 mina_api34/emulator-5554 调试包清除验收，需 Node >=22 和本地 HTTPS 材料。

重装调试包。仅用虚构数据、回环假服务和 run-as 临时权限故障；不 root。
退出矩阵原生触控打开菜单与范围层，其余使用 WebView DOM 激活及系统返回/按键；小屏仅检查布局与滚动。
瞬时清除中、写出撤销竞争、目录同步/掉电、在途转交与待查批次作废须单独核主机证据。
"""

from contextlib import ExitStack, contextmanager
import json
import os
import sys
import threading

import chat
from chat_ui import click_text
import roles_29
from context_26_helpers import WebView, compare_messages
from harness import PKG, open_more_menu, require
from role_cases import reply_json, reply_sse
from streaming_cases import typical_sse_script

A, B, C, D = NAMES = ('mina', '阿禾', '小满', '阿星')
PROFILE = 'ClearProfile：请叫我小林。'
CLEAR = '清除本机历史…'
ROOT = 'no_backup/chat'
MARKER = chat.CONVO_PATH + '.clear'
INCOMPLETE = '清除未完成，可能仍有本机数据。请检查存储空间后重试。'
PENDING = '暂时无法确认本机历史状态'
NOT_STARTED = '未能开始清除，历史仍保留。请稍后重试。'
MORE = 'button[aria-label="更多"]'

# 仅记录退出矩阵的控件和事件元数据，不读正文、表单值、地址或可访问名称。
_TRACE_START = '''(()=>{
    const events = [], types = ['keydown','keyup','click'];
    const node = e => ({tag:e?.tagName, classes:Array.from(e?.classList || [])});
    const capture = e => events.push({type:e.type, trusted:e.isTrusted, target:node(e.target),
        key:['Escape','Tab'].includes(e.key) ? e.key : e.key ? 'other' : null, escapeCode:e.code === 'Escape'});
    for (const type of types) window.addEventListener(type,capture,true);
    window.__minaCancelProbe = finish => {
        if (finish) {
            for (const type of types) window.removeEventListener(type,capture,true);
            delete window.__minaCancelProbe;
        }
        return {events, nativeEscapeDown:events.some(e=>e.type==='keydown' && e.trusted &&
                (e.key==='Escape' || e.escapeCode)), dialog:!!q('.clear-dialog'), menu:!!q('.menu-item'),
            layer:q('.clear-dialog-confirm')?'confirm':q('.clear-dialog-continue')?'scope':'none',
            activeElement:node(document.activeElement), more:document.activeElement===q('button[aria-label="更多"]'),
            focused:document.hasFocus(), ready:document.readyState, visibility:document.visibilityState};
    };
    return window.__minaCancelProbe(false);
})()'''


def convo(i):
    return f'{ROOT}/role-{i}/conversation.v1.json' if i else chat.CONVO_PATH


def copies(i):
    return f'no_backup/transfers/role-{i}.json'


@contextmanager
def chmod(session, path, mode):
    original = session.private_mode(path)
    try:
        session.private_chmod(path, mode)
        yield
    finally:
        session.private_chmod(path, original)


class ClearRun(chat.ChatRun):
    def launch(self):
        self.stack.close()
        self.session.launch()
        self.v = self.stack.enter_context(WebView(self.session))
        self.v.wait('!!q(\'button[aria-label="更多"]\')', '未回对话页')

    def configure(self, role, *, create=False, service='a', new=False, stream=True):
        require(create or role == self.role, '禁止编辑非当前角色')
        key = self.keys['a1' if service == 'a' else 'b'] if new else None
        roles_29.configure(self.session, name=role, base=self.base_a if service == 'a' else self.base_b,
                           model=self.models[service], key=key, prompt=self.prompts[role],
                           stream=stream, create=create)
        self.role, self.stream, self.service = role, stream, service
        self.count += int(create)
        self.quiet()

    def switch(self, name):
        if self.role != name:
            roles_29.switch(self.session, name)
            self.role = name
        self.v.wait(f'q(".role-button")?.ariaLabel?.startsWith("当前角色：{name}，")', '角色不符')

    def quiet(self):
        require(self.marks() == tuple(self.expected), '出现非预期网络请求')

    def receive(self, server):
        i = int(server is self.server_b)
        index = self.expected[i]
        record = server.wait_for_request(index)
        self.expected[i] += 1
        self.quiet()
        require(not record.violations and not any(k in record.body_text for k in self.all_keys),
                '实收协议、Key 或模型错误')
        return record

    def send(self, question, answer, *, history=(), memory=None, partial=False, gate=None):
        v = self.v
        self.quiet()
        server = self.server_a if self.service == 'a' else self.server_b
        model = self.models[self.service]
        systems = (self.prompts[self.role], PROFILE)
        server.expect(stream=self.stream, system_messages=None if memory else systems, reasoning_effort=None)
        if gate and self.stream:
            frames = typical_sse_script(model, [answer, self.stale_reply], include_role=False)
            server.respond_sse_script([frames[0], (gate, b''.join(frames[1:]))])
        elif self.stream:
            server.respond_sse_script(reply_sse(model, answer, finish_reason='length' if partial else 'stop'))
        else:
            server.respond_json(reply_json(model, answer))
            if gate:
                server.hold_next()
        v.fill('.chat-input', question)
        v.click('.chat-send')
        record = self.receive(server)
        messages = record.json['messages']
        expected = [dict(role='system', content=x) for x in systems]
        if memory:
            require(len(messages) >= 4 and memory in messages[2]['content'], '清除前未选入记忆')
            expected.append(dict(role='system', content=messages[2]['content']))
        for user, reply in history:
            expected.extend([dict(role='user', content=user), dict(role='assistant', content=reply)])
        expected.append(dict(role='user', content=question))
        require(messages == expected, '实收与角色设定、档案、记忆、完整轮次和本次输入不符')
        if gate:
            if self.stream:
                v.wait(f't(".chat-bubble-streaming")?.includes({json.dumps(answer)})', '未见在途正文')
            else:
                v.wait('!!q(".chat-waiting")', '未见整包等待态')
        elif partial:
            v.wait(f'!!q(".chat-retry") && t(".chat-partial")?.includes({json.dumps(answer)})', '失败残文缺失')
        else:
            self.wait_answer(answer)
        return record

    def wait_answer(self, answer):
        self.v.wait('!q(".chat-waiting,.chat-retry,.chat-bubble-streaming") && '
                    f'texts(".chat-bubble-assistant").at(-1)?.endsWith({json.dumps(answer)})', '最终回复不符')

    def recent(self, record):
        v = self.v
        v.menu('最近请求')
        detail = v.expanded()
        compare_messages(detail, record.json['messages'])
        if len(record.json['messages']) == 3:
            require(detail['states'][4] == '无' and not detail['recent'] and not detail['quotes']
                    and not detail['memory'], '清后首次回看仍有历史')
            v.click('.request-turn-select')
            v.wait('all(".request-turn-option-label").length===1', '仍可回看清前轮次')
            v.click('.request-turn-select')
            v.wait('!q(".request-turn-option-label")', '轮次层未关闭')
        v.back()
        self.quiet()

    def empty(self, *, deep=True):
        v = self.v
        v.wait(f't(".chat-state-message")==="还没有对话，和{self.role}说点什么吧" && '
               'q(".chat-input")?.value==="" && !q(".chat-bubble,.chat-retry,.chat-failure,.chat-partial,.chat-waiting")',
               '清除后聊天、草稿或失败态未清空')
        if deep:
            v.menu('最近请求')
            v.wait('t(".request-state-title")==="暂无请求详情" && !q(".request-detail,.request-turn-select")',
                   '仍有旧对话请求')
            v.click('[role=tablist] [role=tab]:last-child')
            v.wait('t(".request-state-title")==="暂无记忆整理记录"', '仍有旧整理请求')
            v.back()
            v.menu('角色记忆')
            v.wait('t(".memory-state-title")==="还没有记忆" && !q(".memory-card,.memory-proposal-banner,.memory-transfer-pending,.memory-proposal")',
                   '记忆、提案或副本尚存')
            v.back()
        self.quiet()

    def absent(self, *markers):
        for marker in markers:
            require(not self.session.private_grep_files(marker) and marker not in self.v.js('t("body")'),
                    '清后旧标记仍在私有文件或页面中')

    def files_empty(self, targets):
        paths = set(self.session.private_list())
        require(MARKER not in paths and MARKER + '.tmp' not in paths, '清除标记残留')
        for i in targets:
            root = f'no_backup/memory/role-{i}/'
            require(not any(p.startswith(convo(i)) or (p.startswith(root) and p != root + 'revision')
                            for p in paths), '对话、临时/隔离副本、记忆正文或索引代次残留')
            if copies(i) in paths:
                require(json.loads(self.session.private_read(copies(i)))['copies'] == [], '转交区仍有副本')

    def scope(self, everyone=False, *, blocked=None, native=False):
        v = self.v
        if native:
            # DOM 激活不能取得 Android WebView 输入焦点。只原生点更多和清除菜单项。
            open_more_menu(self.session.device)
            click_text(self.session, (CLEAR,))
        else:
            v.menu(CLEAR)
        v.wait('!!q(".clear-dialog[role=dialog][aria-modal=true] .clear-dialog-continue") && '
               'document.activeElement===q(".clear-dialog-cancel")', '范围层缺失或未聚焦取消')
        labels = [f'仅当前角色：{self.role}']
        if self.count > 1:
            labels.append(f'全部角色（{self.count} 个）')
        require(v.js('texts(".clear-scope-label")') == labels and
                v.js('texts(".clear-scope-option[aria-checked=true] .clear-scope-label")') == labels[:1],
                '范围选项、角色数量或默认选择不符')
        if blocked:
            require(v.js('q(".clear-scope-option").disabled && q(".clear-dialog-continue").disabled && '
                         't(".clear-scope-reason")') == blocked, '未阻止不可清除的范围')
            return
        if everyone:
            require(self.count > 1, '单角色不应选择全部')
            v.click('.clear-scope-option:last-of-type')
            v.wait('t(".clear-scope-option[aria-checked=true] .clear-scope-label")==="全部角色（%d 个）"' % self.count,
                   '未选中全部角色')

    def confirm(self, everyone=False):
        v = self.v
        v.click('.clear-dialog-continue')
        v.wait('!!q(".clear-dialog-confirm") && document.activeElement===q(".clear-dialog-cancel")',
               '确认层缺失或未聚焦取消')
        who = '全部角色' if everyone else self.role
        require(v.js('t(".clear-dialog-title")') == f'清除{who}的本机历史？' and
                v.js('t(".clear-dialog-confirm")') == f'清除{who}的历史', '确认范围发生变化')
        lines = v.js('texts(".clear-dialog-body p")')
        wanted = ['聊天、草稿、失败和未完成轮次、最近请求、角色记忆', '无法恢复',
                  '保留角色、设定、个人档案、模型配置与密钥', '已发送给外部服务的数据无法撤回。']
        if everyone:
            wanted += ['将清除所有角色的聊天', '角色间转交的副本（包括全部已收到的副本）']
            require('其他角色的历史与记忆不变' not in ''.join(lines), '全部范围错误承诺保留')
        else:
            wanted += [f'将清除{who}的聊天', '它从其他角色收到的转交副本', '其他角色的历史与记忆不变',
                       f'其他角色已收到的、来自{who}的记忆副本不会随这次清除消失']
        require(all(any(text in line for line in lines) for text in wanted), '删除、保留或外部边界说明不完整')

    def trace(self, second, action, phase):
        finish = phase in ('timeout', 'after', 'focus-failed')
        state = self.v.js(_TRACE_START if phase == 'before-menu' else
                          f'window.__minaCancelProbe?.({json.dumps(finish)})')
        with (self.out / 'cancel-trace.jsonl').open('a', encoding='utf-8') as log:
            log.write(json.dumps(dict(second=second, action=action, phase=phase, state=state)) + '\n')
        return state

    def key_focus(self, second, action, target, *, scope=False):
        layer = 'confirm' if second and not scope else 'continue'
        try:
            self.v.wait(f'document.hasFocus() && !!q(".clear-dialog .clear-dialog-{layer}") && '
                        f'document.activeElement===q(".clear-dialog-{target}")',
                        f'原生输入未验证：文档或按钮未聚焦 second={second}, action={action}, target={target}')
        except TimeoutError:
            self.trace(second, action, 'focus-failed')
            raise

    def cancel(self, action, *, second=None):
        if second is not None:
            self.key_focus(second, action, 'cancel')
            before = self.trace(second, action, 'before')
            if action == 'escape':
                require(before and before['focused'] and not before['nativeEscapeDown'], '原生 Escape 前置焦点或事件异常')
        if action == 'back':
            self.session.device.press('back')
        elif action == 'escape':
            self.session.adb('shell', 'input', 'keyevent', 'KEYCODE_ESCAPE')
        else:
            self.v.click('.clear-dialog-' + action)
        try:
            self.v.wait('!q(".clear-dialog,.menu-item") && document.activeElement===q(\'button[aria-label="更多"]\')',
                        f'未退出清除流程或焦点未回更多：second={second}, action={action}')
        except TimeoutError as exc:
            if second is not None:
                try:
                    state = self.trace(second, action, 'timeout')
                except Exception as error:
                    state = {'traceError': type(error).__name__}
                raise TimeoutError(f'{exc}；退出后状态：{state}') from exc
            raise
        if second is not None:
            after = self.trace(second, action, 'after')
            if action == 'escape':
                require(after and after['nativeEscapeDown'] and after['focused'] and after['more']
                        and not after['dialog'] and not after['menu'], '原生 Escape 未见可信按下事件或焦点未归更多')
        self.quiet()

    def perform(self, everyone=False, *, fault=None):
        s, v = self.session, self.v
        settings = s.private_read(chat.SETTINGS_PATH)
        self.scope(everyone)
        self.confirm(everyone)
        v.click('.clear-dialog-confirm')
        if fault == NOT_STARTED:
            v.wait(f't(".app-clear-notice-error")==={json.dumps(NOT_STARTED)}', '未报告未开始')
            require(MARKER not in s.private_list() and not v.js('!!q(".app-clear-notice-success")'), '未开始却提交或误报成功')
        elif fault == INCOMPLETE:
            self.locked(INCOMPLETE)
        else:
            who = '全部角色' if everyone else self.role
            v.wait(f't(".app-clear-notice-success")==="已清除{who}的本机历史"', '未显示正确范围的成功提示')
            self.empty(deep=False)
            self.files_empty(range(self.count) if everyone else [NAMES.index(self.role)])
        require(settings == s.private_read(chat.SETTINGS_PATH), '同角色清除改写配置或凭据')
        self.quiet()

    def locked(self, state):
        v = self.v
        action = '重试清除' if state == INCOMPLETE else '重新检查'
        v.wait(f't(".clear-state-message")==={json.dumps(state)} && t(".clear-state-action")==="{action}"',
               '未完成或待核实状态与操作不符')
        require(v.js('!q(".app-clear-notice-success,.role-button:not(:disabled)") && '
                     'all(".chat-input,.chat-send,.chat-retry,.chat-bubble").every(e=>!e.getClientRects().length || !!e.closest("[inert]"))'),
                '故障时仍开放聊天或切角色')
        require(not any(x in v.js('document.body.innerText') for x in self.fault_texts), '故障时暴露历史')
        v.click(MORE)
        v.wait('!!q(".menu-item")', '故障时无法打开菜单')
        require(v.js('texts(".menu-item:not(:disabled)")') == ['更新与诊断'] and
                v.js('all(".menu-item:disabled").length') >= 5, '未完成时应只开放维护')
        self.session.device.press('back')
        v.wait('!q(".menu-item") && !!q(".clear-state-action")', '返回绕过清除锁')
        self.quiet()

    def recovery(self, everyone):
        s = self.session
        self.switch(A)
        self.send(self.user[8], self.reply[8])
        self.switch(B)
        self.send(self.user[9], self.reply[9])
        self.fault_texts = [self.user[8], self.reply[8], self.user[9], self.reply[9]]
        outside = s.private_read(convo(0))
        retained = s.private_read(convo(1))
        expected = dict(version=1, kind='all' if everyone else 'current', targets=list(range(self.count)) if everyone else [1])
        with chmod(s, ROOT + '/role-1', '555'):
            self.perform(everyone, fault=INCOMPLETE)
            require(json.loads(s.private_read(MARKER)) == expected, '清除标记未冻结所选范围')
            if everyone:
                require(convo(0) not in s.private_list(), '未构造出部分删除')
            else:
                require(s.private_read(convo(0)) == outside, '清当前误删其他角色')
            self.launch()
            self.locked(INCOMPLETE)
            with chmod(s, MARKER, '000'):
                self.launch()
                self.locked(PENDING)
                require(s.private_read(convo(1)) == retained, '待核实时修改了未删文件')
            self.v.click('.clear-state-action')
            self.locked(INCOMPLETE)
            require(json.loads(s.private_read(MARKER)) == expected, '重启或核实改写了冻结范围')
        self.v.click('.clear-state-action')
        self.v.wait('!q(".clear-state-panel") && !!q(".role-button")', '重试清除未恢复')
        self.switch(B)
        self.empty()
        self.files_empty(expected['targets'])
        self.launch()
        self.switch(A)
        if everyone:
            self.empty()
            self.absent(*self.fault_texts)
        else:
            self.wait_answer(self.reply[8])
            require(s.private_read(convo(0)) == outside, '恢复清除误改范围外对话')
            self.perform()
        self.pass_scenario(expected['kind'] + '：未完成→重启→标记不可读待核实→核实→原范围重试→重启')

    def single(self):
        s = self.session
        self.configure(A, new=True)
        self.v.menu('个人档案')
        self.v.fill('#profile-text', PROFILE)
        self.v.click('.profile-save')
        self.v.wait('!q(".profile-root") && !!q(".chat-input")', '保存档案未返回')
        self.send(self.user[1], self.reply[1])
        original = s.private_read(convo(0))
        with chmod(s, convo(0), '000'):
            self.launch()
            self.scope(blocked='无法读取本机对话，请检查存储后重启')
            self.cancel('cancel')
        require(s.private_read(convo(0)) == original, '读取异常改动历史')
        self.launch()
        self.wait_answer(self.reply[1])
        self.v.fill('.chat-input', self.user[2])
        for second in (False, True):
            for action in ('cancel', 'back', 'backdrop', 'escape'):
                start = self.trace(second, action, 'before-menu')
                require(not start['dialog'] and not start['menu'], '原生打开菜单前仍有浮层')
                self.scope(native=True)
                self.trace(second, action, 'after-menu')
                if second:
                    self.key_focus(second, action, 'cancel', scope=True)
                    self.confirm()
                    if action == 'cancel':
                        for current, suffix in (('cancel', 'confirm'), ('confirm', 'cancel')):
                            self.key_focus(second, action, current)
                            self.trace(second, action, 'before-tab-' + current)
                            s.adb('shell', 'input', 'keyevent', 'KEYCODE_TAB')
                            self.key_focus(second, action, suffix)
                            self.trace(second, action, 'after-tab-' + suffix)
                self.cancel(action, second=second)
                self.wait_answer(self.reply[1])
                require(self.v.js('q(".chat-input").value') == self.user[2] and s.private_read(convo(0)) == original,
                        '取消改变草稿或历史')
        with chmod(s, ROOT, '555'):
            self.perform(fault=NOT_STARTED)
        require(s.private_read(convo(0)) == original and self.v.js('q(".chat-input").value') == self.user[2],
                '未开始却丢失草稿或历史')
        self.wait_answer(self.reply[1])
        self.pass_scenario('单角色范围、两层取消/返回/外点/Escape、确认焦点循环、读取异常及未开始保留')
        for suffix in ('.tmp', '.corrupt-123'):
            s.private_write(convo(0) + suffix, original)
        self.perform()
        self.empty()
        self.absent(self.user[1], self.reply[1], self.user[2])
        self.send(self.user[3], self.reply[3], partial=True)
        self.scope()
        self.confirm()
        self.cancel('back')
        require(self.v.js('!!q(".chat-retry")') and self.reply[3] in (self.v.js('t(".chat-partial")') or ''),
                '取消后残文丢失')
        self.perform()
        self.empty()
        self.absent(self.user[3], self.reply[3])
        first = self.send(self.user[4], self.reply[4])
        self.recent(first)
        self.launch()
        self.wait_answer(self.reply[4])
        history = [(self.user[4], self.reply[4])]
        self.recent(self.send(self.user[5], self.reply[5], history=history))
        history.append((self.user[5], self.reply[5]))
        self.configure(A, service='b', new=True, stream=False)
        self.recent(self.send(self.user[6], self.reply[6], history=history))
        self.absent(self.user[1], self.user[3], self.reply[3])
        self.perform()
        self.pass_scenario('失败残文、临时及隔离文件清除；立即/重启/换服务与模型实收及 #26 逐条一致')

    def future_version(self):
        s = self.session
        self.files_empty([0])
        higher = b'{"version":2,"last_attempt_id":9,"messages":[],"future":true}'
        s.adb('shell', 'am', 'force-stop', PKG)
        s.private_write(convo(0), higher)
        self.launch()
        self.scope(blocked='本机对话来自更新版本，请先更新应用')
        self.cancel('cancel')
        s.adb('shell', 'am', 'force-stop', PKG)
        require(s.private_read(convo(0)) == higher, '更高版本文件被改动')
        s.private_remove(convo(0))  # 仅移除刚刚逐字核对过的高版本夹具。
        self.launch()
        self.empty(deep=False)
        self.pass_scenario('更高版本禁止确认，保留文件')

    def delayed(self, outside=False):
        server = self.server_a if self.service == 'a' else self.server_b
        event = threading.Event()
        answer = self.reply[7] if self.stream else self.stale_reply
        try:
            record = self.send(self.user[7], answer, gate=event)
            self.scope()
            self.confirm()
            self.cancel('cancel')
            require(not record.completed and self.v.js('!!q(".chat-bubble-streaming,.chat-waiting")'), '取消中止原请求')
            if outside:
                self.switch(B)
            self.perform()
            require(not record.completed, '旧回复已提前释放')
            if not outside:
                new = self.send(self.user[10], self.reply[10])
                require(not record.completed, '新轮次前旧响应已放行')
        finally:
            event.set()
            server.release()
        server.wait_for_request_completed(self.expected[int(server is self.server_b)] - (1 if outside else 2))
        if outside:
            self.empty()
            self.switch(A)
            self.wait_answer(answer + self.stale_reply)
            self.recent(record)
            self.pass_scenario('清 B 不干扰 A 在途流式请求及回看')
        else:
            self.wait_answer(self.reply[10])
            self.recent(new)
            self.absent(self.user[7], answer, self.stale_reply)
            self.launch()
            self.wait_answer(self.reply[10])
            self.absent(self.user[7], answer, self.stale_reply)
            self.pass_scenario(('流式' if self.stream else '整包') + '旧回复在新轮次完成后释放，重启不复活')
        self.perform()

    def organize(self, title, *, save, late=False):
        v = self.v
        question = '我喜欢' + title
        self.send(question, '记下了' + title)
        entry = dict(title=title, body=question, kind='user_statement', time='现在', participants=['你'],
                     tags=[title], source_turns=[1])
        payload = json.dumps({'proposals': [dict(op='add', entry=entry)]}, ensure_ascii=False)
        self.server_a.expect(stream=False, system_messages=None, reasoning_effort=None)
        self.server_a.respond_json(reply_json(self.models['a'], payload))
        v.menu('角色记忆')
        v.click('.memory-organize-button')
        if late:
            self.server_a.hold_next()
        try:
            v.click('.memory-confirm-panel .primary-button')
            request = self.receive(self.server_a)
            require(question in request.json['messages'][-1]['content'] and PROFILE not in request.body_text,
                    '整理未使用预期来源')
            if late:
                v.wait('t(".memory-state-title")?.includes("正在整理")', '未见在途整理')
                v.back()
                self.perform()
                require(not request.completed, '清除前整理已结束')
        finally:
            if late:
                self.server_a.release()
        if late:
            self.server_a.wait_for_request_completed(self.expected[0] - 1)
            self.empty()
            self.launch()
            self.empty()
            self.absent(title)
            self.pass_scenario('在途整理清除后放行，提案及整理回看未复活')
            return
        v.wait(f't(".memory-proposal-title")==="{title}"', '未形成预期提案')
        if save:
            if not v.js('q(".memory-proposal-checkbox").checked'):
                v.click('.memory-proposal-checkbox')
            v.click('.memory-proposal .memory-actions-row .primary-button')
            v.wait(f't(".memory-main")?.includes("{title}")', '未保存原生记忆')
        else:
            self.session.device.press('back')
            v.wait('!!q(".memory-proposal-banner")', '未保留待确认提案')
        v.back()
        self.quiet()

    def transfer(self, title, target):
        v = self.v
        v.menu('角色记忆')
        v.click('.memory-transfer-button')
        v.wait(f't(".memory-transfer-candidate .memory-proposal-title")==="{title}"', '记忆不在转交候选')
        v.click('.memory-transfer-candidate input')
        v.click('.memory-transfer-select .primary-button')
        i = NAMES.index(target)
        choice = f'.memory-target-choice input[value="{i}"]'
        v.wait(f't(\'{choice} ~ .memory-choice-body .memory-choice-label\')==="{target}"', '目标角色不符')
        v.click(choice)
        v.click('.memory-transfer-target .primary-button')
        v.wait(f't(".memory-transfer-preview")?.includes("{title}") && t(".memory-transfer-preview .primary-button")?.includes("{target}")',
               '转交预览不符')
        v.click('.memory-transfer-preview .primary-button')
        v.wait('!!q(".memory-main")', '转交未提交')
        v.back()
        self.switch(target)
        self.memory_visible(title, copy=True)
        self.quiet()

    def memory_visible(self, title, *, copy):
        self.v.menu('角色记忆')
        selector = '.memory-transfer-card' if copy else '.memory-card'
        self.v.wait(f't("{selector}")?.includes("{title}")', '范围外记忆或副本不可见')
        self.v.back()

    def chain(self, title, *, everyone):
        s = self.session
        self.switch(A)
        self.organize(title, save=True)
        self.send('再说说饮品', '好的', history=[('我喜欢' + title, '记下了' + title)], memory=title)
        kept = {}
        for i, target in enumerate(NAMES[1:], 1):
            self.transfer(title, target)
            data = s.private_read(copies(i))
            entries = json.loads(data)['copies']
            require(len(entries) == 1 and len(entries[0]['origin']['chain']) == i and title.encode() in data,
                    '实际转交持有者或来源链不符')
            kept[i] = data
            if i == 1 and not everyone:
                self.switch(D)
                self.send(self.user[11], self.reply[11])
                self.perform()
                self.switch(A)
                self.memory_visible(title, copy=False)
                self.switch(B)
                self.memory_visible(title, copy=True)
                require(s.private_read(copies(1)) == data, '清无关角色改写副本')
        if everyone:
            self.v.fill('.chat-input', self.user[12])
            self.scope(True)
            self.confirm(True)
            self.cancel('back')
            require(self.v.js('q(".chat-input").value') == self.user[12], '取消全部丢失草稿')
            self.perform(True)
            self.launch()
            for name in NAMES:
                self.switch(name)
                self.empty()
            self.files_empty(range(4))
        else:
            for i, name in enumerate(NAMES):
                self.switch(name)
                self.memory_visible(title, copy=i > 0)
                self.perform()
                self.empty()
                self.launch()
                self.empty()
                self.files_empty(range(i + 1))
                for j in range(i + 1, 4):
                    require(s.private_read(copies(j)) == kept[j], '清除源或中间角色改动下游独立副本')
                    self.switch(NAMES[j])
                    self.memory_visible(title, copy=True)
            self.switch(A)
        self.absent(title)
        self.recent(self.send('再说说饮品', '没有旧记忆'))
        self.perform()
        self.pass_scenario('真实整理及 A→B→C→D 转交：' + ('全清全部删除' if everyone else '逐角色清除保留下游，清无关角色不改源或目标'))

    def narrow(self):
        s = self.session
        require('Override' not in s.adb('shell', 'wm', 'size'), '已有尺寸覆盖')
        density = int(s.adb('shell', 'wm', 'density').split()[-1])
        font = s.adb('shell', 'settings', 'get', 'system', 'font_scale')
        try:
            s.adb('shell', 'wm', 'size', f'{2*density}x{4*density}')
            s.adb('shell', 'settings', 'put', 'system', 'font_scale', '2.0')
            self.launch()
            require(float(s.adb('shell', 'settings', 'get', 'system', 'font_scale')) == 2 and
                    self.v.js('Math.abs(innerWidth-320)<=1'), '未进入 320dp/200% 环境')
            self.scope(True)
            for layer in ('范围', '确认'):
                if layer == '确认':
                    self.confirm(True)
                require(self.v.js('''(()=>{const b=q('.clear-dialog-body');b.scrollTop=b.scrollHeight;
                    return b.clientHeight>0 && b.scrollTop+b.clientHeight>=b.scrollHeight-1 &&
                    b.scrollWidth<=b.clientWidth+1 && all('.clear-dialog button').every(e=>{
                      const r=e.getBoundingClientRect();return r.width>=48 && r.height>=48 &&
                        r.left>=0 && r.right<=innerWidth && (!e.closest('.clear-dialog-actions') ||
                        (r.top>=0 && r.bottom<=innerHeight))})})()'''), layer + '层滚动、宽度或按钮尺寸不符')
                s.device.screenshot(str(self.out / f'narrow-{layer}.png'))
            self.cancel('cancel')
        finally:
            try:
                if font == 'null':
                    s.adb('shell', 'settings', 'delete', 'system', 'font_scale')
                else:
                    s.adb('shell', 'settings', 'put', 'system', 'font_scale', font)
            finally:
                s.adb('shell', 'wm', 'size', 'reset')
        self.pass_scenario('320dp/200% 两层滚动、48px DOM 尺寸、取消')

    def run(self):
        self.expected = [0, 0]
        self.role, self.count = A, 1
        self.prompts = {name: f'ClearRole{i}：请简答。' for i, name in enumerate(NAMES)}
        with ExitStack() as self.stack:
            self.launch()
            self.single()
            self.future_version()
            self.delayed()
            self.configure(A, stream=True)
            self.delayed()
            self.organize('待确认薄荷茶', save=False)
            self.perform()
            self.empty()
            self.absent('待确认薄荷茶')
            self.pass_scenario('清除待确认提案和整理回看')
            self.organize('迟到橘子茶', save=False, late=True)
            for role in NAMES[1:]:
                self.configure(role, create=True)
            self.switch(A)
            self.delayed(outside=True)
            self.chain('晴空蓝莓茶', everyone=False)
            self.chain('晚霞柠檬茶', everyone=True)
            self.recovery(False)
            self.recovery(True)
            self.v.menu('个人档案')
            self.v.wait(f'q("#profile-text")?.value==="{PROFILE}"', '清除后档案不符')
            self.v.back()
            self.narrow()
            self.require_no_requests(*self.expected, '清除、回看或维护')
            require(self.session.private_read(chat.OLD_SAVE_PATH) == chat.OLD_SAVE, '误删无关存档')
            self.session.collect_logs()
            for key in (self.keys['a1'], self.keys['b']):
                require(key not in self.session.logs and not self.session.private_grep_files(key), '发现明文凭据')
            require(not any(x in self.session.logs for x in [*self.user.values(), *self.reply.values(),
                                                             self.stale_reply, PROFILE, '晴空蓝莓茶', '晚霞柠檬茶']),
                    '日志出现测试正文')
        return self.scenarios


if __name__ == '__main__':
    # 与其他套件共用锁目录；抢锁失败立即退出，不等待后误操作下一轮验收。
    if '--help' not in sys.argv and '-h' not in sys.argv:
        require(os.environ.get('ANDROID_AVD_HOME'), '请先设置专用 AVD 锁目录')
    chat.LOCK_TIMEOUT = 0
    chat.main(ClearRun, __doc__, 'clear-')

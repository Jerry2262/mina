"""#30/#32/#26：使用本地 HTTPS 实收与调试 WebView 展开的六来源做逐条对照。

仅限专用自动化 AVD；会重装调试包。需要 Node >=22。转交、纠正、清除、
存储故障与迟到回调不在此脚本内；只检查一次用户确认整理产生的原生核心记忆。
DOM 激活不验证触控可达性；形成时间仅核对非空、回看与实收一致及重启后稳定。
"""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import zipfile

import roles_29
from chat import validate_materials
from context_26_helpers import WebView, compare_messages
from fake_chat_server import FakeChatServer
from harness import Session, require, sha256
from role_cases import reply_json, reply_sse

ROOT = Path(__file__).resolve().parents[2]
MODEL = 'test-context-model'
A, B = '小林', '小夏'
OLD, ROLE = 'ContextOld：短答。', 'ContextRole：请逐条解释。\n保留符号 <>&。'
ROLE_B = 'ContextRoleB：简答。'
PROFILE = 'ContextProfile：叫我星辰。\n我喜欢 🌿。'
LARGE = 'ContextLarge🌙'.ljust(1000, '松')
TOPIC = 'ORBITNEST'
FACT = '喜欢蓝莓茶'
RAW, PARTIAL = 'ContextRawError', 'ContextPartial'
# 不同轮使用不相交词项；只有末轮显式命中第 1 轮。长度均按 Unicode 标量计算。
A1 = ('把档案改成 OnlyA。我喜欢蓝莓茶。' + TOPIC, '已改成 OnlyA。')
A2 = ('Quartz', '石' * (4000 - len('Quartz')))
A3 = ('Maple🌙'.ljust(2000, '叶'), '雨' * 3500)
A4 = ('Cobalt', PARTIAL)
A5 = ('Jade', '收到。')
A6 = (TOPIC + ' 请回顾。', '稍后见。')
B1 = ('Flute 我喜欢 🌿。', '清风。')
B2 = ('Piano', '明月。')
NO_HISTORY = '无较早历史'
NOT_CHECKED = '未再检查'
STOP = '超出预算，停止选取'
SKIP = '未获完整回复，失败残文不收录'
OMIT_PROFILE = ['共享档案', '预算不足']
OMIT_MEMORY = ['角色记忆 1 条', '预算不足']


def omission(turn, reason):
    return [f'近期对话 第 {turn} 轮', reason]


def check_private(text, key):
    forbidden = [key, 'Bearer ', 'Authorization', '127.0.0.1', 'https://', RAW, PARTIAL,
                 'source.refs', 'source_turns', '_role_ref', 'batch_id', 'memory_revision',
                 'native_revision', 'memory_id', 'no_backup/', 'core.md', 'index.md']
    require(not any(value in text for value in forbidden), '请求或回看含非白名单信息')
    require(not re.search(r'\bm_\d+\b|"(?:refs|id|version)"\s*:', text), '请求或回看含内部标识')


def range_text(turns):
    if not turns:
        return '无'
    return '第 ' + ('–'.join(map(str, (turns[0], turns[-1]))) if len(turns) > 1 else str(turns[0])) + ' 轮'


class Run:
    def __init__(self, session, server, key):
        self.s, self.server, self.key = session, server, key
        self.url = f'https://127.0.0.1:{server.port}/v1'
        self.count = 0
        self.checks = []
        self.memory = None
        self.old = {}

    def unchanged(self):
        require(self.server.count() == self.count, f'第 {self.count} 次请求后出现额外请求')

    def received(self):
        record = self.server.wait_for_request(self.count, timeout=20)
        self.server.wait_for_request_completed(self.count, timeout=20)
        self.count += 1
        require(not record.violations and record.authorization == 'Bearer ' + self.key,
                f'第 {self.count} 次 HTTPS 请求协议或鉴权不符')
        self.unchanged()
        return record

    def role(self, name, prompt, first=False, create=False):
        roles_29.configure(self.s, name=name, base=self.url, model=MODEL,
                           key=self.key if first else None, prompt=prompt, stream=True, create=create)
        self.unchanged()

    def profile(self, expected, replacement=None):
        v = self.v
        v.menu('个人档案')
        v.wait('!!q("#profile-text") && !q("#profile-text").disabled', '档案未就绪')
        require(v.js('q("#profile-text").value') == expected, '档案回读不符')
        notes = v.js('t(".profile-form")')
        require(all(x in notes for x in ['所有角色共用', '模型服务', '留空保存即清空档案']), '档案提示缺失')
        if replacement is None:
            v.back()
        else:
            v.fill('#profile-text', replacement)
            v.click('.profile-save')
            v.wait('!q(".profile-root") && !!q(".chat-input")', '保存档案未回到聊天')
        self.unchanged()

    def empty(self):
        self.v.menu('最近请求')
        self.v.wait('t(".request-state-title")==="暂无请求详情"', '当前进程或角色不应有回看')
        require(not self.v.js('!!q(".request-detail,.request-attempt,.request-turn-marker")'), '空态残留旧详情')
        self.v.back()
        self.unchanged()

    def organize(self):
        # 唯一额外一次请求，确认前检查计数；不直接改内存或私有文件。
        v = self.v
        entry = dict(title='饮品偏好', body=FACT, kind='user_statement', time='现在',
                     participants=['你'], tags=['蓝莓茶'], source_turns=[1])
        proposals = json.dumps({'proposals': [dict(op='add', entry=entry)]}, ensure_ascii=False)
        self.server.expect(stream=False, system_messages=None, reasoning_effort=None)
        self.server.respond_json(reply_json(MODEL, proposals))
        v.menu('角色记忆')
        v.click('.memory-organize-button')
        v.wait('!!q(".memory-confirm-panel")', '整理确认页缺失')
        self.unchanged()
        v.click('.memory-confirm-panel .primary-button')
        record = self.received()
        messages = record.json['messages']
        dialogue = f'### 第 1 轮\n你：{A1[0]}\n{A}：{A1[1]}'
        require([m['role'] for m in messages] == ['system', 'user'] and
                dialogue in messages[1]['content'] and
                not any(marker in record.body_text for marker in ('ContextOld', 'ContextRole', 'ContextProfile', RAW)),
                '整理请求来源不符')
        v.wait('t(".memory-proposal-title")==="饮品偏好"', '未得到预期提案')
        if not v.js('q(".memory-proposal-checkbox").checked'):
            v.click('.memory-proposal-checkbox')
        v.click('.memory-proposal .memory-actions-row .primary-button')
        v.wait('!!q(".memory-main") && t(".memory-main").includes("饮品偏好")', '未保存核心记忆')
        v.back()
        self.unchanged()
        self.checks.append(dict(request=self.count, kind='confirmed-organize', entries=1))

    def send(self, turn, pair, *, role=ROLE, profile=LARGE, recent=(), excluded=(),
             memory=True, history=NO_HISTORY, result='成功', retry=False, actor=A):
        v = self.v
        question, answer = pair
        self.unchanged()
        self.server.expect(stream=True, system_messages=None, reasoning_effort=None)
        if result == '被拒绝':
            self.server.respond_status(400, json.dumps({'error': RAW}))
        else:
            finish = 'length' if result == '中断' else 'stop'
            self.server.respond_sse_script(reply_sse(MODEL, answer, finish_reason=finish))
        if retry:
            v.click('.chat-retry')
        else:
            v.fill('.chat-input', question)
            v.click('.chat-send')
        record = self.received()
        if result == '成功':
            v.wait('!q(".chat-waiting,.chat-retry,.chat-bubble-streaming") && '
                   f'texts(".chat-bubble-assistant").at(-1)?.endsWith({json.dumps(answer)})',
                   '聊天未显示最终完整回复')
        else:
            v.wait('!!q(".chat-retry")', '失败轮次没有重试入口')
            if result == '中断':
                require(PARTIAL in v.js('t(".chat-partial") || ""'), '截断场景未出现残文')
        messages = record.json['messages']
        check_private(record.body_text, self.key)
        blocks = [x for x in (role, profile) if x]
        if memory:
            block = messages[len(blocks)]['content']
            if self.memory is None:
                require(re.fullmatch('标题：饮品偏好\n类型：用户陈述\n状态：current（当前）\n形成时间：[^\n]+\n'
                                     '语义/事件时间：现在\n参与者：你\n来源：对话整理（第 1 轮）\n正文：' + FACT,
                                     block), '记忆条目实际字段或原文不符')
                self.memory = block
            blocks.append(self.memory)
        if history == '第 1 轮':
            blocks.append(f'【相关历史】\n第 1 轮\n你（user）：{A1[0]}\n助手（assistant）：{A1[1]}')
        expected = [dict(role='system', content=value) for value in blocks]
        for _, (user, reply) in recent:
            expected.extend([dict(role='user', content=user), dict(role='assistant', content=reply)])
        expected.append(dict(role='user', content=question))
        require(record.json == dict(messages=expected, model=MODEL, stream=True),
                f'第 {self.count} 次请求来源、顺序、原文或参数不符')
        used = sum(len(m['content']) for m in messages[1 if role else 0:])
        require(used <= 6000 and sum(map(len, blocks[1 if role else 0:])) <= 2500, '实收预算超限')
        if pair == A3:
            require(used == 6000 and role, '未达到角色设定另计的 6000 字边界')
        if actor == B:
            require('OnlyA' not in record.body_text and TOPIC not in record.body_text, '跨角色实收泄露')
        turns = [n for n, _ in recent]
        states = ['已选入' if role else '未设置',
                  '未选入' if OMIT_PROFILE in excluded else ('已选入' if profile else '未设置'),
                  '未选入' if OMIT_MEMORY in excluded else ('已选入 1 条' if memory else '无记忆'),
                  history, range_text(turns), '已选入']
        attempt = '重试 1' if retry else '首次'
        budget = any('预算' in reason for _, reason in excluded)
        v.menu('最近请求')
        detail = v.expanded()
        compare_messages(detail, messages)
        check_private(detail['html'], self.key)
        require(actor != B or 'OnlyA' not in detail['html'], '跨角色回看泄露')
        require(detail['turn'].startswith(f'第 {turn} 轮 · ' + question[:5]) and detail['attempt'] == attempt,
                '轮次片段或尝试标签错误')
        require(detail['overview'] == MODEL + ' · 流式开 · 思考不适用（未传参数） · 自定义', '概览参数不符')
        require(detail['evidence'] == ['收到响应', '已写出', result], '发送证据或结果不符')
        require(detail['states'] == states, f'第 {self.count} 次六来源状态不符')
        require([label for label, _ in detail['recent']] == [f'第 {n} 轮' for n in turns], '近期轮号不符')
        require(detail['excluded'] == list(excluded), f'第 {self.count} 次未选入范围或原因不符')
        summary = f'上限 6000 字 · 已用 {used} 字 · 剩余 {6000-used} 字 · 角色设定另计'
        require(detail['budget'] == (summary if budget else None) and
                detail['notice'] == ('本次有内容因预算未带入' if budget else None), '预算汇总或反馈不符')
        marker = '有内容未带入' if budget else None
        require(detail['marker'] == marker, '尝试标记不符')
        v.click('.request-turn-select')
        v.wait('!!q(".request-turn-option-selected")', '轮次列表未打开')
        require(v.js('t(".request-turn-option-selected .request-turn-marker")') == marker, '列表标记不符')
        v.click('.request-turn-option-selected')
        v.wait('!q(".request-turn-layer")', '轮次列表未关闭')
        v.back()
        self.unchanged()
        self.old[(actor, turn, attempt)] = (messages, detail)
        self.checks.append(dict(request=self.count, actor=actor, turn=turn, attempt=attempt,
                                result=result, messageRoles=[m['role'] for m in messages],
                                lengths=[len(m['content']) for m in messages], states=states,
                                used=used, remaining=6000-used, excluded=excluded,
                                marker=marker, exactWireMatch=True))
        print(f'PASS 请求 {self.count}：第 {turn} 轮 {attempt}，{len(messages)} 条，预算 {used}/6000', flush=True)

    def revisit(self, actor, turn, first=False):
        v = self.v
        v.menu('最近请求')
        v.click('.request-turn-select')
        option = f'all(".request-turn-option").find(e=>t(".request-turn-option-label",e).startsWith("第 {turn} 轮 · "))'
        v.wait(f'!!({option})', '旧轮次不可定位')
        v.js(f'({option}).click()')
        v.wait(f't(".request-turn-select-text")?.startsWith("第 {turn} 轮 · ") && !!q(".request-detail")',
               '没有显示目标轮次')
        if first:
            v.click('.request-attempt:first-child')
            v.wait('!!q(".request-reply-error")', '未切回首次失败尝试')
        shown = v.expanded()
        messages, original = self.old[(actor, turn, '首次')]
        compare_messages(shown, messages)
        check_private(shown['html'], self.key)
        require(all(shown[k] == original[k] for k in original if k != 'html'), '旧记录被改写')
        v.back()
        self.unchanged()
        self.checks.append(dict(revisited=turn, actor=actor, unchanged=True))

    def run(self):
        self.s.launch()
        with WebView(self.s) as self.v:
            self.role(A, OLD, first=True)
            self.empty()
            self.send(1, A1, role=OLD, profile='', memory=False, result='被拒绝')
            self.profile('', PROFILE)
            self.role(A, ROLE)
            self.send(1, A1, profile=PROFILE, memory=False, retry=True)
            self.revisit(A, 1, first=True)
            self.profile(PROFILE)
            self.organize()
        self.s.launch()
        with WebView(self.s) as self.v:
            self.empty()
            self.profile(PROFILE)
            self.role(B, '', create=True)
            self.empty()
            self.profile(PROFILE)
            self.send(1, B1, actor=B, role='', profile=PROFILE, memory=False)
            self.role(B, ROLE_B)
            self.profile(PROFILE, '')
            self.profile('')
            self.send(2, B2, actor=B, role=ROLE_B, profile='', memory=False, recent=[(1, B1)])
            self.revisit(B, 1)
            roles_29.switch(self.s, A)
            self.profile('', LARGE)
            self.profile(LARGE)
            self.send(2, A2, recent=[(1, A1)])
            self.send(3, A3, recent=[(2, A2)], profile='', memory=False, history='无匹配',
                      excluded=[OMIT_PROFILE, OMIT_MEMORY, omission(1, STOP)])
            # 第 3 轮共 5500 字：优先于档案，余量可容纳核心记忆，放不下第 2 轮。
            stopped = [OMIT_PROFILE, omission(1, NOT_CHECKED), omission(2, STOP)]
            self.send(4, A4, profile='', recent=[(3, A3)], history='无匹配', excluded=stopped, result='中断')
            self.send(5, A5, profile='', recent=[(3, A3)], history='无匹配', excluded=stopped + [omission(4, SKIP)])
            # 第 1 轮作为相关历史单独引用；未检查范围不重复计入它。
            self.send(6, A6, recent=[(5, A5)], history='第 1 轮',
                      excluded=[omission(2, NOT_CHECKED), omission(3, STOP), omission(4, SKIP)])
            self.revisit(A, 3)
        self.s.launch()
        with WebView(self.s) as self.v:
            self.empty()
            self.profile(LARGE)
            self.send(7, ('OrbitNest 重启', '好的。'), recent=[(5, A5), (6, A6)], history='第 1 轮',
                      excluded=[omission(2, NOT_CHECKED), omission(3, STOP), omission(4, SKIP)])
        self.s.logs = '\n'.join(self.s.adb('logcat', '-d', '-T', self.s.since, '--pid=' + pid)
                                for pid in self.s.pids)
        require(self.s.logs.strip(), '未读取进程日志')
        self.s.verify_clean()
        for marker in (self.key, 'ContextProfile', 'ContextLarge', 'ContextRole', 'ContextOld', RAW, PARTIAL):
            require(marker not in self.s.logs and not self.s.private_grep_files(marker), '进程日志或私有文件泄露')
        require(not any(x in self.s.logs for x in (TOPIC, 'OnlyA', FACT)), '进程日志出现对话内容')
        self.unchanged()
        require(self.count == 11, '实收总数应为 10 次对话尝试和 1 次整理')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--out', type=Path, default=ROOT / '.local/artifacts/device-017/context_26')
    parser.add_argument('--test-chat', type=Path, default=Path(os.environ.get('MINA_TEST_CHAT') or ROOT / '.local/test-chat'))
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    require((serial, avd) == ('emulator-5554', 'mina_api34') and
            serial != os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556') and
            avd != os.environ.get('MINA_MANUAL_AVD', 'mina_manual'), '拒绝非专用模拟器')
    require(os.environ.get('ANDROID_AVD_HOME'), '先 source scripts/env.sh，使用共享 AVD 锁')
    require(int(subprocess.check_output(['node', '-p', 'process.versions.node.split(".")[0]'])) >= 22,
            '需要 Node >=22')
    ca = args.test_chat.resolve()
    validate_materials(ca)
    with zipfile.ZipFile(args.apk) as apk:
        require(any(name.endswith('/mina_test_ca.pem') for name in apk.namelist()), '仅接受含测试 CA 的调试包')
    args.out.mkdir(parents=True, exist_ok=True)
    with (Path(os.environ['ANDROID_AVD_HOME']) / f'{serial}.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        out = Path(tempfile.mkdtemp(prefix='context-', dir=args.out))
        s = Session(args.apk, out, sha256(args.apk), serial, avd)
        print(f'{serial} sha256={s.digest} 证据目录：{out}', flush=True)
        key = 'sk-test-' + secrets.token_urlsafe(24)
        failure = None
        details = {'checks': [], 'notRun': ['transfer', 'correction', 'clear', 'storage faults',
                                           'late callbacks', 'system backup', 'real provider']}
        try:
            s.prepare(uninstall=True)  # prepare 在写入前核实 ro.boot.qemu.avd_name。
            with FakeChatServer(ca / 'server.pem', ca / 'server.key', key, MODEL) as server:
                port = f'tcp:{server.port}'
                s.adb('reverse', port, port)
                try:
                    run = Run(s, server, key)
                    details['checks'] = run.checks
                    run.run()
                finally:
                    details['received'] = server.count()
                    s.adb('reverse', '--remove', port)
        except BaseException as exc:
            failure = type(exc).__name__
            raise
        finally:
            s.write_summary('FAIL' if failure else 'PASS', failure, details)
        require((out / 'summary.json').is_file(), '缺少脱敏证据')
        print('PASS 档案、原生记忆、超窗六来源与实收逐条一致，10 次对话尝试 + 1 次整理')


if __name__ == '__main__':
    main()

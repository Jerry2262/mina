"""调试 WebView 的 #26 读取器。仅操作页面控件，不访问应用内部状态。"""

import json
import subprocess

from harness import require, until

# Node >=22 原生 WebSocket。通过 stdin 传表达式；不把正文放入命令行、报错或日志。
_NODE = r'''
import {once} from 'node:events';
import {readFileSync} from 'node:fs';
const base = '127.0.0.1:' + process.argv[1];
const pages = await (await fetch('http://' + base + '/json/list')).json();
const targets = pages.filter(p => p.type === 'page');
if (targets.length !== 1) throw Error('WebView target');
const path = new URL(targets[0].webSocketDebuggerUrl).pathname;
const socket = new WebSocket('ws://' + base + path);
await once(socket, 'open');
const expression = readFileSync(0, 'utf8');
socket.send(JSON.stringify({id:1,method:'Runtime.evaluate',params:{expression,returnByValue:true}}));
for (;;) {
  const [event] = await once(socket, 'message');
  const msg = JSON.parse(event.data);
  if (msg.id !== 1) continue;
  if (msg.error || msg.result.exceptionDetails) throw Error('WebView evaluate');
  console.log(JSON.stringify(msg.result.result.value ?? null));
  break;
}
socket.close();
'''

_DETAIL = r'''({
  labels: texts('.request-detail .request-row-label'),
  states: texts('.request-detail .request-row-status'),
  turn: t('.request-turn-select-text'),
  attempt: t('.request-attempt-selected .request-attempt-label'),
  marker: t('.request-attempt-selected .request-attempt-marker'),
  overview: t('.request-detail .request-overview'),
  evidence: texts('.request-detail .request-evidence-main,.request-detail .request-evidence-note'),
  role: t('#request-role-content'), profile: t('#request-profile-content'),
  memory: texts('.request-role-memory-entry'), quotes: texts('.request-related-history-quote'),
  recent: all('.request-history-turn').map(turn => [t('.request-history-turn-label',turn),
    all('.request-history-message',turn).map(m=>[t('.request-message-role',m),t('.request-message-text',m)])]),
  input: t('#request-input-content'),
  excluded: all('.request-unselected-row').map(e=>[t('.request-unselected-range',e),t('.request-unselected-reason',e)]),
  budget: t('.request-budget-detail'), notice: t('.request-budget-title'),
  html: q('.request-root').outerHTML
})'''


class WebView:
    def __init__(self, session):
        self.session = session

    def __enter__(self):
        pid = self.session.pids[-1]
        require(pid.isdigit(), '缺少调试进程 PID')
        self.port = self.session.adb('forward', 'tcp:0', 'localabstract:webview_devtools_remote_' + pid)
        return self

    def __exit__(self, *args):
        self.session.adb('forward', '--remove', 'tcp:' + self.port)

    def js(self, expr):
        script = '''(()=>{
          const q=(s,b=document)=>b.querySelector(s), all=(s,b=document)=>Array.from(b.querySelectorAll(s)),
                t=(s,b)=>q(s,b)?.textContent ?? null, texts=(s,b)=>all(s,b).map(e=>e.textContent);
          return (''' + expr + ')})()'
        result = subprocess.run(['node', '--input-type=module', '-e', _NODE, self.port],
                                input=script, capture_output=True, text=True, timeout=10)
        require(result.returncode == 0, 'WebView 调试连接或表达式执行失败')
        return json.loads(result.stdout)

    def wait(self, expr, reason):
        return until(lambda: self.js(expr), reason, timeout=18)

    def click(self, selector):
        target = json.dumps(selector)
        self.wait(f'!!q({target}) && !q({target}).disabled', f'控件不可用：{selector}')
        self.js(f'q({target}).click()')

    def fill(self, selector, value):
        target = json.dumps(selector)
        self.wait(f'!!q({target}) && !q({target}).disabled', f'输入框不可用：{selector}')
        self.js(f'''(()=>{{const e=q({target});e.value={json.dumps(value)};
                     e.dispatchEvent(new Event('input',{{bubbles:true}}))}})()''')
        self.wait(f'q({target}).value==={json.dumps(value)}', '界面输入不一致')

    def menu(self, name):
        self.click('button[aria-label="更多"]')
        item = f'all(".menu-item").find(e=>e.textContent.trim()==={json.dumps(name)})'
        self.wait(f'!!({item}) && !({item}).disabled', f'菜单项不可用：{name}')
        self.js(f'({item}).click()')

    def back(self):
        self.session.device.press('back')
        self.wait('!!q(\'button[aria-label="更多"]\') && !q(".request-root,.settings-root")',
                  '系统返回没有回到对话')

    def expanded(self):
        self.wait('!!q(".request-detail #request-input-content,.request-detail .request-row-button")',
                  '未显示选中对话请求详情')
        buttons = '.request-detail button[aria-controls]'
        ids = self.js(f'all("{buttons}").map(e=>e.getAttribute("aria-controls"))')
        for element_id in ids:
            if not self.js(f'!!q("#{element_id}")'):
                self.click(f'button[aria-controls="{element_id}"]')
                self.wait(f'!!q("#{element_id}")', '请求来源未展开')
        return self.js(_DETAIL)


def compare_messages(detail, messages):
    """从展开原文重建 messages；相关历史标题是协议固定前缀，不在 quote 内。"""
    require(detail['labels'] == ['角色设定（system）', '共享档案（system）', '角色记忆（system）',
                                 '相关历史（system）', '近期对话', '本次输入（user）'], '来源顺序不符')
    blocks = [detail['role'], detail['profile'], '\n\n'.join(detail['memory']),
              '【相关历史】' + ''.join(detail['quotes']) if detail['quotes'] else None]
    rebuilt = [dict(role='system', content=text) for text in blocks if text]
    for _, pair in detail['recent']:
        require([who for who, _ in pair] == ['你/user', 'mina/assistant'], '近期说话者或整轮不符')
        rebuilt.extend([dict(role='user', content=pair[0][1]), dict(role='assistant', content=pair[1][1])])
    rebuilt.append(dict(role='user', content=detail['input']))
    require(len(rebuilt) == len(messages), '详情与实收消息总数不符')
    for i, (shown, actual) in enumerate(zip(rebuilt, messages), 1):
        require(shown == actual, f'详情与实收第 {i} 条消息不符')

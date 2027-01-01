"""#31/#33 设备验收私有 helper：只被 memory_transfer.py 与 clear-qa 复用。

不修改共享 harness/chat_ui/fake_chat_server；只组合现有 UI、roles_29 与
FakeChatServer。所有数据均为虚构标记；不打印/保存假密钥、私钥或请求正文。
"""

import json
import re
import secrets
import time
import xml.etree.ElementTree as ET

from fake_chat_server import FakeChatServer
from harness import (PKG, node_bounds, node_center,
                     open_more_menu, pkg_nodes, require, until)
import chat_ui as ui
import reasoning

ROLE_NAMES = ('阿禾', '小满', '阿星', '阿远')
ROLE_PROMPTS = {}
_UNSET = object()

# 与 src/chat/memory_organize.rs 的 ORGANIZE_INSTRUCTION_TEMPLATE 逐字一致；
# 仅把 {ROLE_NAME} 换成当前角色名。FakeChatServer 用它精确校验整理请求唯一 system。
ORGANIZE_INSTRUCTION_TEMPLATE = r"""你是角色长期记忆整理器。请阅读数据段中的待整理对话、当前核心记忆、记忆索引和约束，把对话中值得长期记住的内容整理为记忆提案。只输出一个严格 JSON 对象，不要输出 Markdown 代码块、解释或任何其他文字。

输出格式（所有字段必须出现且不得增加、改名或省略）：
{"proposals":[{"op":"add","entry":{"title":"…","body":"…","kind":"user_statement","time":"…","participants":["你"],"tags":["…"],"source_turns":[1]}},{"op":"change","target_id":"m_…","new_entry":{"title":"…","body":"…","kind":"user_statement","time":"…","participants":["你"],"tags":["…"],"source_turns":[2]}}]}

规则：
1. 只允许 add 与 change 两种提案。add 只含 op 和 entry；change 只含 op、target_id 和 new_entry，表示“现在变了”：用 new_entry 取代 target_id 指向的当前条目（应用会把旧条目改为过去并保留）。没有值得记住的内容时输出 {"proposals":[]}。
2. 不得改写或删除既有条目，不得改变既有条目的类型，不得产生 retracted 或 removed，不得把已纠正、已移除或已过去的条目重新激活；只能新增条目，或对当前核心记忆/记忆索引中状态为现在的条目提出 change。同一 target_id 最多出现一次。
3. entry 字段固定为 title、body、kind、time、participants、tags、source_turns：
   - title：短标题，1–80 字符，不得含换行；
   - body：自包含陈述，一条只讲一件可独立理解的事，1–300 字符，不得截断；
   - kind：user_statement（用户明确说出）、role_inference（角色对用户的理解或猜测）、shared_experience（用户与角色共同经历）；
   - time：语义时间（如“现在”“2026-12-28 周末”“2026-12 以前”），1–80 字符，不得含换行，不得编造；当前条目不能把旧情况写成现在，过去情况要写明过去或结束语义；
   - participants：1–8 个可读标签，每个 1–40 字符；user_statement 必须含“你”；role_inference 与 shared_experience 必须含“你”和当前角色名“{ROLE_NAME}”；
   - tags：0–8 个自由主题/关键词，每个 1–32 字符；
   - source_turns：非空轮次号数组，只能使用本次待整理对话中出现的轮次号，且该轮内容确实支持该条记忆。
4. 一条只讲一件事；不要重复已有条目；不要记录一次性闲聊、无依据的猜测或与长期记忆无关的内容；role_inference 保持推断语气，不得写成用户事实。
5. 参考当前核心记忆和记忆索引避免重复；已纠正与已过去约束中的条目不得再作为事实或现在；已移除来源锚点约束中的轮次不得重新提取。
6. 只输出 JSON。"""


def system_instruction(role_name):
    return ORGANIZE_INSTRUCTION_TEMPLATE.replace('{ROLE_NAME}', role_name.strip())


def _roles_29():
    try:
        import roles_29
    except ImportError as error:
        raise RuntimeError('缺少 tests/device/roles_29.py（chat37 提供）；无法配置/切换多角色') from error
    return roles_29


def configure_roles(session, *, base, model, key, prompts=None, names=ROLE_NAMES):
    """配置默认角色为 names[0]（新建本地服务），再依次新建其余角色复用该服务。"""
    token = secrets.token_hex(4)
    prompts = dict(prompts or {name: f'记忆验收设定-{name}-{token}' for name in names})
    ROLE_PROMPTS.clear()
    ROLE_PROMPTS.update({name: prompts.get(name, '') for name in names})
    roles = _roles_29()
    roles.configure(session, name=names[0], base=base, model=model, key=key,
                    prompt=ROLE_PROMPTS[names[0]], stream=False, create=False)
    for name in names[1:]:
        roles.configure(session, name=name, base=base, model=model, key=None,
                        prompt=ROLE_PROMPTS[name], stream=False, create=True)
    return dict(ROLE_PROMPTS)


def switch_role(session, name):
    _roles_29().switch(session, name)


def role_prompt(name):
    return ROLE_PROMPTS.get(name, '')


def _page_value(session, expression):
    """只读已渲染 WebView DOM；不读取应用内部状态，也不落盘正文。"""
    from context_26_helpers import WebView

    with WebView(session) as view:
        return view.js(expression)


def try_page_text(session, selector='.memory-root'):
    value = _page_value(
        session, f'q({json.dumps(selector)})?.textContent ?? null')
    return value if isinstance(value, str) else None


def page_text(session, selector='.memory-root'):
    value = try_page_text(session, selector)
    require(value is not None and value != '',
            f'未读取到完整页面文本：{selector}')
    return value


def page_exists(session, selector):
    return bool(_page_value(session, f'!!q({json.dumps(selector)})'))


def page_count(session, selector):
    value = _page_value(session, f'all({json.dumps(selector)}).length')
    require(isinstance(value, int), f'无法读取页面节点数量：{selector}')
    return value


def page_texts(session, selector):
    values = _page_value(
        session,
        f'all({json.dumps(selector)}).map(e=>(e.textContent||"").trim())')
    require(isinstance(values, list), f'无法读取页面文本列表：{selector}')
    return values


def _webview_visible(session, node):
    bounds = node_bounds(node)
    if bounds[2] <= bounds[0] or bounds[3] <= bounds[1]:
        return False
    web = reasoning._webview_bounds(session.device)
    if web is None:
        return True
    cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
    return web[0] <= cx <= web[2] and web[1] <= cy <= web[3]


def reveal(session, labels, *, exact=True, timeout=30):
    """等待文本出现；若在 WebView 可视区外，纵向滚动直到可见。"""
    if isinstance(labels, str):
        labels = (labels,)
    device = session.device
    web = reasoning._webview_bounds(device)
    width, height = device.window_size()
    deadline = time.monotonic() + timeout
    direction = 'down'
    stuck = 0
    while True:
        raw = device.dump_hierarchy()
        nodes = [node for node in ET.fromstring(raw).iter('node')
                 if node.get('package') == PKG]
        node = None
        for label in labels:
            for candidate in nodes:
                for attribute in ('text', 'content-desc'):
                    value = (candidate.get(attribute) or '').strip()
                    matched = (value == label) if exact else (label in value)
                    if matched:
                        node = candidate
                        break
                if node is not None:
                    break
            if node is not None:
                break
        if node is not None:
            bounds = node_bounds(node)
            cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
            if bounds[2] > bounds[0] and bounds[3] > bounds[1] and (
                    web is None or (web[0] <= cx <= web[2] and web[1] <= cy <= web[3])):
                return node
            above = web is not None and cy < web[1]
            direction = 'up' if above else 'down'
            stuck = 0
        before = raw if node is None else None
        if web is not None:
            x = (web[0] + web[2]) // 2
            top = web[1] + int((web[3] - web[1]) * .15)
            bottom = web[1] + int((web[3] - web[1]) * .85)
        else:
            x = width // 2
            top = int(height * .3)
            bottom = int(height * .7)
        if direction == 'up':
            device.swipe(x, top, x, bottom, duration=.25)
        else:
            device.swipe(x, bottom, x, top, duration=.25)
        if node is None:
            after = device.dump_hierarchy()
            if after == before:
                # 连续两次 hierarchy 不变才确认到达边界，避免慢帧/惯性误判。
                stuck += 1
                if stuck >= 2:
                    direction = 'down' if direction == 'up' else 'up'
                    stuck = 0
            else:
                stuck = 0
        if time.monotonic() >= deadline:
            raise TimeoutError(f'滚动后仍未找到可见文本：{"、".join(labels)}')
        time.sleep(.2)


def _node_text(node):
    return ((node.get('text') or '') + (node.get('content-desc') or '')).strip()


def _is_button(node):
    return (node.get('class') or '').endswith('Button')


def _is_checkable(node):
    return ((node.get('class') or '').endswith(('RadioButton', 'CheckBox'))
            or node.get('checkable') == 'true')


def _reveal_node(session, matcher, reason, *, timeout=30):
    """按语义匹配原生节点并滚动到可见；匹配不唯一即失败。"""
    device = session.device
    web = reasoning._webview_bounds(device)
    width, height = device.window_size()
    deadline = time.monotonic() + timeout
    direction = 'down'
    stuck = 0
    while True:
        raw = device.dump_hierarchy()
        nodes = [node for node in ET.fromstring(raw).iter('node')
                 if node.get('package') == PKG]
        matches = [node for node in nodes if matcher(node)]
        require(len(matches) <= 1, f'{reason}（匹配不唯一）')
        node = matches[0] if matches else None
        if node is not None:
            bounds = node_bounds(node)
            cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
            if bounds[2] > bounds[0] and bounds[3] > bounds[1] and (
                    web is None or (web[0] <= cx <= web[2] and web[1] <= cy <= web[3])):
                return node
            above = web is not None and cy < web[1]
            direction = 'up' if above else 'down'
            stuck = 0
        before = raw if node is None else None
        if web is not None:
            x = (web[0] + web[2]) // 2
            top = web[1] + int((web[3] - web[1]) * .15)
            bottom = web[1] + int((web[3] - web[1]) * .85)
        else:
            x = width // 2
            top = int(height * .3)
            bottom = int(height * .7)
        if direction == 'up':
            device.swipe(x, top, x, bottom, duration=.25)
        else:
            device.swipe(x, bottom, x, top, duration=.25)
        if node is None:
            after = device.dump_hierarchy()
            if after == before:
                stuck += 1
                if stuck >= 2:
                    direction = 'down' if direction == 'up' else 'up'
                    stuck = 0
            else:
                stuck = 0
        if time.monotonic() >= deadline:
            raise TimeoutError(reason)
        time.sleep(.2)


def _click_button_prefix(session, prefix, reason, *, timeout=30):
    node = _reveal_node(
        session,
        lambda item: _is_button(item) and _node_text(item).startswith(prefix),
        reason, timeout=timeout)
    require((node.get('enabled') or 'true') != 'false',
            f'控件不可用：{prefix}')
    session.device.click(*node_center(node))
    time.sleep(.2)
    return node


def _click_radio(session, label, reason, *, timeout=30):
    node = _reveal_node(
        session,
        lambda item: _is_checkable(item) and label in _node_text(item),
        reason, timeout=timeout)
    require((node.get('enabled') or 'true') != 'false',
            f'控件不可用：{label}')
    session.device.click(*node_center(node))
    time.sleep(.2)
    return node


def tap_text(session, labels, *, exact=True, timeout=30):
    node = reveal(session, labels, exact=exact, timeout=timeout)
    require((node.get('enabled') or 'true') != 'false',
            f'控件不可用：{labels if isinstance(labels, str) else labels[0]}')
    session.device.click(*node_center(node))
    time.sleep(.2)
    return node


def wait_text(session, labels, *, exact=True, timeout=15):
    if isinstance(labels, str):
        labels = (labels,)
    return until(lambda: ui.has_text(session.device, labels, exact=exact) or None,
                 f'未出现文本：{"、".join(labels)}', timeout)


def _text_nodes(device, predicate):
    return [node for node in pkg_nodes(device)
            if any(predicate((node.get(attr) or '').strip())
                   for attr in ('text', 'content-desc'))]


def open_memory_page(session, role_name):
    open_more_menu(session.device)
    tap_text(session, '角色记忆')
    until(lambda: any(label in (try_page_text(session) or '')
                      for label in (f'{role_name}的记忆', '核心记忆',
                                    '还没有记忆', '整理记忆')),
          '记忆页未打开', 15)
    until(lambda: (lambda text: text is not None and '正在读取' not in text
                   and ('整理记忆' in text or '还没有记忆' in text))(
                       try_page_text(session)),
          '记忆页加载未完成', 15)


def back_to_chat(session):
    device = session.device
    for _ in range(10):
        if ui.on_chat_page(device):
            return
        if ui.has_text(device, ('返回对话', '返回记忆整理列表')):
            try:
                tap_text(session, ('返回对话', '返回记忆整理列表'), exact=True, timeout=3)
            except Exception:
                device.press('back')
        else:
            device.press('back')
        time.sleep(.35)
    ui.wait_chat_page(session)


def open_recent_page(session):
    open_more_menu(session.device)
    tap_text(session, '最近请求')
    wait_text(session, '最近请求')


def open_recent_memory_tab(session, *, expect_empty=False):
    open_recent_page(session)
    tap_text(session, '记忆整理')
    if expect_empty:
        until(lambda: '暂无记忆整理记录' in (try_page_text(session, '.request-root') or ''),
              '暂无记忆整理记录', 15)
    else:
        until(lambda: any(label in (try_page_text(session, '.request-root') or '')
                          for label in ('记忆整理 ·', '暂无记忆整理记录')),
              '记忆整理列表未加载', 15)


def open_recent_dialogue_tab(session):
    open_recent_page(session)
    # 默认对话；若上一次停在记忆整理，切回。
    if '对话' in (try_page_text(session, '.request-root') or ''):
        tap_text(session, '对话')


def target_copy_page(session, role_name):
    switch_role(session, role_name)
    open_memory_page(session, role_name)


def set_text_after_label(session, label, value, *, timeout=12):
    """按可访问标签定位紧随其后的 EditText/textarea 并写入，读回确认。"""
    device = session.device
    reveal(session, label, exact=True, timeout=timeout)
    resource_ids = {
        '档案内容': 'profile-text',
        '我实际上……': 'memory-correction-text',
        '现在的情况': 'memory-correction-text',
        '结束时间': 'memory-correction-end-time',
    }
    resource_id = resource_ids.get(label)

    def locate(require_input=True):
        nodes = pkg_nodes(device)
        if resource_id is not None:
            for node in nodes:
                if (node.get('resource-id') == resource_id
                        and (node.get('class') or '').endswith('EditText')):
                    return node
        matched = False
        for node in nodes:
            text = (node.get('text') or '').strip()
            if not matched and text == label:
                matched = True
                continue
            if matched and (node.get('class') or '').endswith('EditText'):
                return node
        if require_input:
            return None
        return None

    # XML 叶节点布尔值为 False；必须显式判断非 None，不能用 until(locate)。
    until(lambda: locate() is not None, f'未找到字段：{label}', timeout)
    node = locate()
    require(node is not None, f'未找到字段：{label}')
    edits = ui.editable_nodes(device)
    index = next((i for i, item in enumerate(edits)
                  if item.get('bounds') == node.get('bounds')
                  and item.get('class') == node.get('class')), None)
    if index is not None:
        try:
            device(className='android.widget.EditText', instance=index).set_text(value)
            time.sleep(.25)
        except Exception:
            pass
    current_node = locate(require_input=False)
    require(current_node is not None, f'字段在输入后消失：{label}')
    current = current_node.get('text') or ''
    if current != value:
        target = locate(require_input=False)
        if target is None:
            target = node
        device.click(*node_center(target))
        time.sleep(.2)
        if len(value) > 120:
            try:
                device.set_clipboard(value)
                try:
                    device.jsonrpc.pasteClipboard()
                except Exception:
                    pass
                time.sleep(.35)
            finally:
                try:
                    device.set_clipboard('')
                except Exception:
                    pass
        else:
            device.send_keys(value, clear=True)
            time.sleep(.35)
    current_node = locate(require_input=False)
    require(current_node is not None, f'字段在输入后消失：{label}')
    current = current_node.get('text') or ''
    require(current == value,
            f'字段未接受输入（期望长度 {len(value)}，实际 {len(current)}）：{label}')
    ui.hide_keyboard_if_shown(session)


def set_profile(session, text):
    """通过「更多 → 个人档案」写入/清空共用档案；清空时传 ''。"""
    open_more_menu(session.device)
    tap_text(session, '个人档案')
    wait_text(session, '个人档案')
    until(lambda: ui.has_text(session.device, ('档案内容',)), '档案页未加载', 12)
    set_text_after_label(session, '档案内容', text)
    tap_text(session, '保存')
    ui.wait_chat_page(session)


def _click_nearest(session, label, anchor_label, *, exact=True):
    anchor = reveal(session, anchor_label, exact=exact)
    ax, ay = node_center(anchor)
    candidates = _text_nodes(session.device, lambda value: value == label)
    require(candidates, f'未找到按钮：{label}')
    node = min(candidates, key=lambda n: abs(node_center(n)[1] - ay))
    session.device.click(*node_center(node))
    time.sleep(.2)
    return node


def _find_all_by_text(device, needle, *, exact=True):
    return [node for node in pkg_nodes(device)
            if any(((node.get(attr) or '').strip() == needle if exact
                    else needle in (node.get(attr) or '').strip())
                   for attr in ('text', 'content-desc'))]


def click_correction_for(session, title):
    # 精确绑定标题节点，避免同名/正文包含标题时选到其他卡片。
    reveal(session, title, exact=True)
    _click_nearest(session, '纠正', title, exact=True)
    wait_text(session, '纠正这条记忆')
    require(page_count(session, '.memory-correct-panel .memory-target-title') == 1,
            '纠正面板目标标题不唯一或缺失')
    target = page_text(session, '.memory-correct-panel .memory-target-title')
    require(target == title, '纠正面板目标与所选条目不匹配')


def _correction_kind_selected(session, kind):
    value = _page_value(session, (
        "(()=>{const radios=all('.memory-correct-panel input[type=radio]');"
        "const hit=radios.find(r=>r.value===" + json.dumps(kind) + ");"
        "return !!hit && hit.checked;})()"
    ))
    return value is True


def _time_unknown_selected(session):
    value = _page_value(session, (
        "(()=>{const row=q('.memory-correct-panel .memory-check-row');"
        "if(!row) return false; const box=q('input[type=checkbox]',row);"
        "return !!box && box.checked;})()"
    ))
    return value is True


def correct_memory(session, role_name, title, kind, *, new_text=None, end_time=None,
                   unknown_time=False):
    """kind: 之前记错了 / 现在变了 / 不再记住。"""
    click_correction_for(session, title)
    _click_radio(session, kind, '未找到纠正方式单选')
    until(lambda: _correction_kind_selected(session, kind),
          f'纠正方式未选中：{kind}', 10)
    if kind == '之前记错了' and new_text is not None:
        set_text_after_label(session, '我实际上……', new_text)
    if kind == '现在变了':
        if new_text is not None:
            set_text_after_label(session, '现在的情况', new_text)
        if unknown_time:
            _click_radio(session, '时间不详', '未找到时间不详选项')
            until(lambda: _time_unknown_selected(session),
                  '时间不详未勾选', 10)
        else:
            require(end_time, '现在变了必须提供结束时间或勾选时间不详')
            set_text_after_label(session, '结束时间', end_time)
    tap_text(session, '保存更正')
    until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',))
          and not ui.has_text(session.device, ('纠正这条记忆',)), '更正面板未关闭', 20)
    # 保存失败的固定错误应向上暴露，而不是当作完成。
    text = page_text(session)
    if any(marker in text for marker in ('未能保存更正', '结束时间无效', '更正内容最多')):
        raise RuntimeError(f'更正未保存：{title}')


def expand_corrected_section(session, *, transfer=False):
    note = ('已纠正或已移除的转交副本；不作为事实，已移除副本不保留原文'
            if transfer else '已纠正')
    notes = ('之前记错了，不再作为事实', '已移除记录，不保留原文')
    label = '已纠正（来自其他角色）' if transfer else '已纠正 ·'

    def expanded():
        value = _page_value(session, (
            "(()=>{const btns=all('.memory-root button.memory-collapse-toggle');"
            "const hit=btns.find(b=>(b.textContent||'').includes(" + json.dumps(label) + "));"
            "return !!hit && hit.getAttribute('aria-expanded')==='true';})()"
        ))
        return value is True

    def visible():
        text = try_page_text(session) or ''
        return any(item in text for item in notes)

    if expanded():
        return
    _click_button_prefix(session, label, '未找到已纠正区按钮')
    until(expanded, '已纠正区未展开', 10)
    until(visible, '已纠正区未展开', 10)


def _topic_expanded(session, topic):
    value = _page_value(session, (
        "(()=>{const titles=all('.memory-root .memory-topic-title');"
        "const hit=titles.find(e=>(e.textContent||'').trim()===" + json.dumps(topic) + ");"
        "if(!hit) return false; const btn=hit.closest('button');"
        "return !!btn && btn.getAttribute('aria-expanded')==='true';})()"
    ))
    return value is True


def topic_expanded(session, topic):
    return _topic_expanded(session, topic)


def detail_topic_visible(session, title, topic):
    """该主题已展开且其明细卡片标题精确等于目标标题。"""
    value = _page_value(session, (
        "(()=>{const titles=all('.memory-root .memory-topic-title');"
        "const hit=titles.find(e=>(e.textContent||'').trim()===" + json.dumps(topic) + ");"
        "if(!hit) return false; const btn=hit.closest('button');"
        "if(!btn || btn.getAttribute('aria-expanded')!=='true') return false;"
        "const detail=q('.memory-root .memory-topic-detail');"
        "return !!detail && all('.memory-card-title',detail).some(e=>"
        "(e.textContent||'').trim()===" + json.dumps(title) + ");})()"
    ))
    return value is True


def open_index_topic(session, topic):
    reveal(session, '更多记忆（索引）', exact=True)
    pattern = re.escape(topic) + r'\s+\d+\s*条'
    node = _reveal_node(
        session,
        lambda item: (_is_button(item)
                      and any(re.fullmatch(pattern, (item.get(attr) or '').strip())
                              for attr in ('text', 'content-desc'))),
        '未找到索引主题按钮')
    require((node.get('enabled') or 'true') != 'false', '索引主题按钮不可用')
    session.device.click(*node_center(node))
    time.sleep(.2)
    until(lambda: _topic_expanded(session, topic), '索引主题未展开', 15)
    until(lambda: page_exists(session, '.memory-topic-detail'),
          '索引明细容器未出现', 15)
    until(lambda: '正在读取明细' not in (try_page_text(session) or ''),
          '索引明细未加载', 15)


def _edit_text_after_label(device, label):
    nodes = pkg_nodes(device)
    matched = False
    for node in nodes:
        text = (node.get('text') or '').strip()
        if not matched and text == label:
            matched = True
            continue
        if matched and (node.get('class') or '').endswith('EditText'):
            return node
    return None


def _server_expect(server, *, key, model, stream=False, role_prompt=None, systems=_UNSET,
                   reasoning_effort=None):
    kwargs = dict(key=key, model=model, stream=stream, reasoning_effort=reasoning_effort)
    if systems is not _UNSET:
        kwargs['system_messages'] = None if systems is None else tuple(systems)
    else:
        kwargs['role_prompt'] = role_prompt
    server.expect(**kwargs)


def send_chat_turn(session, server, role_name, user_text, reply_text, *, key, model,
                   fail=False, timeout=20, allow_memory=True, profile_marker=None):
    prompt = role_prompt(role_name)
    if allow_memory:
        # #32 选中记忆时会有角色设定 system 之后的记忆 system；只校验前缀，
        # 内容由本函数与调用方逐项核对。
        _server_expect(server, key=key, model=model, stream=False, systems=None,
                       reasoning_effort=None)
    else:
        _server_expect(server, key=key, model=model, stream=False,
                       role_prompt=prompt or None, reasoning_effort=None)
    if fail:
        server.respond_status(503)
    else:
        server.respond_ok(reply_text)
    index = server.mark()
    ui.send_message(session, user_text)
    record = server.wait_for_request(index, timeout=timeout)
    require(not record.violations,
            f'聊天请求不符合角色/参数约束：{record.violations}')
    systems = [m.get('content') for m in record.messages() if m.get('role') == 'system']
    require(systems and systems[0] == prompt,
            '聊天请求未把当前角色设定作为首个 system')
    if not allow_memory:
        require(len(systems) == 1, '无记忆聊天出现额外 system 消息')
    if profile_marker:
        require(profile_marker not in record.body_text,
                '聊天请求不应携带已清空的个人档案')
    if fail:
        ui.wait_hint(session, ui.ERROR_SERVER_HINTS, '失败轮次未显示固定提示', timeout=timeout)
        require(ui.retry_visible(session.device), '失败轮次无重试入口')
    else:
        ui.wait_contains(session, reply_text, timeout=timeout,
                         reason='聊天回复未显示')
    return record


def proposal_payload(entries):
    return json.dumps({'proposals': entries}, ensure_ascii=False)


def add_entry(title, body, *, kind='user_statement', time_text='现在', participants=None,
              tags=None, source_turns=(1,)):
    if participants is None:
        participants = ['你'] if kind == 'user_statement' else ['你', '阿禾']
    return {'op': 'add', 'entry': {
        'title': title, 'body': body, 'kind': kind, 'time': time_text,
        'participants': list(participants), 'tags': list(tags or []),
        'source_turns': list(source_turns),
    }}


def change_entry(target_id, title, body, *, kind='user_statement', time_text='现在',
                 participants=None, tags=None, source_turns=(1,)):
    if participants is None:
        participants = ['你'] if kind == 'user_statement' else ['你', '阿禾']
    return {'op': 'change', 'target_id': target_id, 'new_entry': {
        'title': title, 'body': body, 'kind': kind, 'time': time_text,
        'participants': list(participants), 'tags': list(tags or []),
        'source_turns': list(source_turns),
    }}


def _proposal_checkbox_state(
        session, title, *, item_selector='.memory-root .memory-proposal-item',
        title_selector='.memory-proposal-title'):
    """只读 DOM 读取标题所在复合项的勾选/禁用状态。"""
    title_json = json.dumps(title)
    value = _page_value(session, (
        "(()=>{"
        "const items=all(" + json.dumps(item_selector) + ").filter(it=>"
        "(q(" + json.dumps(title_selector) + ",it)?.textContent??'')===" + title_json + ");"
        "if(items.length!==1){return {count:items.length,hasCheckbox:false,"
        "checkboxCount:null,checked:null,disabled:null};}"
        "const boxes=all('input[type=checkbox]',items[0]);"
        "if(boxes.length!==1){return {count:1,hasCheckbox:false,"
        "checkboxCount:boxes.length,checked:null,disabled:null};}"
        "const box=boxes[0];"
        "return {count:1,hasCheckbox:true,checkboxCount:1,"
        "checked:!!box.checked,disabled:!!box.disabled};"
        "})()"
    ))
    require(isinstance(value, dict), '无法读取提案勾选状态')
    return value


def _toggle_proposal_title(session, title):
    device = session.device
    state = _proposal_checkbox_state(session, title)
    require(state.get('count') == 1, f'提案标题不唯一或缺失：{title}')
    require(state.get('hasCheckbox') is True, '提案复选框缺失或不唯一')
    require(state.get('checkboxCount') == 1, '提案复选框缺失或不唯一')
    require(state.get('disabled') is not True, '提案复选框不可用')
    before = state.get('checked')
    require(isinstance(before, bool), '无法读取提案勾选状态')
    require(before is True, '待取消的提案当前未勾选')
    reveal(session, title, exact=True)
    boxes = [n for n in pkg_nodes(device)
             if (n.get('class') or '').endswith('CheckBox')
             and title in ((n.get('text') or '') + (n.get('content-desc') or ''))]
    require(len(boxes) == 1, '未唯一找到提案复选框')
    box = boxes[0]
    require((box.get('enabled') or 'true') != 'false', '提案复选框不可用')
    device.click(*node_center(box))
    after = None
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        time.sleep(.15)
        current = _proposal_checkbox_state(session, title)
        require(current.get('count') == 1, '切换后提案标题不唯一或缺失')
        require(current.get('hasCheckbox') is True, '切换后提案复选框缺失或不唯一')
        require(current.get('checkboxCount') == 1, '切换后提案复选框缺失或不唯一')
        require(isinstance(current.get('checked'), bool), '切换后提案勾选状态不可读')
        if current.get('checked') is not before:
            after = current.get('checked')
            break
    require(after is False, '提案取消后仍为勾选或状态未变化')


def _save_selected_label(session):
    # 长提案列表下保存按钮在视口外，需先滚动进入无障碍树。
    node = reveal(session, '保存所选', exact=False, timeout=45)
    label = (node.get('text') or node.get('content-desc') or '').strip()
    require(label.startswith('保存所选'), '保存所选按钮定位异常')
    require((node.get('enabled') or 'true') != 'false', '保存所选按钮不可用')
    return label


def organize_memory(session, server, role_name, content, *, key, model,
                    save=True, deselect_titles=(), inspect_preview=False,
                    preview_required=(), preview_forbidden=(), timeout=25,
                    http_status=None):
    """走确认页→发送整理；返回 dict(record, outcome, selected_label)。"""
    _server_expect(server, key=key, model=model, stream=False,
                   systems=(system_instruction(role_name),), reasoning_effort=None)
    if http_status is None:
        server.respond_ok(content)
    else:
        server.respond_status(http_status)
    index = server.mark()
    open_memory_page(session, role_name)
    tap_text(session, '整理记忆')
    until(lambda: '发送并整理' in (try_page_text(session) or ''),
          '整理确认页未加载', 15)
    require('不发送：其他角色、个人档案、API Key、失败残文、未完成轮次。'
            in page_text(session), '整理确认页缺少不发送范围说明')
    if inspect_preview:
        tap_text(session, '展开查看将发送的全文')
        until(lambda: '收起将发送的全文' in (try_page_text(session) or ''),
              '整理确认页预览未展开', 15)
        text = page_text(session)
        for marker in preview_required:
            require(marker in text, '整理确认页预览缺少预期内容')
        for marker in preview_forbidden:
            require(marker not in text, '整理确认页预览出现不应发送的内容')
        tap_text(session, '收起将发送的全文')
    tap_text(session, '发送并整理')
    record = server.wait_for_request(index, timeout=30)
    require(not record.violations,
            f'整理请求不符合契约：{record.violations}')

    def outcome():
        text = try_page_text(session) or ''
        if '整理结果 · 待你确认' in text:
            return 'proposal'
        if '本次没有整理出新的记忆，对话仍算未整理' in text:
            return 'empty'
        if '整理失败，记忆没有改变：' in text:
            return 'failed'
        return None

    result = until(outcome, '整理没有出现提案/空提案/失败结果', timeout)
    selected_label = None
    if result == 'proposal':
        for title in deselect_titles:
            _toggle_proposal_title(session, title)
        if save:
            selected_label = _save_selected_label(session)
            tap_text(session, '保存所选', exact=False)
            until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',))
                  and not ui.has_text(session.device, ('整理结果',)),
                  '提案保存后未返回记忆页', timeout)
            # 保存失败的固定错误应暴露。
            if ui.has_text(session.device, ('保存失败，请稍后重试', '请至少选择一项'), exact=False):
                raise RuntimeError('整理提案未保存')
    elif result == 'empty':
        until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',)),
              '空提案后未返回记忆页', 10)
    else:
        until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',)),
              '整理失败后未返回记忆页', 10)
    return {'record': record, 'outcome': result, 'selected_label': selected_label}


def _open_transfer_select(session, role_name):
    open_memory_page(session, role_name)
    tap_text(session, '交给其他角色…')
    until(lambda: '选择要交出的记忆' in (try_page_text(session) or ''),
          '转交选择页未加载', 15)
    until(lambda: any(label in (try_page_text(session) or '')
                      for label in ('共 ', '还没有可交出的记忆', '暂无可显示的记忆')),
          '转交候选未加载', 15)


def _toggle_transfer_title(session, title):
    device = session.device
    state = _proposal_checkbox_state(
        session, title, item_selector='.memory-root .memory-transfer-candidate')
    require(state.get('count') == 1, f'转交候选标题不唯一或缺失：{title}')
    require(state.get('hasCheckbox') is True, '转交候选复选框缺失或不唯一')
    require(state.get('checkboxCount') == 1, '转交候选复选框缺失或不唯一')
    require(state.get('disabled') is not True, '转交候选复选框不可用')
    require(state.get('checked') is False, '待勾选的转交候选当前已勾选')
    box = _reveal_node(
        session,
        lambda item: ((item.get('class') or '').endswith('CheckBox')
                      and title in _node_text(item)),
        '未唯一找到转交候选复选框')
    require((box.get('enabled') or 'true') != 'false', '转交候选复选框不可用')
    device.click(*node_center(box))
    after = None
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        time.sleep(.15)
        current = _proposal_checkbox_state(
            session, title, item_selector='.memory-root .memory-transfer-candidate')
        require(current.get('count') == 1, '勾选后转交候选标题不唯一或缺失')
        require(current.get('hasCheckbox') is True, '勾选后转交候选复选框缺失或不唯一')
        require(current.get('checkboxCount') == 1, '勾选后转交候选复选框缺失或不唯一')
        require(isinstance(current.get('checked'), bool), '转交候选勾选状态不可读')
        if current.get('checked') is True:
            after = True
            break
    require(after is True, '转交候选复选框点击后未勾选')


def _click_next(session):
    tap_text(session, '下一步')
    until(lambda: any(label in (try_page_text(session) or '')
                      for label in ('选择目标角色', '确认交给',
                                    '正在生成预览', '正在读取可转交的角色')),
          '未进入转交下一步', 15)


def _target_selected(session, target):
    value = _page_value(session, (
        "(()=>{const labels=all('.memory-root .memory-target-choice');"
        "const hit=labels.find(l=>(q('.memory-choice-label',l)?.textContent??'')==="
        + json.dumps(target) + ");"
        "if(!hit) return false; const box=q('input[type=radio]',hit);"
        "return !!box && box.checked;})()"
    ))
    return value is True


def _choose_transfer_target(session, target, excluded=()):
    until(lambda: '选择目标角色' in (try_page_text(session) or ''),
          '目标选择页未加载', 15)
    # 只读目标候选 DOM；整棵无障碍树会包含包名/角色页残留，且候选可能不在首屏。
    selector = '.memory-root .memory-choice-label'
    until(lambda: bool(page_texts(session, selector)), '目标角色未加载', 15)
    candidates = set(page_texts(session, selector))
    require(candidates, '未读取到转交目标候选')
    require(target in candidates, f'目标候选未出现：{target}')
    for name in excluded:
        require(name not in candidates, f'链上角色不应出现在转交目标：{name}')
    _click_radio(session, target, '未找到目标角色单选')
    until(lambda: _target_selected(session, target),
          f'目标角色未选中：{target}', 10)
    until(lambda: f'目标：{target}' in (try_page_text(session) or ''),
          f'未选中目标角色：{target}', 8)
    _click_next(session)


def _wait_preview(session, target, timeout=20):
    until(lambda: (lambda text: text is not None
                   and f'确认交给{target}这些记忆？' in text)(try_page_text(session)),
          f'未进入转交预览：{target}', timeout)
    until(lambda: (lambda text: text is not None
                   and '正在读取预览' not in text
                   and '正在生成预览' not in text)(try_page_text(session)),
          '转交预览未加载', timeout)


def transfer_flow(session, source, target, titles, *, cancel=False, back_stage=None,
                  excluded_targets=(), expect_duplicates=False, required=(),
                  forbidden=(), timeout=25):
    """从源角色记忆页完成（或取消）一次转交；不依赖网络。"""
    _open_transfer_select(session, source)
    for title in titles:
        _toggle_transfer_title(session, title)
    until(lambda: f'已选 {len(titles)} 条' in (try_page_text(session) or ''),
          '转交选择数量不符', 8)
    _click_next(session)
    _choose_transfer_target(session, target, excluded=excluded_targets)
    _wait_preview(session, target)
    preview_count = page_count(session, '.memory-root .memory-transfer-preview-item')
    require(preview_count == len(titles),
            f'转交预览条目数不符：期望 {len(titles)}，实际 {preview_count}')
    tree = page_text(session)
    if expect_duplicates:
        require('已有相同内容与原始归属的副本' in tree,
                '重复副本未显示提示')
        require('已存在，无需重复转交' in tree or '无需重复转交' in tree,
                '全部重复时未显示无需重复转交')
        confirm = reveal(session, f'确认交给{target}', exact=True, timeout=30)
        require((confirm.get('enabled') or 'true') == 'false',
                '全部重复时确认按钮仍可用')
        tap_text(session, '取消')
        until(lambda: ui.has_text(session.device, (f'{source}的记忆',)),
              '取消预览后未回记忆页', 10)
        back_to_chat(session)
        return {'duplicates': True}
    for marker in required:
        require(marker in tree, '转交预览缺少应包含内容')
    for marker in forbidden:
        require(marker not in tree, '转交预览出现不应泄露内容')
    if cancel:
        tap_text(session, '取消')
        until(lambda: ui.has_text(session.device, (f'{source}的记忆',)),
              '取消后未回记忆页', 10)
        back_to_chat(session)
        return {'cancelled': True}
    tap_text(session, f'确认交给{target}', exact=True)
    until(lambda: ui.has_text(session.device, (f'已交给{target}',), exact=False)
          or ui.has_text(session.device, (f'{source}的记忆',)),
          '转交确认后未返回记忆页', timeout)
    back_to_chat(session)
    return {'confirmed': True}


def transfer_cancel_and_change_target(session, source, title, first_target, second_target,
                                      *, excluded=(), required=(), forbidden=()):
    """选条→首目标预览→返回→改选次目标预览→取消；全程不写。"""
    _open_transfer_select(session, source)
    _toggle_transfer_title(session, title)
    until(lambda: '已选 1 条' in (try_page_text(session) or ''), '转交选择数量不符', 8)
    _click_next(session)
    _choose_transfer_target(session, first_target, excluded=excluded)
    _wait_preview(session, first_target)
    require(page_count(session, '.memory-root .memory-transfer-preview-item') == 1,
            '首次转交预览条目数不符')
    tree = page_text(session)
    for marker in required:
        require(marker in tree, '首次转交预览缺少应包含内容')
    for marker in forbidden:
        require(marker not in tree, '首次转交预览出现不应泄露内容')
    session.device.press('back')
    until(lambda: '选择目标角色' in (try_page_text(session) or ''),
          '返回目标选择页失败', 15)
    _choose_transfer_target(session, second_target, excluded=excluded)
    _wait_preview(session, second_target)
    require(page_count(session, '.memory-root .memory-transfer-preview-item') == 1,
            '改选后的转交预览条目数不符')
    tree = page_text(session)
    for marker in required:
        require(marker in tree, '改选后的转交预览缺少应包含内容')
    for marker in forbidden:
        require(marker not in tree, '改选后的转交预览出现不应泄露内容')
    tap_text(session, '取消')
    until(lambda: ui.has_text(session.device, (f'{source}的记忆',)),
          '返回改选取消后未回记忆页', 10)
    back_to_chat(session)
    return {'cancelled': True}


def clear_current_role(session, role_name):
    open_more_menu(session.device)
    tap_text(session, '清除本机历史…')
    wait_text(session, '清除本机历史')
    tap_text(session, '继续')
    wait_text(session, f'清除{role_name}的本机历史？')
    tap_text(session, f'清除{role_name}的历史')
    until(lambda: ui.has_text(session.device, (f'已清除{role_name}的本机历史',)),
          '清除成功提示未出现', 30)
    ui.wait_chat_page(session)


def _expanded_memory_request_body(session):
    """只读展开后的唯一 #request-memory-body.textContent，保持逐字原样。"""
    require(page_count(session, '#request-memory-body') == 1,
            '展开后完整请求体节点不唯一或缺失')
    return page_text(session, '#request-memory-body')


def open_recent_memory_record(session, range_text, *, expect_absent=(), expect_present=(),
                              expand_body=False, expected_body=None):
    """打开 #26 记忆整理记录；expected_body 提供时与 DOM 完整请求体逐字比较。"""
    open_recent_memory_tab(session)
    tap_text(session, range_text, exact=False)
    until(lambda: '请求内容' in (try_page_text(session, '.request-root') or ''),
          '记忆整理详情未加载', 15)
    until(lambda: (lambda text: text is not None and '正在读取' not in text)(
        try_page_text(session, '.request-root')),
          '记忆整理详情未加载', 15)
    if expand_body:
        if not page_exists(session, '#request-memory-body'):
            _click_button_prefix(session, '展开查看完整请求体',
                                 '未找到展开完整请求体按钮')
            until(lambda: page_exists(session, '#request-memory-body'),
                  '完整请求体未展开', 15)
        require(page_count(session, '#request-memory-body') == 1,
                '展开后完整请求体节点不唯一或缺失')
    if expected_body is not None:
        require(expand_body, '核对完整请求体前必须展开 #26 详情')
        require(_expanded_memory_request_body(session) == expected_body,
                '#26 最终请求体与假服务实收不一致')
    tree = page_text(session, '.request-root')
    for marker in expect_present:
        require(marker in tree, '记忆整理记录缺少预期内容')
    for marker in expect_absent:
        require(marker not in tree, '记忆整理记录出现不应泄露内容')
    return tree


def open_recent_dialogue_attempt(session, *, expand_role_memory=False):
    open_recent_dialogue_tab(session)
    try:
        until(lambda: '请求内容' in (try_page_text(session, '.request-root') or ''),
              '对话详情未加载', 4)
    except TimeoutError:
        # #26 默认最新尝试；若尚未展开详情，点列表首个尝试。
        labels = page_texts(session, '.request-root .request-attempt-label')
        if labels:
            tap_text(session, labels[0], exact=True)
            time.sleep(.2)
        until(lambda: '请求内容' in (try_page_text(session, '.request-root') or ''),
              '对话详情未加载', 15)
    until(lambda: (lambda text: text is not None and '正在读取' not in text)(
        try_page_text(session, '.request-root')),
          '最近请求详情未加载', 15)
    if expand_role_memory and '角色记忆（system）' in page_text(session, '.request-root'):
        if not page_exists(session, '#request-role-memory-content'):
            _click_button_prefix(session, '角色记忆（system）',
                                 '未找到角色记忆来源按钮')
            until(lambda: page_exists(session, '#request-role-memory-content'),
                  '角色记忆来源未展开', 15)
    return page_text(session, '.request-root')


# ---- 私有文件快照（只读；用于存储/索引与独立副本断言） --------------------
def _private_files(session):
    return session.private_list()


def memory_snapshots(session):
    files = _private_files(session)
    generations = {}
    for path in files:
        match = re.fullmatch(r'no_backup/memory/role-(\d+)/current', path)
        if not match:
            continue
        role_id = int(match.group(1))
        raw = session.private_read(path).decode('utf-8')
        text = raw[:-1] if raw.endswith('\n') else raw
        require(text.isdigit() and (text == '0' or not text.startswith('0')),
                f'角色 {role_id} 的 current 代次文件非法')
        generations[role_id] = int(text)
    snapshots = {}
    for role_id, generation in generations.items():
        path = f'no_backup/memory/role-{role_id}/gen-{generation}/snapshot.json'
        require(path in files, f'角色 {role_id} 的当前代次快照缺失')
        try:
            data = json.loads(session.private_read(path).decode('utf-8'))
        except Exception as error:
            raise RuntimeError(f'无法读取记忆快照：{path}') from error
        snapshots[role_id] = data
    return snapshots


def transfer_snapshots(session):
    snapshots = {}
    for path in _private_files(session):
        match = re.fullmatch(r'no_backup/transfers/role-(\d+)\.json', path)
        if not match:
            continue
        role_id = int(match.group(1))
        try:
            snapshots[role_id] = json.loads(session.private_read(path).decode('utf-8'))
        except Exception as error:
            raise RuntimeError(f'无法读取转交区快照：{path}') from error
    return snapshots


def role_id_by_memory_markers(session, *markers):
    for role_id, snapshot in memory_snapshots(session).items():
        text = json.dumps(snapshot, ensure_ascii=False)
        if all(marker in text for marker in markers):
            return role_id
    raise RuntimeError('未找到同时包含指定标记的原生记忆快照')


def role_id_by_transfer_marker(session, marker, *, chain_length=None):
    found = []
    for role_id, snapshot in transfer_snapshots(session).items():
        text = json.dumps(snapshot, ensure_ascii=False)
        if marker not in text:
            continue
        copies = snapshot.get('copies') or []
        if chain_length is None or any(
                len((copy.get('origin') or {}).get('chain') or []) == chain_length
                for copy in copies):
            found.append(role_id)
    require(len(found) == 1,
            f'按转交标记定位目标角色不唯一：{found}')
    return found[0]


def entry_in_snapshot(snapshot, *, title=None, title_contains=None, body_contains=None,
                      kind=None, state=None):
    for entry in snapshot.get('entries') or []:
        if title is not None and entry.get('title') != title:
            continue
        if title_contains is not None and title_contains not in (entry.get('title') or ''):
            continue
        if body_contains is not None and body_contains not in (entry.get('body') or ''):
            continue
        if kind is not None and entry.get('kind') != kind:
            continue
        if state is not None and entry.get('state') != state:
            continue
        return entry
    return None


def snapshot_entries(snapshot):
    return list(snapshot.get('entries') or [])


def transfer_copies(snapshot):
    return list(snapshot.get('copies') or [])


def assert_private_marker(session, marker, *, role_ids=(), present=True):
    """只检查指定角色/转交文件；不把其他角色的内容误判为泄露。"""
    require(tuple(role_ids), '至少指定一个角色以检查私有文件')
    files = _private_files(session)
    for role_id in role_ids:
        covered = 0
        matched = False
        for path in files:
            if not (path.startswith(f'no_backup/memory/role-{role_id}/')
                    or path.startswith(f'no_backup/transfers/role-{role_id}.')):
                continue
            if not path.endswith(('.json', '.md')):
                continue
            covered += 1
            text = session.private_read(path).decode('utf-8', errors='replace')
            if marker in text:
                matched = True
        require(covered, f'未找到角色 {role_id} 的可检查记忆/转交文件')
        if present:
            require(matched, f'角色 {role_id} 文件缺少预期记忆内容')
        else:
            require(not matched, f'角色 {role_id} 文件出现不应包含的内容')

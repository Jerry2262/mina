"""#31/#33 设备验收私有 helper：只被 memory_transfer.py 与 clear-qa 复用。

不修改共享 harness/chat_ui/fake_chat_server；只组合现有 UI、roles_29 与
FakeChatServer。所有数据均为虚构标记；不打印/保存假密钥、私钥或请求正文。
"""

import json
import re
import secrets
import time

from fake_chat_server import FakeChatServer
from harness import (PKG, find_text_node, node_bounds, node_center,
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


def _webview_visible(session, node):
    bounds = node_bounds(node)
    if bounds[2] <= bounds[0] or bounds[3] <= bounds[1]:
        return False
    web = reasoning._webview_bounds(session.device)
    if web is None:
        return True
    cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
    return web[0] <= cx <= web[2] and web[1] <= cy <= web[3]


def reveal(session, labels, *, exact=True, timeout=15):
    """等待文本出现；若在 WebView 可视区外，纵向滚动直到可见。"""
    if isinstance(labels, str):
        labels = (labels,)
    device = session.device
    web = reasoning._webview_bounds(device)
    width, height = device.window_size()
    deadline = time.monotonic() + timeout
    while True:
        try:
            node = find_text_node(device, labels, timeout=0.4, exact=exact)
        except TimeoutError:
            node = None
        if node is not None:
            bounds = node_bounds(node)
            cx, cy = (bounds[0] + bounds[2]) // 2, (bounds[1] + bounds[3]) // 2
            if bounds[2] > bounds[0] and bounds[3] > bounds[1] and (
                    web is None or (web[0] <= cx <= web[2] and web[1] <= cy <= web[3])):
                return node
            above = web is not None and cy < web[1]
        else:
            above = False
        if web is not None:
            if above:
                device.swipe(width // 2, int(height * .32), width // 2, int(height * .7), duration=.25)
            else:
                device.swipe(width // 2, int(height * .7), width // 2, int(height * .32), duration=.25)
        else:
            device.swipe(width // 2, int(height * .7), width // 2, int(height * .3), duration=.25)
        if time.monotonic() >= deadline:
            raise TimeoutError(f'滚动后仍未找到可见文本：{"、".join(labels)}')
        time.sleep(.25)


def tap_text(session, labels, *, exact=True, timeout=15):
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
    until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',))
          or ui.has_text(session.device, ('核心记忆', '还没有记忆', '整理记忆')),
          '记忆页未打开', 15)
    until(lambda: not ui.has_text(session.device, ('正在读取',), exact=False)
          and (ui.has_text(session.device, ('整理记忆',))
               or ui.has_text(session.device, ('还没有记忆',))),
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
        wait_text(session, '暂无记忆整理记录')
    else:
        wait_text(session, ('记忆整理 ·', '暂无记忆整理记录'), exact=False)


def open_recent_dialogue_tab(session):
    open_recent_page(session)
    # 默认对话；若上一次停在记忆整理，切回。
    if ui.has_text(session.device, ('对话',)):
        tap_text(session, '对话')


def target_copy_page(session, role_name):
    switch_role(session, role_name)
    open_memory_page(session, role_name)


def set_text_after_label(session, label, value, *, timeout=12):
    """按可访问标签定位紧随其后的 EditText/textarea 并写入，读回确认。"""
    device = session.device
    reveal(session, label, exact=True, timeout=timeout)

    def locate(require_input=True):
        nodes = pkg_nodes(device)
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

    node = until(locate, f'未找到字段：{label}', timeout)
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
    current = (locate(require_input=False) or {}).get('text') or ''
    if current != value:
        target = locate(require_input=False) or node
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
    current = (locate(require_input=False) or {}).get('text') or ''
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
    reveal(session, title, exact=False)
    _click_nearest(session, '纠正', title, exact=False)
    wait_text(session, '纠正这条记忆')


def correct_memory(session, role_name, title, kind, *, new_text=None, end_time=None,
                   unknown_time=False):
    """kind: 之前记错了 / 现在变了 / 不再记住。"""
    click_correction_for(session, title)
    tap_text(session, kind)
    if kind == '之前记错了' and new_text is not None:
        set_text_after_label(session, '我实际上……', new_text)
    if kind == '现在变了':
        if new_text is not None:
            set_text_after_label(session, '现在的情况', new_text)
        if unknown_time:
            tap_text(session, '时间不详')
        else:
            require(end_time, '现在变了必须提供结束时间或勾选时间不详')
            set_text_after_label(session, '结束时间', end_time)
    tap_text(session, '保存更正')
    until(lambda: ui.has_text(session.device, (f'{role_name}的记忆',))
          and not ui.has_text(session.device, ('纠正这条记忆',)), '更正面板未关闭', 20)
    # 保存失败的固定错误应向上暴露，而不是当作完成。
    if ui.has_text(session.device, ('未能保存更正', '结束时间无效', '更正内容最多'), exact=False):
        raise RuntimeError(f'更正未保存：{title}')


def expand_corrected_section(session, *, transfer=False):
    note = ('已纠正或已移除的转交副本；不作为事实，已移除副本不保留原文'
            if transfer else '已纠正')
    if ui.has_text(session.device, ('之前记错了，不再作为事实', '已移除记录，不保留原文'), exact=False):
        return
    label = '已纠正（来自其他角色）' if transfer else '已纠正 ·'
    tap_text(session, label, exact=False)
    until(lambda: ui.has_text(session.device, ('之前记错了，不再作为事实', '已移除记录，不保留原文'), exact=False),
          '已纠正区未展开', 10)


def open_index_topic(session, topic):
    tap_text(session, topic, exact=True)
    time.sleep(.6)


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


def _toggle_proposal_title(session, title):
    device = session.device
    anchor = reveal(session, title, exact=False)
    ax, ay = node_center(anchor)
    boxes = [n for n in pkg_nodes(device)
             if (n.get('class') or '').endswith('CheckBox')]
    if boxes:
        box = min(boxes, key=lambda n: abs(node_center(n)[1] - ay))
        before = box.get('checked')
        device.click(*node_center(box))
        time.sleep(.25)
        after = min([n for n in pkg_nodes(device)
                     if (n.get('class') or '').endswith('CheckBox')],
                    key=lambda n: abs(node_center(n)[1] - ay)).get('checked')
        if before == after:
            device.click(*node_center(anchor))
            time.sleep(.2)
    else:
        device.click(*node_center(anchor))
        time.sleep(.2)


def _save_selected_label(session):
    nodes = _text_nodes(session.device, lambda value: value.startswith('保存所选'))
    require(nodes, '未找到保存所选按钮')
    return (nodes[0].get('text') or '').strip()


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
    wait_text(session, '发送并整理', timeout=15)
    require(ui.has_text(session.device,
                        ('不发送：其他角色、个人档案、API Key、失败残文、未完成轮次。',),
                        exact=False),
            '整理确认页缺少不发送范围说明')
    if inspect_preview:
        tap_text(session, '展开查看将发送的全文')
        wait_text(session, '收起将发送的全文')
        tree = session.device.dump_hierarchy()
        for marker in preview_required:
            require(marker in tree, '整理确认页预览缺少预期内容')
        for marker in preview_forbidden:
            require(marker not in tree, '整理确认页预览出现不应发送的内容')
        tap_text(session, '收起将发送的全文')
    tap_text(session, '发送并整理')
    record = server.wait_for_request(index, timeout=30)
    require(not record.violations,
            f'整理请求不符合契约：{record.violations}')

    def outcome():
        tree = session.device.dump_hierarchy()
        if '整理结果 · 待你确认' in tree:
            return 'proposal'
        if '本次没有整理出新的记忆，对话仍算未整理' in tree:
            return 'empty'
        if '整理失败，记忆没有改变：' in tree:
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
                  and not ui.has_text(session.device, ('整理结果 · 待你确认',)),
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
    wait_text(session, '选择要交出的记忆')
    until(lambda: ui.has_text(session.device, ('共 ', '还没有可交出的记忆', '暂无可显示的记忆'),
                               exact=False),
          '转交候选未加载', 15)


def _toggle_transfer_title(session, title):
    device = session.device
    anchor = reveal(session, title, exact=False)
    ax, ay = node_center(anchor)
    boxes = [n for n in pkg_nodes(device)
             if (n.get('class') or '').endswith('CheckBox')]
    if boxes:
        box = min(boxes, key=lambda n: abs(node_center(n)[1] - ay))
        device.click(*node_center(box))
    else:
        device.click(*node_center(anchor))
    time.sleep(.25)


def _click_next(session):
    tap_text(session, '下一步')
    until(lambda: ui.has_text(session.device, ('选择目标角色', '确认交给', '正在生成预览', '正在读取可转交的角色'),
                               exact=False), '未进入转交下一步', 15)


def _choose_transfer_target(session, target, excluded=()):
    wait_text(session, '选择目标角色')
    until(lambda: not ui.has_text(session.device, ('正在读取可转交的角色',), exact=False),
          '目标角色未加载', 15)
    # 只在实际目标候选区域内核对排除角色；整棵无障碍树会包含包名/角色页残留。
    device = session.device
    nodes = pkg_nodes(device)

    def exact_node(label):
        for node in nodes:
            if any((node.get(attr) or '').strip() == label
                   for attr in ('text', 'content-desc')):
                return node
        return None

    title = exact_node('选择目标角色')
    action = exact_node('下一步')
    require(title is not None and action is not None, '未找到目标角色候选区域')
    top, bottom = node_bounds(title)[3], node_bounds(action)[1]
    candidates = set()
    for node in nodes:
        x0, y0, x1, y1 = node_bounds(node)
        if (x1 <= x0 or y1 <= y0 or not top <= (y0 + y1) // 2 <= bottom):
            continue
        for attr in ('text', 'content-desc'):
            value = (node.get(attr) or '').strip()
            if value:
                candidates.add(value)
    require(candidates, '未读取到转交目标候选')
    require(target in candidates, f'目标候选未出现：{target}')
    for name in excluded:
        require(name not in candidates, f'链上角色不应出现在转交目标：{name}')
    tap_text(session, target, exact=True)
    until(lambda: ui.has_text(session.device, (f'目标：{target}',), exact=False),
          f'未选中目标角色：{target}', 8)
    _click_next(session)


def _wait_preview(session, target, timeout=20):
    until(lambda: ui.has_text(session.device, (f'确认交给{target}这些记忆？',)),
          f'未进入转交预览：{target}', timeout)
    until(lambda: not ui.has_text(session.device, ('正在读取预览', '正在生成预览'), exact=False),
          '转交预览未加载', timeout)


def transfer_flow(session, source, target, titles, *, cancel=False, back_stage=None,
                  excluded_targets=(), expect_duplicates=False, required=(),
                  forbidden=(), timeout=25):
    """从源角色记忆页完成（或取消）一次转交；不依赖网络。"""
    _open_transfer_select(session, source)
    for title in titles:
        # 先确认候选标题存在；旧被取代的过去版本不应出现。
        reveal(session, title, exact=False)
        _toggle_transfer_title(session, title)
    until(lambda: ui.has_text(session.device, (f'已选 {len(titles)} 条',)),
          '转交选择数量不符', 8)
    _click_next(session)
    _choose_transfer_target(session, target, excluded=excluded_targets)
    _wait_preview(session, target)
    tree = session.device.dump_hierarchy()
    if expect_duplicates:
        require('已有相同内容与原始归属的副本' in tree,
                '重复副本未显示提示')
        require('已存在，无需重复转交' in tree or '无需重复转交' in tree,
                '全部重复时未显示无需重复转交')
        confirm = reveal(session, f'确认交给{target}', exact=True, timeout=5)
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
    reveal(session, title, exact=False)
    _toggle_transfer_title(session, title)
    until(lambda: ui.has_text(session.device, ('已选 1 条',)), '转交选择数量不符', 8)
    _click_next(session)
    _choose_transfer_target(session, first_target, excluded=excluded)
    _wait_preview(session, first_target)
    tree = session.device.dump_hierarchy()
    for marker in required:
        require(marker in tree, '首次转交预览缺少应包含内容')
    for marker in forbidden:
        require(marker not in tree, '首次转交预览出现不应泄露内容')
    session.device.press('back')
    wait_text(session, '选择目标角色')
    _choose_transfer_target(session, second_target, excluded=excluded)
    _wait_preview(session, second_target)
    tree = session.device.dump_hierarchy()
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
    """从展开后的 DOM 无障碍文本取完整最终请求体；返回唯一最长候选。"""
    bodies = []
    for node in pkg_nodes(session.device):
        for attr in ('text', 'content-desc'):
            value = node.get(attr) or ''
            if (value.startswith('{"model":') and '"messages"' in value
                    and '"stream":false' in value):
                bodies.append(value)
    require(bodies, '展开后未找到完整记忆整理请求体')
    return max(bodies, key=len)


def open_recent_memory_record(session, range_text, *, expect_absent=(), expect_present=(),
                              expand_body=False, expected_body=None):
    """打开 #26 记忆整理记录；expected_body 提供时与 DOM 完整请求体逐字比较。"""
    open_recent_memory_tab(session)
    tap_text(session, range_text, exact=False)
    wait_text(session, '请求内容')
    until(lambda: not ui.has_text(session.device, ('正在读取',), exact=False),
          '记忆整理详情未加载', 15)
    if expand_body:
        tap_text(session, '展开查看完整请求体')
        wait_text(session, '收起完整请求体')
    if expected_body is not None:
        require(expand_body, '核对完整请求体前必须展开 #26 详情')
        require(_expanded_memory_request_body(session) == expected_body,
                '#26 最终请求体与假服务实收不一致')
    tree = session.device.dump_hierarchy()
    for marker in expect_present:
        require(marker in tree, '记忆整理记录缺少预期内容')
    for marker in expect_absent:
        require(marker not in tree, '记忆整理记录出现不应泄露内容')
    return tree


def open_recent_dialogue_attempt(session, *, expand_role_memory=False):
    open_recent_dialogue_tab(session)
    try:
        wait_text(session, '请求内容', timeout=4)
    except TimeoutError:
        # #26 默认最新尝试；若尚未展开详情，点列表首个尝试。
        nodes = _text_nodes(session.device, lambda value: value in ('首次', '重试')
                            or value.startswith('重试'))
        if nodes:
            session.device.click(*node_center(nodes[0]))
            time.sleep(.4)
        wait_text(session, '请求内容')
    until(lambda: not ui.has_text(session.device, ('正在读取',), exact=False),
          '最近请求详情未加载', 15)
    if expand_role_memory and ui.has_text(session.device, ('角色记忆（system）',)):
        tap_text(session, '角色记忆（system）', exact=True)
        time.sleep(.6)
    return session.device.dump_hierarchy()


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

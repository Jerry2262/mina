"""对话验收的界面适配层。

界面文案与输入框定位集中在这里，场景逻辑（chat.py）不直接写死文案；最终界面
落地后若文案/无障碍树与设计建议值不同，只调整本文件。
"""

import time

from harness import (CHAT_ENTRY_LABELS, MAINTENANCE_LABEL, node_bounds,
                     node_center, pkg_nodes, require, until)

# 设计 §2 的建议文案；实际界面确定后在这里对齐。
SETTINGS_ENTRY_TEXTS = ('设置', '模型设置', '去设置', '配置模型', '配置')
SAVE_TEXTS = ('保存', '保存设置', '保存配置')
SAVING_HINTS = ('正在保存',)
SEND_TEXTS = ('发送', '发送消息')
RETRY_TEXTS = ('重试',)
UNCONFIGURED_HINTS = ('尚未连接模型', '尚未配置模型')
CONFIG_UNREADABLE_HINTS = ('配置不可读，请重新设置', '配置不可读')
WAITING_HINTS = ('正在等待回复',)
INTERRUPTED_HINTS = ('上次发送未完成',)
ERROR_AUTH_HINTS = ('API Key 无效或没有访问权限', 'API Key 无效')
ERROR_SERVER_HINTS = ('模型服务暂时不可用',)
ERROR_KEY_REQUIRED_HINTS = ('更换基础地址后需要重新输入 API Key', '重新输入 API Key')
ERROR_NOT_SAVED_HINTS = ('消息未保存，未发送',)
ERROR_TIMEOUT_HINTS = ('等待模型回复超时',)
SAVED_KEY_TEXTS = ('已保存',)
# 空密码输入框在无障碍树中可能只暴露占位文案；这些都不是已保存的密钥。
KEY_PLACEHOLDER_TEXTS = ('', 'API Key', 'API 密钥', '密钥', '请输入 API Key',
                         '已保存，留空则保持不变')
DEFAULT_BASE_URL = 'https://api.deepseek.com'
DEFAULT_MODEL = 'deepseek-flash'


def has_text(device, labels, exact=True):
    for node in pkg_nodes(device):
        for attribute in ('text', 'content-desc'):
            value = (node.get(attribute) or '').strip()
            for label in labels:
                matched = (value == label) if exact else (label in value)
                if matched:
                    return True
    return False


def _node_now(device, labels, exact):
    nodes = pkg_nodes(device)
    for label in labels:
        for node in nodes:
            for attribute in ('text', 'content-desc'):
                value = (node.get(attribute) or '').strip()
                matched = (value == label) if exact else (label in value)
                if matched:
                    return node
    return None


def _find_text_or_reason(device, labels, exact, timeout, reason):
    deadline = time.monotonic() + timeout
    while True:
        node = _node_now(device, labels, exact)
        if node is not None:
            return node
        if time.monotonic() >= deadline:
            raise TimeoutError(reason)
        time.sleep(0.15)


def click_text(session, labels, *, exact=True, timeout=8, reason=None):
    node = _find_text_or_reason(session.device, labels, exact, timeout,
                                reason or f'未找到可点击文本：{"、".join(labels)}')
    session.device.click(*node_center(node))
    return node


def hierarchy_contains(session, needle):
    return needle in session.device.dump_hierarchy()


def ui_lacks(session, needle, reason, timeout=1.5):
    """等待短暂时间后断言当前界面（含无障碍树）不出现指定字符串；不输出该字符串。"""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if hierarchy_contains(session, needle):
            raise RuntimeError(reason)
        time.sleep(0.15)


def wait_contains(session, needle, timeout=15, reason=None):
    """等待某段文本出现在界面树中（用于最新回复/用户消息）。"""
    _find_chat_text(session, (needle,), False, timeout,
                    reason or '界面未显示预期文本')
    return True


def _chat_viewport(device):
    nodes = pkg_nodes(device)
    webviews = [node for node in nodes
                if (node.get('class') or '').endswith('WebView')]
    if not webviews:
        return None
    x0, y0, x1, y1 = node_bounds(webviews[-1])
    edits = [node for node in nodes if (node.get('class') or '').endswith('EditText')]
    if edits:
        y1 = min(y1, min(node_bounds(node)[1] for node in edits) - 20)
    return x0, y0, x1, y1


def _visible_chat_node(session, labels, exact, require_full):
    node = _node_now(session.device, labels, exact)
    if node is None:
        return None
    area = _chat_viewport(session.device)
    if area is None:
        return node
    x0, y0, x1, y1 = node_bounds(node)
    ax0, ay0, ax1, ay1 = area
    if x1 <= ax0 or x0 >= ax1:
        return None
    if require_full:
        return node if y0 >= ay0 and y1 <= ay1 else None
    center_y = (y0 + y1) // 2
    return node if ay0 <= center_y <= ay1 else None


def _find_chat_text(session, labels, exact, timeout, reason, require_full=False):
    """等待聊天内容自动滚动到可见区域；测试不得手动滚动来掩盖自动滚动缺陷。"""
    deadline = time.monotonic() + timeout
    while True:
        node = _visible_chat_node(session, labels, exact, require_full)
        if node is not None:
            return node
        if time.monotonic() >= deadline:
            if _node_now(session.device, labels, exact) is not None:
                raise TimeoutError(
                    reason + '（节点存在但不在对话可视区域内，自动滚动未生效）')
            raise TimeoutError(reason)
        time.sleep(0.2)


def editable_nodes(device):
    nodes = []
    for node in pkg_nodes(device):
        if (node.get('class') or '').endswith('EditText'):
            nodes.append(node)
    return sorted(nodes, key=lambda node: (node_bounds(node)[1], node_bounds(node)[0]))


def field_texts(session):
    return [(node.get('text') or '').strip() for node in editable_nodes(session.device)]


def is_empty_key_field(text):
    return text in KEY_PLACEHOLDER_TEXTS


def settings_fields(session, timeout=10):
    """等待设置页出现并按从上到下顺序返回 base/model/key 三个输入框。"""
    nodes = until(lambda: (editable_nodes(session.device)
                           if len(editable_nodes(session.device)) >= 3 else None),
                  '设置页未出现三个输入框（基础地址、模型名、API Key）', timeout)
    require(len(nodes) == 3,
            f'设置页输入框数量不符：期望 3，实际 {len(nodes)}；请检查无障碍树并调整 chat_ui')
    return {'base': nodes[0], 'model': nodes[1], 'key': nodes[2]}


def _field_selector(session, name):
    index = {'base': 0, 'model': 1, 'key': 2}[name]
    return session.device(className='android.widget.EditText', instance=index)


def set_settings_field(session, name, value, timeout=8):
    """把设置页字段改为 value；对非密钥字段读回验证。"""
    node = settings_fields(session, timeout)[name]
    device = session.device
    device.click(*node_center(node))
    time.sleep(0.2)
    try:
        _field_selector(session, name).set_text(value)
    except Exception:
        # 无障碍 ACTION_SET_TEXT 不生效时退回聚焦后输入。
        try:
            device.send_keys(value, clear=True)
        except Exception:
            if name == 'key':
                raise RuntimeError('设置页密钥输入失败') from None
            raise
    time.sleep(0.3)
    if name != 'key':
        index = {'base': 0, 'model': 1}[name]
        current = field_texts(session)[index]
        if current != value:
            device.click(*node_center(editable_nodes(device)[index]))
            time.sleep(0.2)
            device.send_keys(value, clear=True)
            time.sleep(0.3)
            current = field_texts(session)[index]
            require(current == value,
                    f'设置页{name}字段未接受输入（期望长度 {len(value)}，实际长度 {len(current)}）')
    settings_fields(session, timeout)


def open_settings(session, timeout=8):
    click_text(session, SETTINGS_ENTRY_TEXTS, timeout=timeout,
               reason='对话页未找到设置入口')
    settings_fields(session, timeout)


def save_settings(session, timeout=10):
    click_text(session, SAVE_TEXTS, timeout=timeout, reason='设置页未找到保存按钮')
    until(lambda: on_chat_page(session.device),
          '保存设置后未回到对话页（可能保存失败，检查界面）', timeout)


def chat_input_node(session, timeout=10):
    nodes = until(lambda: editable_nodes(session.device) or None,
                  '对话页未出现消息输入框', timeout)
    require(len(nodes) == 1,
            f'对话页输入框数量不符：期望 1，实际 {len(nodes)}；请检查无障碍树并调整 chat_ui')
    return nodes[0]


def chat_input_text(session):
    texts = field_texts(session)
    return texts[-1] if texts else ''


def set_chat_input(session, text, timeout=10):
    chat_input_node(session, timeout)
    device = session.device
    # 聊天输入用无障碍 ACTION_SET_TEXT 写入草稿，不先点击聚焦：输入法不弹出，
    # 避免键盘/布局过渡吞掉随后对发送按钮的点击（实测同样能触发 Dioxus 草稿更新）。
    try:
        device(className='android.widget.EditText', instance=0).set_text(text)
    except Exception:
        device.click(*node_center(chat_input_node(session, timeout)))
        time.sleep(0.2)
        device.send_keys(text, clear=True)
    time.sleep(0.3)
    current = chat_input_text(session)
    if current != text:
        device.click(*node_center(chat_input_node(session, timeout)))
        time.sleep(0.2)
        device.send_keys(text, clear=True)
        time.sleep(0.3)
        current = chat_input_text(session)
    require(current == text,
            f'对话输入框未接受输入（期望长度 {len(text)}，实际长度 {len(current)}）')


def send_message(session, text, timeout=10):
    set_chat_input(session, text, timeout)
    click_send(session, timeout)


def click_send(session, timeout=10):
    hide_keyboard_if_shown(session)
    click_text(session, SEND_TEXTS, timeout=timeout, reason='对话页未找到发送按钮')


def keyboard_shown(session):
    device = session.device
    width, height = device.window_size()
    nodes = pkg_nodes(device)
    webviews = [node for node in nodes
                if (node.get('class') or '').endswith('WebView')]
    if not webviews:
        return False
    return node_bounds(webviews[-1])[3] < height - max(120, height * 0.1)


def hide_keyboard_if_shown(session, timeout=5):
    """发送前若 IME 展开，先按返回收键盘，避免点击落在过渡中的按钮上。"""
    if not keyboard_shown(session):
        return
    session.device.press('back')
    until(lambda: not keyboard_shown(session), '输入法未收起', timeout)
    time.sleep(0.2)


def click_retry(session, timeout=10):
    node = _find_chat_text(session, RETRY_TEXTS, False, timeout,
                           '最新失败轮次未显示重试按钮', require_full=True)
    session.device.click(*node_center(node))


def wait_hint(session, labels, reason, timeout=10):
    return _find_chat_text(session, labels, False, timeout, reason)


def wait_notice(session, labels, reason, timeout=10):
    """输入区内的本地提示（如保存失败）不参与消息自动滚动，按普通文本等待。"""
    return _find_text_or_reason(session.device, labels, False, timeout, reason)


def saved_key_shown(session):
    return has_text(session.device, SAVED_KEY_TEXTS, exact=False)


def retry_visible(device):
    return has_text(device, RETRY_TEXTS, exact=False)


def save_rejected(session, hints, timeout=8):
    """点击保存并断言仍停留在设置页且显示固定提示（例如换源需重填密钥）。"""
    click_text(session, SAVE_TEXTS, timeout=timeout, reason='设置页未找到保存按钮')
    _find_text_or_reason(session.device, hints, False, timeout,
                         '保存被拒绝时未显示预期提示')
    require(has_text(session.device, SAVE_TEXTS), '保存被拒绝后不应离开设置页')


def leave_settings(session, timeout=8):
    """设置页系统返回对话页；若输入法先被收起则最多补按一次。"""
    for attempt in range(2):
        session.device.press('back')
        try:
            until(lambda: on_chat_page(session.device),
                  '从设置页返回未回到对话页', 3 if attempt == 0 else timeout)
            return
        except TimeoutError:
            continue
    raise RuntimeError('从设置页返回未回到对话页')


def enter_chat(session, timeout=10):
    click_text(session, CHAT_ENTRY_LABELS, timeout=timeout, reason='首页未找到对话入口')
    wait_chat_page(session, timeout)


def wait_chat_page(session, timeout=10):
    def ready():
        device = session.device
        if has_text(device, SETTINGS_ENTRY_TEXTS):
            return True
        if has_text(device, UNCONFIGURED_HINTS, exact=False):
            return True
        if has_text(device, WAITING_HINTS, exact=False):
            return True
        if has_text(device, INTERRUPTED_HINTS, exact=False):
            return True
        if retry_visible(device):
            return True
        if editable_nodes(device):
            return True
        return False

    until(ready, '未进入对话页', timeout)


def on_chat_page(device):
    """区分对话页与设置页：设置页有保存/正在保存和三个输入框。"""
    if has_text(device, SAVE_TEXTS) or has_text(device, SAVING_HINTS, exact=False):
        return False
    if (retry_visible(device)
            or has_text(device, INTERRUPTED_HINTS, exact=False)
            or has_text(device, WAITING_HINTS, exact=False)
            or has_text(device, UNCONFIGURED_HINTS, exact=False)):
        return True
    return len(editable_nodes(device)) == 1


def leave_to_home(session, timeout=10):
    # 输入法键盘展开时系统返回先收键盘，再返回首页；最多补按一次，避免误退到桌面。
    for _ in range(2):
        session.device.press('back')
        try:
            until(lambda: has_text(session.device, (MAINTENANCE_LABEL,)),
                  '从对话页返回未回到首页', 3 if _ == 0 else timeout)
            return
        except TimeoutError:
            continue
    raise RuntimeError('从对话页返回未回到首页')


def wait_unconfigured(session, timeout=10):
    wait_chat_page(session, timeout)
    _find_chat_text(session, UNCONFIGURED_HINTS, False, timeout,
                    '未配置状态下未出现“尚未连接模型”提示')


def wait_config_unreadable(session, timeout=10):
    wait_chat_page(session, timeout)
    _find_chat_text(session, CONFIG_UNREADABLE_HINTS, False, timeout,
                    '配置不可读状态下未出现固定提示')


def wait_interrupted(session, timeout=10):
    _find_chat_text(session, INTERRUPTED_HINTS, False, timeout,
                    '重启后未显示“上次发送未完成”')

"""对话验收的界面适配层。

界面文案与输入框定位集中在这里，场景逻辑（chat.py）不直接写死文案；最终界面
落地后若文案/无障碍树与设计建议值不同，只调整本文件。
"""

import time
import xml.etree.ElementTree as ET

from harness import (BACK_TO_CHAT_LABEL, MAINTENANCE_LABEL, MENU_LABEL,
                     MORE_LABEL, node_bounds, node_center, open_more_menu,
                     close_more_menu, pkg_nodes, require, until,
                     wait_chat_root)

# 设计 §2 的建议文案；实际界面确定后在这里对齐。
SETTINGS_ENTRY_TEXTS = ('设置', '模型设置', '去设置', '配置模型', '配置')
SAVE_TEXTS = ('保存', '保存设置', '保存配置')
SAVING_HINTS = ('正在保存',)
SEND_TEXTS = ('发送', '发送消息')
RETRY_TEXTS = ('重试',)
UNCONFIGURED_HINTS = ('尚未连接模型', '尚未配置模型')
UNCONFIGURED_HELP_HINTS = ('填写基础地址、模型名和 API Key 后即可开始对话',)
EMPTY_HINTS = ('还没有对话，和 mina 说点什么吧',)
LOADING_HINTS = ('正在读取本机对话与配置',)
CONFIG_UNREADABLE_HINTS = ('配置不可读，请重新设置', '配置不可读')
WAITING_HINTS = ('正在等待回复',)
INTERRUPTED_HINTS = ('上次发送未完成',)
ERROR_AUTH_HINTS = ('API Key 无效或没有访问权限', 'API Key 无效')
ERROR_SERVER_HINTS = ('模型服务暂时不可用',)
ERROR_KEY_REQUIRED_HINTS = ('更换基础地址后需要重新输入 API Key', '重新输入 API Key')
ERROR_NOT_SAVED_HINTS = ('消息未保存，未发送',)
ERROR_TIMEOUT_HINTS = ('等待模型回复超时',)
ERROR_SETTINGS_SAVE_FAILED_HINTS = ('保存失败，请稍后重试',)
SAVED_KEY_TEXTS = ('已保存',)
# 空 API Key 输入框在无障碍树中可能只暴露占位文案；这些都不是已保存的密钥。
KEY_PLACEHOLDER_TEXTS = ('', 'API Key', 'API 密钥', '密钥', '请输入 API Key',
                         '已保存，留空则保持不变', '已保存，留空保持不变')
DEFAULT_BASE_URL = 'https://api.deepseek.com'
DEFAULT_MODEL = 'deepseek-flash'
SETTINGS_LABELS = {'base': '基础地址', 'model': '模型名', 'key': 'API Key'}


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


def all_nodes(device):
    return list(ET.fromstring(device.dump_hierarchy()).iter('node'))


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


def _visible_chat_node(session, node, require_full):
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
        node = _visible_chat_node(session, _node_now(session.device, labels, exact), require_full)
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
    return [(node.get('text') or '').strip() for node in settings_fields(session).values()]


def is_empty_key_field(text):
    return text in KEY_PLACEHOLDER_TEXTS


def field_for_label(nodes, label):
    """按标签找对应输入框，不跨越下一字段。"""
    matched = False
    for node in nodes:
        if (node.get('class') or '').endswith('EditText'):
            if matched:
                return node
            continue
        for attr in ('text', 'content-desc'):
            text = (node.get(attr) or '').strip()
            if text == label:
                matched = True
            elif matched and text in (*SETTINGS_LABELS.values(), '角色设定', '思考强度'):
                return None
    return None


def settings_fields(session, timeout=10):
    def look():
        nodes = pkg_nodes(session.device)
        fields = {name: field_for_label(nodes, label) for name, label in SETTINGS_LABELS.items()}
        return fields if None not in fields.values() else None

    return until(look, '设置页缺少基础地址、模型名或 API Key 输入框', timeout)


def set_settings_field(session, name, value, timeout=8):
    """把设置页字段改为 value，并读回确认（API Key 输入现已可见）。"""
    node = settings_fields(session, timeout)[name]
    device = session.device
    resource_id = node.get('resource-id')
    require(resource_id, f'设置页{name}字段缺少控件标识')
    device(className=node.get('class'), resourceId=resource_id).set_text(value)
    until(lambda: settings_fields(session, timeout)[name].get('text') == value,
          f'设置页{name}字段未接受输入', timeout)
    if name == 'key':
        assert_key_input_visible(session, value)


def _key_node(session):
    nodes = pkg_nodes(session.device)
    for node in nodes:
        if node.get('resource-id', '').split('/')[-1] == 'role-settings-api-key':
            return node
    return field_for_label(nodes, SETTINGS_LABELS['key'])


def _key_value_visible(session, value):
    node = _key_node(session)
    return node is not None and node.get('text') == value


def _wait_key_value(session, value, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if _key_value_visible(session, value):
            return True
        time.sleep(0.2)
    return False


def assert_key_input_visible(session, value):
    """断言 API Key 是可见文本输入：无 password 掩码属性、有可见边界并完整显示测试密钥。"""
    node = _key_node(session)
    require(node is not None, '未找到 API Key 输入框')
    x0, y0, x1, y1 = node_bounds(node)
    require(x1 > x0 and y1 > y0, 'API Key 输入框没有有效可见边界')
    require((node.get('password') or '').lower() != 'true',
            'API Key 输入框仍为 password 掩码')
    require(node.get('enabled') != 'false', 'API Key 输入框不可编辑')
    text = (node.get('text') or '').strip()
    require(text == value,
            'API Key 输入框未完整显示测试密钥：'
            f'期望长度 {len(value)}，实际长度 {len(text)}')
    return node


def _click_paste_menu(session, timeout=2.5):
    labels = ('Paste', '粘贴', '貼上')
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for node in all_nodes(session.device):
            for attribute in ('text', 'content-desc'):
                value = (node.get(attribute) or '').strip()
                if value in labels:
                    session.device.click(*node_center(node))
                    return True
        time.sleep(0.15)
    return False


def _clear_system_clipboard(session, secret):
    device = session.device
    for value in ('', ' '):
        try:
            device.set_clipboard(value)
        except Exception:
            continue
        try:
            return device.clipboard != secret
        except Exception:
            return False
    return False


def paste_settings_key_from_system_clipboard(session, value, timeout=20):
    """把假 Key 放入 Android 系统剪贴板，再用系统粘贴写入 API Key 输入框。

    不调用 ACTION_SET_TEXT / set_text；粘贴后必须完整可见（长度与内容一致）。
    返回实际生效的系统粘贴方式，供验收证据记录。
    """
    device = session.device
    node = _key_node(session)
    require(node is not None, '粘贴前未找到 API Key 输入框')
    x, y = node_center(node)
    method = None
    try:
        device.set_clipboard(value)
        require(device.clipboard == value,
                'Android 系统剪贴板未保留完整假 API Key')
        device.click(x, y)
        time.sleep(0.4)
        # 优先使用系统剪贴板粘贴通道（Ctrl+V 注入当前焦点输入框）。
        try:
            device.jsonrpc.pasteClipboard()
        except Exception:
            pass
        if _wait_key_value(session, value, 4):
            method = 'system-clipboard-paste'
        if method is None:
            # 备选真实系统交互：长按输入框，选择系统菜单中的粘贴。
            device.long_click(x, y, duration=0.8)
            if _click_paste_menu(session) and _wait_key_value(session, value, 5):
                method = 'long-press-menu'
        if method is None:
            # 备选：向聚焦输入框发送 Android KEYCODE_PASTE。
            try:
                session.adb('shell', 'input', 'keyevent', '279')
            except Exception:
                pass
            if _wait_key_value(session, value, 5):
                method = 'keyevent-paste'
    finally:
        cleared = _clear_system_clipboard(session, value)
    require(method is not None,
            '系统剪贴板粘贴未将完整假 API Key 写入输入框')
    assert_key_input_visible(session, value)
    require(cleared, '测试结束前未能清除系统剪贴板中的假 API Key')
    return method


def open_settings(session, timeout=8):
    """从顶栏“更多”菜单进入设置页（设计入口）。"""
    settings, _ = open_more_menu(session.device, timeout=timeout)
    require(settings.get('enabled') != 'false', '“设置”菜单项当前不可用')
    session.device.click(*node_center(settings))
    settings_fields(session, timeout)


def open_settings_from_guide(session, timeout=8):
    """未配置/错误引导的主按钮（去设置/打开设置）进入设置页。"""
    click_text(session, ('去设置', '打开设置'), timeout=timeout,
               reason='主界面引导中未找到去设置/打开设置')
    settings_fields(session, timeout)


def open_maintenance(session, timeout=10):
    from harness import open_maintenance_from_menu
    open_maintenance_from_menu(session.device, timeout=timeout)


def leave_maintenance_to_chat(session, timeout=10):
    session.device.press('back')
    until(lambda: session.device.app_current().get('package') == 'com.jerry.mina'
          and has_text(session.device, (MORE_LABEL,)),
          '维护页返回未回到对话主界面', timeout)
    wait_chat_page(session, timeout)


def save_settings(session, timeout=10):
    click_text(session, SAVE_TEXTS, timeout=timeout, reason='设置页未找到保存按钮')
    until(lambda: on_chat_page(session.device),
          '保存设置后未回到对话页（可能保存失败，检查界面）', timeout)


def save_settings_failed(session, hints, timeout=10):
    """点击保存并断言仍停留设置页且显示固定失败提示。"""
    click_text(session, SAVE_TEXTS, timeout=timeout, reason='设置页未找到保存按钮')
    _find_text_or_reason(session.device, hints, False, timeout,
                         '保存失败时未显示预期提示')
    require(not on_chat_page(session.device), '保存失败后不应离开设置页')
    require(has_text(session.device, SAVE_TEXTS), '保存失败后设置页保存按钮应保持可用')


def chat_input_node(session, timeout=10):
    nodes = until(lambda: editable_nodes(session.device) or None,
                  '对话页未出现消息输入框', timeout)
    require(len(nodes) == 1,
            f'对话页输入框数量不符：期望 1，实际 {len(nodes)}；请检查无障碍树并调整 chat_ui')
    return nodes[0]


def chat_input_text(session):
    return (chat_input_node(session).get('text') or '').strip()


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


def _retry_button(device):
    for node in pkg_nodes(device):
        if (node.get('class') == 'android.widget.Button'
                and any(node.get(attr) in RETRY_TEXTS for attr in ('text', 'content-desc'))):
            return node
    return None


def click_retry(session, timeout=10):
    def target():
        node = _visible_chat_node(session, _retry_button(session.device), require_full=True)
        if node is not None and node.get('enabled') == node.get('clickable') == 'true':
            return node_center(node)
        return None

    session.device.click(*until(target, '最新失败轮次未显示完整可点击的重试按钮', timeout))


def wait_hint(session, labels, reason, timeout=10):
    return _find_chat_text(session, labels, False, timeout, reason)


def wait_notice(session, labels, reason, timeout=10):
    """输入区内的本地提示（如保存失败）不参与消息自动滚动，按普通文本等待。"""
    return _find_text_or_reason(session.device, labels, False, timeout, reason)


def saved_key_shown(session):
    return has_text(session.device, SAVED_KEY_TEXTS, exact=False)


def retry_visible(device):
    return _retry_button(device) is not None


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


def wait_chat_page(session, timeout=10):
    until(lambda: on_chat_page(session.device), '未进入对话主界面', timeout)


def on_chat_page(device):
    """区分对话主界面与设置页：设置页有保存按钮且隐藏顶栏“更多”。"""
    if has_text(device, SAVE_TEXTS) or has_text(device, SAVING_HINTS, exact=False):
        return False
    return has_text(device, (MORE_LABEL,))


def leave_to_background(session, timeout=10):
    """对话根页面按系统返回应退到后台并保留应用状态。"""
    for attempt in range(2):
        session.device.press('back')
        try:
            until(lambda: session.device.app_current().get('package') != 'com.jerry.mina',
                  '对话根页面返回未退出到桌面', 3 if attempt == 0 else timeout)
            return
        except TimeoutError:
            # 第一次返回可能只收起输入法；再按一次。
            continue
    raise RuntimeError('对话根页面返回未退出到桌面')


def return_from_background(session, timeout=15):
    session.adb('shell', 'am', 'start', '-W', '-n', 'com.jerry.mina/.MainActivity')
    wait_chat_page(session, timeout)


def wait_empty(session, timeout=10, *, name='mina'):
    wait_chat_page(session, timeout)
    labels = (f'还没有对话，和{name}说点什么吧',)
    if name == 'mina':
        labels += EMPTY_HINTS
    _find_chat_text(session, labels, False, timeout, '未出现当前角色的空对话提示')


def assert_chat_root(device):
    wait_chat_root(device)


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

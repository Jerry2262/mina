"""Host acceptance: cold start, maintenance, local export, return navigation.

Cold start opens the chat root directly (wordmark + More menu), with no old
home page or demo entry. Maintenance is reached via the More menu; both its
top/bottom "back to chat" actions and system back return to chat. The export
flow writes exactly one new uniquely named file through the system document
picker, shows in-page feedback (no Toast), and verifies its JSON content.
"""

import json
import re
import secrets
import time
import xml.etree.ElementTree as ET

from harness import (MAINTENANCE_LABEL, PKG, assert_chat_root, node_center,
                     assert_touch_target, find_text_node, open_more_menu, close_more_menu,
                     open_maintenance_from_menu, require, ui_texts, until)

ALLOWED_EVENTS = frozenset({
    'start', 'maintenance_open',
    'update_check', 'update_ready', 'update_failed',
    'rust_panic', 'jvm_crash', 'native_crash', 'anr',
})
REPORT_KEYS = frozenset({'version', 'versionCode', 'androidApi', 'events'})
EVENT_KEYS = frozenset({'at', 'code', 'event'})
SAVE_LABELS = frozenset({'save', '保存', '存储', '儲存'})


def wait_picker(session, timeout=10):
    def current():
        package = session.device.app_current().get('package')
        return package if package and package != PKG else None

    return until(current, '导出未打开系统文件选择器', timeout)


def wait_node(find, reason, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        node = find()
        if node is not None:
            return node
        time.sleep(0.15)
    raise TimeoutError(reason)


def picker_nodes(device, package):
    tree = ET.fromstring(device.dump_hierarchy())
    return [node for node in tree.iter('node') if node.get('package') == package]


def save_button(device, package):
    nodes = picker_nodes(device, package)
    for node in nodes:
        if node.get('enabled') == 'false':
            continue
        labels = [(node.get('text') or '').strip().casefold(),
                  (node.get('content-desc') or '').strip().casefold()]
        if any(label in SAVE_LABELS for label in labels):
            return node
    for node in nodes:
        if node.get('enabled') == 'false' or node.get('clickable') != 'true':
            continue
        identifier = (node.get('resource-id') or '').rsplit('/', 1)[-1].casefold()
        if 'save' in identifier and 'saved' not in identifier:
            return node
    return None


def filename_field(device, package):
    fields = [node for node in picker_nodes(device, package)
              if (node.get('class') or '').endswith('EditText')]
    if not fields:
        return None
    if any('mina-diagnostics' in (node.get('text') or '') for node in fields):
        return device(className='android.widget.EditText',
                      textContains='mina-diagnostics', packageName=package)
    if len(fields) == 1:
        return device(className='android.widget.EditText', packageName=package)
    return None


def filename_texts(device, package):
    return [node.get('text') or '' for node in picker_nodes(device, package)
            if (node.get('class') or '').endswith('EditText')]


def locate_export(session, filename):
    for base in ('/sdcard/Download', '/sdcard/Documents', '/storage/emulated/0'):
        listing = session.adb('shell', 'find', base, '-name', filename,
                              timeout=30, check=False)
        for line in reversed(listing.splitlines()):
            path = line.strip()
            if path.endswith('/' + filename):
                return path
    return None


def installed_version(session):
    dump = session.adb('shell', 'dumpsys', 'package', PKG)
    version = re.search(r'\bversionName=([^\s]+)', dump)
    code = re.search(r'\bversionCode=(\d+)', dump)
    require(version and code, '无法读取已安装包的版本信息')
    return version.group(1), int(code.group(1))


def validate_export(export, version, version_code, api, since_ms):
    require(isinstance(export, dict), '导出内容不是 JSON 对象')
    require(set(export) == REPORT_KEYS, f'导出字段不符合本地白名单：{sorted(export)}')
    require(export['version'] == version and export['versionCode'] == version_code,
            '导出版本与已安装包不一致')
    require(export['androidApi'] == api, '导出的 Android API 与设备不一致')
    events = export['events']
    require(isinstance(events, list) and events, '导出事件为空')
    for item in events:
        require(isinstance(item, dict) and set(item) == EVENT_KEYS,
                '导出事件字段不符合白名单')
        require(item['event'] in ALLOWED_EVENTS,
                f'导出含非白名单事件：{item["event"]}')
        require(isinstance(item['at'], int) and not isinstance(item['at'], bool)
                and item['at'] > 0
                and isinstance(item['code'], int) and not isinstance(item['code'], bool)
                and item['code'] > 0, '导出事件字段类型错误')
    recent = [item for item in events if item['at'] >= since_ms]
    names = [item['event'] for item in recent]
    require(names.count('start') >= 2, f'导出未记录两段进程的启动事件：{names}')
    require('maintenance_open' in names, f'导出未记录维护页打开事件：{names}')
    require(all(item['code'] == version_code for item in recent),
            '导出事件版本号与已安装包不一致')


def run_host(session):
    device = session.device

    # 冷启直达对话主界面；根页面返回只切后台，进程不应退出。
    session.launch()
    first = session.pids[-1]
    assert_chat_root(device)
    role = find_text_node(device, ('当前角色：mina，切换角色',))
    assert_touch_target(device, role, '当前角色')
    settings, maintenance = open_more_menu(device)
    labels = ('设置', '个人档案', '角色记忆', '最近请求', '更新与诊断', '清除本机历史…')
    positions = []
    for label in labels:
        item = {labels[0]: settings, MAINTENANCE_LABEL: maintenance}.get(label)
        if item is None:
            item = find_text_node(device, (label,), exact=False)
        assert_touch_target(device, item, label)
        positions.append(node_center(item)[1])
    require(positions == sorted(set(positions)), '更多菜单六项顺序不符')
    close_more_menu(device)
    device.press('back')
    until(lambda: device.app_current().get('package') != PKG, '对话根页面返回未退出')
    session.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
    assert_chat_root(device)
    require(session.adb('shell', 'pidof', '-s', PKG) == first, '对话根页面返回时进程意外退出')

    # 杀进程后冷启：进程必须更换，后续导出仍需看到两段进程的本地记录。
    session.launch()
    require(session.pids[-1] != first, '强停后进程未更换')
    assert_chat_root(device)

    open_maintenance_from_menu(device, timeout=10)
    require(device(text='检查更新').wait(timeout=5), '缺少应用内更新入口')
    require(device(text='导出诊断记录').wait(timeout=5), '缺少诊断导出入口')
    require(device(text='更新与诊断').wait(timeout=5), '缺少维护页标题')
    require(device(text='返回对话').wait(timeout=5), '维护页缺少“返回对话”')
    require(not any('返回首页' in text for text in ui_texts(device)),
            '维护页仍出现旧“返回首页”')

    # 取消路径：系统选择器返回后应回到维护页。
    device(text='导出诊断记录').click(timeout=5)
    wait_picker(session)
    device.press('back')
    require(device(text='更新与诊断').wait(timeout=6), '取消导出后未回到诊断页')
    time.sleep(0.6)
    require(not any(text in ('诊断记录已导出', '导出失败，请重新选择保存位置')
                    for text in ui_texts(device)),
            '取消导出不应显示页面内成功/失败提示')
    require(device(text='导出诊断记录').wait(timeout=3), '取消导出后反馈/按钮状态异常')

    # 保存路径：只写本次唯一命名的新文件，避免覆盖已有数据。
    device(text='导出诊断记录').click(timeout=5)
    picker = wait_picker(session)
    stem = f'mina-diagnostics-smoke-{secrets.token_hex(6)}'
    filename = stem + '.json'
    field = wait_node(lambda: filename_field(device, picker),
                      '系统文件选择器未找到文件名输入框，无法保证只写唯一新文件；导出内容未验证')
    field.set_text(filename)
    # 新名字仍含 mina-diagnostics 前缀；重新抓取界面树验证，避免依赖绑定 selector 的旧状态。
    until(lambda: filename in filename_texts(device, picker),
          '选择器未接受唯一文件名，拒绝保存以避免覆盖', 5)
    button = wait_node(
        lambda: save_button(device, picker),
        '系统文件选择器未识别保存按钮，导出内容未验证（当前仅能确认选择器启动与取消返回；请在专用 AVD 人工确认导出）')
    device.click(*node_center(button))
    until(lambda: device.app_current().get('package') == PKG,
          '保存导出后未回到维护页', 15)
    require(device(text='更新与诊断').wait(timeout=10), '保存导出后未回到诊断页')
    require(device(text='诊断记录已导出').wait(timeout=8),
            '保存导出后未显示页面内“诊断记录已导出”提示')

    path = until(lambda: locate_export(session, filename),
                 '未在设备存储中找到本次导出的唯一文件', 20)
    exported = session.out / 'export.json'
    session.adb('pull', path, str(exported), timeout=30)
    text = exported.read_text()
    try:
        export = json.loads(text)
    except json.JSONDecodeError as error:
        raise RuntimeError(f'导出文件不是合法 JSON：{path}：{error}')
    version, version_code = installed_version(session)
    api = int(session.adb('shell', 'getprop', 'ro.build.version.sdk'))
    validate_export(export, version, version_code, api, session.started_ms - 1000)
    print(f'PASS 宿主：冷启、杀进程重启、维护页、取消导出、本地导出内容（{path}）',
          flush=True)

    # 维护页系统返回→对话主界面；根页面返回→后台，返回后进程保留。
    device.press('back')
    assert_chat_root(device)
    device.press('back')
    until(lambda: device.app_current().get('package') != PKG, '对话根页面返回未退出')
    session.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
    assert_chat_root(device)
    require(session.adb('shell', 'pidof', '-s', PKG) == session.pids[-1],
            '对话根页面返回时进程意外退出')

"""Host acceptance: cold start, maintenance, local export, return navigation.

Everything here must pass on a build without the removable 2048 demo. The
export flow writes exactly one new uniquely named file through the system
document picker and verifies its JSON content; it never overwrites or deletes
existing device data. In host-only mode the home page is also asserted to have
no demo entry, so a package that still contains the demo fails.
"""

import json
import re
import secrets
import time
import xml.etree.ElementTree as ET

from harness import PKG, node_center, require, until

ALLOWED_EVENTS = frozenset({
    'start', 'demo_open', 'demo_save_failed', 'maintenance_open',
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


def require_no_demo_entry(device):
    tree = ET.fromstring(device.dump_hierarchy())
    texts = set()
    for node in tree.iter('node'):
        if node.get('package') != PKG:
            continue
        for attribute in ('text', 'content-desc'):
            value = (node.get(attribute) or '').strip()
            if value:
                texts.add(value)
    found = sorted(text for text in texts if '2048' in text or '演示' in text)
    require(not found,
            f'--host-only 目标包首页仍有演示入口：{"、".join(found)}；'
            '拒绝把带演示的包当作无演示宿主包验收')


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


def run_host(session, host_only):
    device = session.device

    # 冷启，返回桌面后从桌面回到首页：首页返回只切后台，进程不应退出。
    session.launch()
    first = session.pids[-1]
    require(device(text='更新与诊断', packageName=PKG).wait(timeout=5),
            '首页缺少维护入口')
    if host_only:
        require_no_demo_entry(device)
    device.press('back')
    until(lambda: device.app_current().get('package') != PKG, '首页返回未退出')
    session.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
    require(device(text='mina', packageName=PKG).wait(timeout=10), '从桌面返回后未显示首页')
    require(session.adb('shell', 'pidof', '-s', PKG) == first, '首页返回时进程意外退出')

    # 杀进程后冷启：进程必须更换，后续导出仍需看到两段进程的本地记录。
    session.launch()
    require(session.pids[-1] != first, '强停后进程未更换')

    device(text='更新与诊断', packageName=PKG).click(timeout=6)
    require(device(text='检查更新').wait(timeout=5), '缺少应用内更新入口')
    require(device(text='导出诊断记录').wait(timeout=5), '缺少诊断导出入口')

    # 取消路径：系统选择器返回后应回到维护页。
    device(text='导出诊断记录').click(timeout=5)
    wait_picker(session)
    device.press('back')
    require(device(text='更新与诊断').wait(timeout=6), '取消导出后未回到诊断页')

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

    device.press('back')
    require(device(text='mina', packageName=PKG).wait(timeout=6), '维护页返回未回到首页')
    device.press('back')
    until(lambda: device.app_current().get('package') != PKG, '首页返回未退出')
    session.adb('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity')
    require(device(text='mina', packageName=PKG).wait(timeout=10), '从桌面返回后未显示首页')
    require(session.adb('shell', 'pidof', '-s', PKG) == session.pids[-1],
            '首页返回时进程意外退出')

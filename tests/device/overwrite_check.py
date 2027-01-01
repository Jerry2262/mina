"""覆盖验证：已发布 v0.1.6（单角色）→ 新候选（多角色）。

仅用于专用自动化 AVD（需要 adb root 读写发布包私有文件）。脚本从两个 APK 读取版本，
要求新包版本严格递增（版本均从传入的两个 APK 解析，不读取工作树版本元数据；本脚本是
v0.1.6 单角色旧格式 → 多角色新版的升级验证，不提供旧→旧同版本回归），验证同签名覆盖安装
（不卸载、不清数据）保留旧加密单角色配置、旧聊天与未完成/失败轮次、旧 2048 存档与诊断
文件；升级后默认角色 mina 承接旧时间线与旧设置，旧私聊不进入新建角色或角色目录，密钥
不回显但保留“已保存”，旧 2048/诊断保留、无旧首页/演示/旧入口、发布包不含测试 CA，并
记录 manifest allowBackup 与 no_backup 路径的静态备份边界（未执行真实系统备份/恢复）。

旧配置通过 v0.1.6 旧设置页保存（base 只使用 127.0.0.1 不可达 HTTPS 与假 Key）；旧聊天、
失败轮次、2048 存档由 root 按旧格式播种。测试不连接公网模型；新角色的受控操作也只使用
127.0.0.1 不可达地址与假值。这不是对网络请求次数的测量，请求零次不作为结论。

用法：
  uv run --no-project --python 3.12 --with uiautomator2==3.15.4 \
      python tests/device/overwrite_check.py <旧 v0.1.6 APK> <新候选 APK> \
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time
import traceback
import xml.etree.ElementTree as ET

import uiautomator2 as u2

import roles_29
from harness import (MAINTENANCE_LABEL, OLD_HOME_MARKERS, PKG, assert_chat_root,
                     assert_no_demo_entry, find_text_node, node_bounds,
                     node_center, open_more_menu, pkg_nodes, require, sha256,
                     ui_texts, until)
from smoke import apk_version, assert_release_payload, sdk_tool

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
APP_DIR = f'/data/user/0/{PKG}'
OLD_SAVE_PATH = f'{APP_DIR}/files/mina_save_v1.json'
EVENTS_PATH = f'{APP_DIR}/no_backup/events.json'
CHAT_DIR = f'{APP_DIR}/no_backup/chat'
SETTINGS_PATH = f'{CHAT_DIR}/settings.bin'
CONVERSATION_PATH = f'{CHAT_DIR}/conversation.v1.json'
MEMORY_DIR = f'{APP_DIR}/no_backup/memory'
NO_BACKUP_DIR = f'{APP_DIR}/no_backup'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')
LOCK_TIMEOUT = 900

# 只使用回环不可达地址；不配置、不请求任何公网模型。
OLD_BASE = 'https://127.0.0.1:9/v1'
NEW_BASE = 'https://127.0.0.1:10/v1'
OLD_MODEL = 'legacy-model-106'
NEW_MODEL = 'new-model-107'
OLD_ROLE_LABEL = '基础地址'


class Adb:
    def __init__(self, serial):
        self.serial = serial

    def run(self, *args, timeout=120, check=True, input_bytes=None):
        result = subprocess.run(['adb', '-s', self.serial, *args],
                                input=input_bytes, capture_output=True, timeout=timeout)
        if check:
            detail = b'\n'.join(part.strip() for part in (result.stderr, result.stdout)
                                if part and part.strip()).decode('utf-8', errors='replace')
            require(result.returncode == 0, f'adb {args[0]} 失败：{detail}')
        return result

    def text(self, *args, timeout=120, check=True, input_bytes=None):
        return self.run(*args, timeout=timeout, check=check,
                        input_bytes=input_bytes).stdout.decode('utf-8', errors='replace').strip()


def root_file(adb, path):
    result = adb.run('shell', f'test -e {path} && echo exists || echo missing')
    if result.stdout.decode().strip() == 'missing':
        return None
    return adb.run('shell', f'cat {path}').stdout


def root_write(adb, path, data, uid):
    adb.run('shell', f'mkdir -p {os.path.dirname(path)}')
    adb.run('shell', f'cat > {path}', input_bytes=data)
    adb.text('shell', f'chown {uid}:{uid} {path}')
    adb.text('shell', f'chmod 600 {path}')
    require(root_file(adb, path) == data, f'播种文件失败：{path}')


def parse_events(data):
    try:
        value = json.loads(data.decode('utf-8'))
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise RuntimeError('诊断事件文件不是合法 JSON')
    require(isinstance(value, list), '诊断事件文件不是事件数组')
    return value


def version_tuple(version):
    match = re.fullmatch(r'([0-9]+)\.([0-9]+)\.([0-9]+)', version)
    require(match is not None, f'APK 版本名不是 x.y.z：{version}')
    return tuple(int(part) for part in match.groups())


def manifest_allow_backup(apk):
    result = subprocess.run(
        [str(sdk_tool('aapt')), 'dump', 'xmltree', str(apk), 'AndroidManifest.xml'],
        capture_output=True, text=True, timeout=60)
    require(result.returncode == 0, f'无法读取 APK manifest：{apk.name}')
    for line in result.stdout.splitlines():
        if 'android:allowBackup' not in line:
            continue
        match = re.search(r'allowBackup\([^)]*\)=\(type 0x12\)(0x[0-9a-fA-F]+)', line)
        require(match is not None, f'无法解析 allowBackup 属性：{line.strip()}')
        return int(match.group(1), 16) != 0
    raise RuntimeError('manifest 未找到 allowBackup 属性，无法核对备份边界')


class IdentityError(RuntimeError):
    """AVD 身份无法确认；此路径不得再操作、截图或 unroot。"""


def assert_avd(adb, avd):
    name = adb.text('shell', 'getprop', 'ro.boot.qemu.avd_name')
    if name != avd:
        raise IdentityError(f'拒绝操作非指定测试 AVD：{name!r} != {avd!r}')
    serial = adb.text('get-serialno')
    if serial != adb.serial:
        raise IdentityError(f'adb 重连后序列号不一致：{serial!r} != {adb.serial!r}')


def avd_identity_confirmed(adb, avd):
    """只读复核当前连接仍是目标专用 AVD；任何失败都按无法确认处理。"""
    try:
        name = adb.text('shell', 'getprop', 'ro.boot.qemu.avd_name', check=False)
        serial = adb.text('get-serialno', check=False)
        return name == avd and serial == adb.serial
    except Exception:
        return False


def dismiss_system_ui_anr(device):
    hierarchy = device.dump_hierarchy()
    if not any(marker in hierarchy for marker in
               ("System UI isn't responding", 'System UI 无响应', 'System UI 没有响应')):
        return False
    for label in ('Wait', '等待'):
        button = device(text=label, packageName='android')
        if button.exists:
            button.click()
            time.sleep(1)
            return True
    return False


def wait_root(device, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        dismiss_system_ui_anr(device)
        if device(text='更多', packageName=PKG).exists:
            return
        time.sleep(0.5)
    raise TimeoutError('对话主界面未渲染（更多入口缺失）')


def wait_chat_ready(device, timeout=20):
    wait_root(device, timeout)
    assert_chat_root(device, timeout=timeout)


# ---------- v0.1.6 旧设置页（仅用于保存旧加密配置） ----------

def _webview_bounds(device):
    for node in pkg_nodes(device):
        if (node.get('class') or '').endswith('WebView'):
            return node_bounds(node)
    return None


def _old_edits(device):
    return sorted((node for node in pkg_nodes(device)
                   if (node.get('class') or '').endswith('EditText')),
                  key=lambda node: (node_bounds(node)[1], node_bounds(node)[0]))


def _old_field(device, label):
    nodes = pkg_nodes(device)
    for index, node in enumerate(nodes):
        if any((node.get(attr) or '').strip() == label
               for attr in ('text', 'content-desc')):
            for following in nodes[index + 1:]:
                if (following.get('class') or '').endswith('EditText'):
                    return following
    return None


def _in_webview(device, node):
    bounds = node_bounds(node)
    if bounds[2] <= bounds[0] or bounds[3] <= bounds[1]:
        return False
    web = _webview_bounds(device)
    if web is None:
        return True
    cy = (bounds[1] + bounds[3]) // 2
    return web[1] <= cy <= web[3]


def _swipe_settings(device, reveal_lower):
    width, height = device.window_size()
    if reveal_lower:
        device.swipe(width // 2, int(height * .78), width // 2, int(height * .32), duration=.35)
    else:
        device.swipe(width // 2, int(height * .32), width // 2, int(height * .78), duration=.35)
    time.sleep(.35)


def old_scroll_to_field(device, label, max_swipes=12):
    for _ in range(max_swipes + 1):
        node = _old_field(device, label)
        if node is not None:
            if _in_webview(device, node):
                return node
            web = _webview_bounds(device)
            cy = sum(node_bounds(node)[1::2]) // 2
            reveal_lower = web is None or cy >= web[1]
            _swipe_settings(device, reveal_lower)
        else:
            _swipe_settings(device, reveal_lower=True)
    raise RuntimeError(f'旧设置页滚动后未找到字段：{label}')


def old_field_text(device, label):
    node = _old_field(device, label)
    return (node.get('text') or '') if node is not None else ''


def _hide_keyboard(device):
    width, height = device.window_size()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        webviews = [node for node in pkg_nodes(device)
                    if (node.get('class') or '').endswith('WebView')]
        if not webviews or node_bounds(webviews[-1])[3] >= height - max(120, height * 0.1):
            return
        device.press('back')
        time.sleep(.3)
    raise TimeoutError('输入法未收起')


def old_set_field(device, label, value):
    node = old_scroll_to_field(device, label)
    edits = _old_edits(device)
    index = next((i for i, item in enumerate(edits)
                  if item.get('bounds') == node.get('bounds')), None)
    if index is not None:
        try:
            device(className='android.widget.EditText', instance=index).set_text(value)
            time.sleep(.3)
        except Exception:
            pass
    if old_field_text(device, label) != value:
        node = old_scroll_to_field(device, label)
        device.click(*node_center(node))
        time.sleep(.2)
        device.send_keys(value, clear=True)
        time.sleep(.3)
    _hide_keyboard(device)
    require(old_field_text(device, label) == value,
            f'旧设置页字段未接受输入（期望长度 {len(value)}，'
            f'实际长度 {len(old_field_text(device, label))}）：{label}')


def old_open_settings(device):
    settings, _ = open_more_menu(device)
    require(settings.get('enabled') != 'false', '旧设置入口不可用')
    device.click(*node_center(settings))
    until(lambda: _old_field(device, OLD_ROLE_LABEL) is not None,
          '旧设置页未出现基础地址字段', 10)


def old_save_settings(device):
    _hide_keyboard(device)
    node = None
    for _ in range(15):
        candidates = [n for n in pkg_nodes(device)
                      if any((n.get(attr) or '').strip() == '保存'
                             for attr in ('text', 'content-desc'))]
        visible = [n for n in candidates if _in_webview(device, n)]
        if visible:
            node = visible[0]
            break
        _swipe_settings(device, reveal_lower=True)
    require(node is not None, '旧设置页未找到可见的保存按钮')
    device.click(*node_center(node))
    until(lambda: '更多' in ui_texts(device) and '保存' not in ui_texts(device),
          '旧设置保存后未回到对话页', 12)


def configure_old_settings(device, old_key, old_role_prompt):
    """在 v0.1.6 旧设置页保存旧单角色加密配置（不发送模型请求）。"""
    old_open_settings(device)
    old_set_field(device, '基础地址', OLD_BASE)
    old_set_field(device, '模型名', OLD_MODEL)
    old_set_field(device, 'API Key', old_key)
    old_set_field(device, '角色设定', old_role_prompt)
    old_save_settings(device)
    wait_chat_ready(device)


# ---------- 新版本设置页（只读核对旧配置） ----------

def _new_field(device, field_id, max_swipes=12):
    width, height = device.window_size()
    for _ in range(max_swipes + 1):
        for node in pkg_nodes(device):
            if (node.get('resource-id') or '').split('/')[-1] != field_id:
                continue
            x, y = node_center(node)
            if 0 < x < width and height * .08 < y < height * .94:
                return node
        _swipe_settings(device, reveal_lower=True)
    raise RuntimeError(f'设置页未找到可操作字段：{field_id}')


def _new_field_text(device, field_id):
    return (_new_field(device, field_id).get('text') or '')


def all_hierarchy_nodes(device):
    return list(ET.fromstring(device.dump_hierarchy()).iter('node'))


def open_new_settings(device):
    settings, _ = open_more_menu(device)
    require(settings.get('enabled') == 'true', '新版本设置入口不可用')
    device.click(*node_center(settings))
    find_text_node(device, ('设置 · mina',), timeout=10)
    find_text_node(device, ('名称',), timeout=10)


def close_subpage(device):
    device.press('back')
    until(lambda: '更多' in ui_texts(device) and '设置 · mina' not in ui_texts(device),
          '子页面返回未回到对话主界面', 10)
    wait_chat_ready(device)


def verify_default_settings(device, old_key, old_role_prompt):
    """只读打开默认角色设置，核对旧地址/模型/角色设定保留且密钥不回显。"""
    open_new_settings(device)
    require(_new_field_text(device, 'role-settings-name') == 'mina',
            '升级后默认角色名称不是 mina')
    require(_new_field_text(device, 'role-settings-model') == OLD_MODEL,
            '升级后默认角色模型不是旧配置模型')
    # 原生 select 的节点 text 固定为标签“模型服务”；点开下拉读取 CheckedTextView
    # 的选项文本与 checked 状态，核对旧基础地址仍是当前选中项后再关闭下拉。
    service = _new_field(device, 'role-settings-service')
    device.click(*node_center(service))
    try:
        options = until(
            lambda: [node for node in all_hierarchy_nodes(device)
                     if (node.get('class') or '').endswith('CheckedTextView')] or None,
            '模型服务下拉未出现选项',
            8,
        )
        checked = [(node.get('text') or '').strip() for node in options
                   if node.get('checked') == 'true']
        require(checked == [OLD_BASE],
                f'升级后默认角色模型服务未保留旧基础地址：选中项 {checked!r}')
    finally:
        if any((node.get('class') or '').endswith('CheckedTextView')
               for node in all_hierarchy_nodes(device)):
            device.press('back')
            until(lambda: not any(
                (node.get('class') or '').endswith('CheckedTextView')
                for node in all_hierarchy_nodes(device)),
                '模型服务下拉未关闭', 5)
    find_text_node(device, ('设置 · mina',), timeout=5)
    key_text = _new_field_text(device, 'role-settings-api-key')
    require(find_text_node(device, ('已保存',), timeout=5).get('enabled') != 'false',
            '升级后默认角色缺少“已保存”密钥徽标')
    require(key_text in ('', '已保存，留空保持不变', '请输入 API Key', 'API Key',
                         '已保存，留空则保持不变'),
            '升级后 API Key 输入框回显了已保存密钥')
    require(_new_field_text(device, 'settings-role') == old_role_prompt,
            '升级后默认角色设定未保留旧值')
    hierarchy = device.dump_hierarchy()
    require(old_key not in hierarchy, '升级后页面出现旧 API Key 明文')
    close_subpage(device)


def seed_old_conversation(marker_private, marker_reply, marker_failed):
    document = {
        'version': 1,
        'last_attempt_id': 4,
        'messages': [
            {'id': 1, 'role': 'user', 'text': marker_private},
            {'id': 2, 'role': 'assistant', 'text': marker_reply},
            {'id': 3, 'role': 'user', 'text': marker_failed},
        ],
        'turn': {
            'user_message_id': 3,
            'attempt_id': 4,
            'state': 'failed',
            'error': 'network',
        },
    }
    return json.dumps(document, ensure_ascii=False).encode('utf-8')


def parse_conversation(data):
    try:
        document = json.loads(data.decode('utf-8'))
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise RuntimeError('对话文件不是合法 JSON')
    require(document.get('version') == 1, '对话文件版本不是 1')
    messages = document.get('messages')
    require(isinstance(messages, list) and messages, '对话消息为空或格式错误')
    return document


def wait_markers(device, markers, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        texts = ui_texts(device)
        if all(any(marker in text for text in texts) for marker in markers):
            return
        time.sleep(.2)
    raise TimeoutError('对话界面未显示全部旧消息标记')


def wait_retry_visible(device, timeout=15):
    return find_text_node(device, ('重试',), timeout=timeout)


def no_backup_files(adb):
    """枚举 no_backup 全部文件（含 chat/role-*、memory、transfers、events）；失败不当作空。"""
    result = adb.run('shell', f'find {NO_BACKUP_DIR} -type f')
    require(not result.stderr.strip(),
            '枚举 no_backup 私有文件时出现错误，无法确认旧私聊未扩散')
    paths = [line.strip() for line in
             result.stdout.decode('utf-8', errors='replace').splitlines()
             if line.strip()]
    require(CONVERSATION_PATH in paths and SETTINGS_PATH in paths,
            'no_backup 枚举缺少默认角色对话或设置文件，不能据此宣告无泄漏')
    return sorted(set(paths))


def execute(old_apk, new_apk, out, serial, avd):
    started = time.monotonic()
    adb = Adb(serial)
    old_digest = sha256(old_apk)
    new_digest = sha256(new_apk)
    (out / 'apk.sha256').write_text(
        f'{old_digest}  old:{old_apk.name}\n{new_digest}  new:{new_apk.name}\n')
    token = secrets.token_hex(5)
    old_key = f'sk-old-upgrade-{token}'
    new_key = f'sk-new-role-{token}'
    old_role_prompt = f'legacy-role-prompt-{token}'
    new_role_prompt = f'new-role-prompt-{token}'
    marker_private = f'old-private-{token}'
    marker_reply = f'old-reply-{token}'
    marker_failed = f'old-failed-{token}'
    old_markers = (marker_private, marker_reply, marker_failed)
    new_role_name = '新角色'
    status = 'FAIL'
    failure = None
    device = None
    report = {'status': 'FAIL', 'oldApk': str(old_apk), 'newApk': str(new_apk),
              'oldSha256': old_digest, 'newSha256': new_digest,
              'note': '覆盖验证，非公开发布'}
    allow_backup = None
    old_settings_before = None
    was_root = None
    identity_failed = False
    try:
        assert_release_payload(new_apk)
        allow_backup = manifest_allow_backup(new_apk)
        old_version, old_code = apk_version(old_apk)
        new_version, new_code = apk_version(new_apk)
        require(new_code > old_code and version_tuple(new_version) > version_tuple(old_version),
                f'新包版本必须严格高于旧包：{old_version}/{old_code} → '
                f'{new_version}/{new_code}；本脚本不提供旧→旧同版本回归')
        upgrade_kind = 'upgrade'
        require(OLD_BASE.startswith('https://127.0.0.1:') and
                NEW_BASE.startswith('https://127.0.0.1:'),
                '测试只允许使用不可达本地回环地址，不能配置公网模型')
        report.update({
            'oldVersionName': old_version, 'oldVersionCode': old_code,
            'newVersionName': new_version, 'newVersionCode': new_code,
            'upgradeKind': upgrade_kind,
            'testCaAbsent': True,
            'note': '本地覆盖升级验证，非公开发布',
            'modelNetworkBoundary': 'only https://127.0.0.1 loopback base URLs; no public model configured',
            'systemBackupRestoreExecuted': False,
            'backupPolicy': {
                'manifestAllowBackup': allow_backup,
                'chatDirUnderNoBackup': CHAT_DIR.startswith(f'{APP_DIR}/no_backup/'),
                'settingsUnderNoBackup': SETTINGS_PATH.startswith(f'{APP_DIR}/no_backup/'),
                'conversationUnderNoBackup': CONVERSATION_PATH.startswith(f'{APP_DIR}/no_backup/'),
                'eventsUnderNoBackup': EVENTS_PATH.startswith(f'{APP_DIR}/no_backup/'),
                'realSystemBackupRestored': False,
                'note': '聊天/设置/诊断位于 no_backup；真实系统备份与恢复未执行，'
                        '不承诺全应用禁备份；旧 2048 位于 files/，不在本次备份断言内',
            },
        })
        print(f'{serial} 覆盖验证（{old_version}/{old_code} → {new_version}/{new_code}）：'
              f'old={old_digest} new={new_digest} 证据目录：{out}', flush=True)
        assert_avd(adb, avd)
        was_root = adb.text('shell', 'id').startswith('uid=0')
        adb.run('root', timeout=30, check=False)
        time.sleep(2)
        require(adb.text('shell', 'id').startswith('uid=0'),
                '专用自动化 AVD 不允许 adb root，无法读取私有存档；升级保留未验证')
        # adb root 会重启 adbd；重连后再次核对 AVD 身份与序列号再继续。
        assert_avd(adb, avd)
        report['rootIdentityRechecked'] = True
        device = u2.connect(serial)

        # 干净的已发布旧包。
        adb.run('uninstall', PKG, timeout=60, check=False)
        installed = adb.text('install', str(old_apk), timeout=180)
        require('Success' in installed, f'安装旧包 {old_version}/{old_code} 失败')
        adb.text('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity', timeout=60)
        until(lambda: adb.text('shell', 'pidof', '-s', PKG), '旧包未启动', 25)
        old_dump = adb.text('shell', 'dumpsys', 'package', PKG)
        require(f'versionName={old_version}' in old_dump
                and f'versionCode={old_code}' in old_dump,
                f'旧包安装后版本不是 {old_version}/{old_code}')
        old_pm_path = adb.text('shell', 'pm', 'path', PKG).splitlines()[0]
        old_apk_path = old_pm_path.split(':', 1)[1]
        old_installed_hash = adb.text('shell', 'sha256sum', old_apk_path).split()[0]
        require(old_installed_hash == old_digest,
                '旧包安装后 APK 与输入的旧包不是同一份')
        report['oldInstalledBaseApkSha256'] = old_installed_hash
        wait_chat_ready(device)

        # 通过 v0.1.6 旧设置页保存旧单角色加密配置（不触发模型请求）。
        configure_old_settings(device, old_key, old_role_prompt)
        adb.text('shell', 'am', 'force-stop', PKG)
        time.sleep(1)

        # 写入合法旧 2048 存档与旧单角色对话（完成轮 + 失败/未完成轮）。
        uid = adb.text('shell', 'stat', '-c', '%u', APP_DIR)
        require(re.fullmatch(r'\d+', uid), '无法读取应用 uid')
        adb.run('shell', f'mkdir -p {os.path.dirname(OLD_SAVE_PATH)}')
        adb.run('shell', f'cat > {OLD_SAVE_PATH}', input_bytes=OLD_SAVE)
        adb.text('shell', f'chown {uid}:{uid} {OLD_SAVE_PATH}')
        adb.text('shell', 'chmod', '600', OLD_SAVE_PATH)
        save_before = root_file(adb, OLD_SAVE_PATH)
        require(save_before == OLD_SAVE, '播种旧 2048 存档失败')
        old_settings_before = root_file(adb, SETTINGS_PATH)
        require(old_settings_before is not None, '旧设置保存后未生成加密设置文件')
        for plaintext in (old_key, OLD_BASE, OLD_MODEL, old_role_prompt, marker_private):
            require(plaintext.encode('utf-8') not in old_settings_before,
                    '旧设置文件不应包含明文配置或密钥')
        conversation_before = seed_old_conversation(marker_private, marker_reply, marker_failed)
        root_write(adb, CONVERSATION_PATH, conversation_before, uid)
        (out / 'old-settings-before.bin').write_bytes(old_settings_before)
        (out / 'old-conversation-before.json').write_bytes(conversation_before)
        (out / 'old-save-before.json').write_bytes(save_before)
        report['oldSettingsEncrypted'] = True

        # 旧包重启确认播种的旧配置、旧聊天与失败轮次可读且可重试。
        adb.text('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity', timeout=60)
        until(lambda: adb.text('shell', 'pidof', '-s', PKG), '旧包未重新启动', 25)
        wait_chat_ready(device)
        wait_markers(device, old_markers)
        old_retry = wait_retry_visible(device)
        require(old_retry.get('enabled') != 'false', '旧包失败轮次“重试”不可用')
        (out / 'old-conversation.xml').write_text(device.dump_hierarchy())
        device.screenshot(str(out / 'old-conversation.png'))
        adb.text('shell', 'am', 'force-stop', PKG)
        time.sleep(1)

        events_before = root_file(adb, EVENTS_PATH)
        require(events_before is not None, '旧包未生成诊断文件')
        before_events = parse_events(events_before)
        for secret in (old_key, marker_private, marker_reply, marker_failed, old_role_prompt):
            require(secret.encode('utf-8') not in events_before,
                    '诊断文件不应包含密钥或私聊正文')
        (out / 'events-before.json').write_bytes(events_before)

        # 同签名覆盖安装（不卸载、不清数据）。
        installed = adb.text('install', '-r', str(new_apk), timeout=180)
        require('Success' in installed, '同签名覆盖安装新候选失败（检查签名是否同源）')
        require('INSTALL_FAILED' not in installed, '覆盖安装失败')
        assert_avd(adb, avd)

        adb.text('shell', 'am', 'start', '-W', '-n', f'{PKG}/.MainActivity', timeout=60)
        until(lambda: adb.text('shell', 'pidof', '-s', PKG), '新包未启动', 25)
        wait_chat_ready(device)
        find_text_node(device, ('当前角色：mina，切换角色',), timeout=15)
        wait_markers(device, old_markers)
        retry_after = wait_retry_visible(device)
        require(retry_after.get('enabled') != 'false', '升级后旧失败轮次“重试”不可用')
        assert_no_demo_entry(device, '升级后对话主界面')
        stale = sorted(set(OLD_HOME_MARKERS) & ui_texts(device))
        require(not stale, f'升级后仍含旧首页元素：{"、".join(stale)}')
        (out / 'new-default-role.xml').write_text(device.dump_hierarchy())
        device.screenshot(str(out / 'new-default-role.png'))

        save_after = root_file(adb, OLD_SAVE_PATH)
        require(save_after is not None, '覆盖后旧 2048 存档丢失')
        require(save_after == save_before, '覆盖后旧 2048 存档内容变化')
        events_after = root_file(adb, EVENTS_PATH)
        require(events_after is not None, '覆盖后诊断文件被删除')
        after_events = parse_events(events_after)
        require(all(event in after_events for event in before_events),
                '覆盖后诊断文件丢失了旧事件')
        before_starts = sum(1 for event in before_events
                            if event.get('event') == 'start')
        after_starts = sum(1 for event in after_events
                           if event.get('event') == 'start')
        require(after_starts > before_starts,
                f'覆盖后诊断文件未新增进程启动事件：{before_starts} → {after_starts}')
        require(any(event.get('event') == 'start'
                    and event.get('code') == new_code
                    and event not in before_events
                    for event in after_events),
                '覆盖后诊断文件缺少新版本的进程启动事件')
        for secret in (old_key, marker_private, marker_reply, marker_failed, old_role_prompt):
            require(secret.encode('utf-8') not in events_after,
                    '新进程诊断文件不应包含密钥或旧私聊正文')
        (out / 'old-save-after.json').write_bytes(save_after)
        (out / 'events-after.json').write_bytes(events_after)

        # 升级后默认角色承接旧聊天与失败轮次；核对旧配置、密钥不回显。
        verify_default_settings(device, old_key, old_role_prompt)

        # 旧失败轮次可重试：点击后应实际发起一次本地回环尝试并仍显示重试入口。
        conversation_after_upgrade = root_file(adb, CONVERSATION_PATH)
        require(conversation_after_upgrade is not None, '升级后旧对话文件丢失')
        parsed_before_retry = parse_conversation(conversation_after_upgrade)
        before_attempts = parsed_before_retry['last_attempt_id']

        def current_attempts():
            data = root_file(adb, CONVERSATION_PATH)
            require(data is not None, '升级后旧对话文件丢失')
            return parse_conversation(data)['last_attempt_id']

        old_retry = wait_retry_visible(device)
        device.click(*node_center(old_retry))
        until(lambda: current_attempts() == before_attempts + 1,
              '升级后点击旧失败轮次“重试”未发起新尝试', 25)
        wait_markers(device, old_markers)
        wait_retry_visible(device, timeout=25)
        conversation_after_retry = root_file(adb, CONVERSATION_PATH)
        parsed_after_retry = parse_conversation(conversation_after_retry)
        require(parsed_after_retry['last_attempt_id'] == before_attempts + 1,
                '旧失败轮次重试应只新增一次尝试')
        require([m['text'] for m in parsed_after_retry['messages']]
                == [m['text'] for m in parsed_before_retry['messages']],
                '重试旧失败轮次后旧消息被改写')
        (out / 'new-default-role-after-retry.xml').write_text(device.dump_hierarchy())
        report['oldRetryExecuted'] = True

        # 新建第二个角色：只使用 127.0.0.1 不可达地址与假 Key；旧私聊不得进入新角色。
        proxy = type('DeviceSession', (), {'device': device})()
        roles_29.configure(
            proxy,
            name=new_role_name,
            base=NEW_BASE,
            model=NEW_MODEL,
            key=new_key,
            prompt=new_role_prompt,
            stream=False,
            create=True,
        )
        hierarchy_new_role = device.dump_hierarchy()
        for marker in old_markers:
            require(marker not in hierarchy_new_role,
                    '新建角色页面显示/携带了旧单角色私聊内容')
        require(any(new_role_name in text for text in ui_texts(device)),
                '新建角色未成为当前角色')
        (out / 'new-role-empty.xml').write_text(hierarchy_new_role)
        device.screenshot(str(out / 'new-role-empty.png'))

        settings_after = root_file(adb, SETTINGS_PATH)
        require(settings_after is not None, '新建角色后设置文件丢失')
        for secret in (old_key, OLD_BASE, OLD_MODEL, old_role_prompt,
                       new_key, NEW_BASE, NEW_MODEL, new_role_prompt) + old_markers:
            require(secret.encode('utf-8') not in settings_after,
                    '设置文件不应包含明文配置、密钥或私聊内容')
        (out / 'settings-after.bin').write_bytes(settings_after)

        # 旧私聊只能存在于默认角色的根对话文件，不得出现在其他角色目录、记忆或诊断。
        scanned = no_backup_files(adb)
        leaked = []
        for path in scanned:
            if path == CONVERSATION_PATH:
                continue
            data = root_file(adb, path)
            require(data is not None, f'无法读取私有文件用于隐私核对：{path}')
            if any(marker.encode('utf-8') in data for marker in old_markers):
                leaked.append(path)
        require(not leaked, f'旧单角色私聊扩散到其他文件：{"、".join(leaked)}')
        report['privacyScan'] = {
            'method': 'find no_backup -type f（含 chat/role-*、memory、transfers、events）',
            'filesScanned': len(scanned),
            'oldChatOnlyInDefaultConversation': True,
        }
        root_conversation_after = root_file(adb, CONVERSATION_PATH)
        require(root_conversation_after is not None and
                all(marker.encode('utf-8') in root_conversation_after for marker in old_markers),
                '默认角色根对话文件未完整保留旧私聊')

        # 切回默认角色：旧历史仍在，默认角色未被新角色改写。
        roles_29.switch(proxy, 'mina')
        find_text_node(device, ('当前角色：mina，切换角色',), timeout=15)
        wait_markers(device, old_markers)
        wait_retry_visible(device, timeout=15)
        (out / 'back-to-default-role.xml').write_text(device.dump_hierarchy())

        # 再核对一次默认角色设置（v1→v2 写入后旧配置/密钥徽标仍保留且不回显）。
        verify_default_settings(device, old_key, old_role_prompt)

        package_dump = adb.text('shell', 'dumpsys', 'package', PKG)
        require(f'versionName={new_version}' in package_dump,
                f'覆盖后版本名不是 {new_version}')
        require(f'versionCode={new_code}' in package_dump,
                f'覆盖后 versionCode 不是 {new_code}')
        pm_path = adb.text('shell', 'pm', 'path', PKG).splitlines()[0]
        apk_path = pm_path.split(':', 1)[1]
        installed_hash = adb.text('shell', 'sha256sum', apk_path).split()[0]
        require(installed_hash == new_digest, '已安装 APK 与待测新候选不是同一份')

        report.update({
            'status': 'PASS',
            'avd': avd,
            'oldSaveSha256': hashlib.sha256(save_before).hexdigest(),
            'oldSaveUnchanged': True,
            'oldSettingsSha256Before': hashlib.sha256(old_settings_before).hexdigest(),
            'oldSettingsSha256After': hashlib.sha256(settings_after).hexdigest(),
            'settingsEncryptedAfterMigration': True,
            'chatSettingsPresent': True,
            'oldConfigRetained': {
                'defaultRoleName': 'mina',
                'serviceBaseUrlRetained': True,
                'modelRetained': True,
                'rolePromptRetained': True,
                'keySavedBadgeWithoutEcho': True,
            },
            'oldChatRetained': {
                'markers': {'private': True, 'reply': True, 'failed': True},
                'defaultRoleInherited': True,
                'failedTurnRetryAvailable': True,
                'retryExecuted': True,
                'oldMessagesUnchangedAfterRetry': True,
            },
            'oldPrivateChatSpreadToNewRole': False,
            'newRoleEmptyAfterCreate': True,
            'noOldHomeOrDemo': True,
            'installedVersionName': new_version,
            'installedVersionCode': new_code,
            'installedBaseApkSha256': installed_hash,
            'sameSignatureInstallR': True,
            'eventsBefore': [event.get('event') for event in before_events],
            'eventsAfter': [event.get('event') for event in after_events],
            'elapsedSeconds': round(time.monotonic() - started, 1),
        })
        status = 'PASS'
        kind = '升级' if upgrade_kind == 'upgrade' else '同版本覆盖'
        print(f'PASS 覆盖{kind}：旧 {old_version}/{old_code} → 新 {new_version}/{new_code} '
              f'同签名，旧加密配置/旧聊天/旧失败轮次可重试、默认角色承接，新角色无旧私聊，'
              '密钥不回显，旧 2048/诊断保留，测试 CA 未泄漏；'
              f'安装后 APK sha256={installed_hash}', flush=True)
    except Exception as exc:
        failure = exc
        if isinstance(exc, IdentityError):
            identity_failed = True
        (out / 'failure.txt').write_text(traceback.format_exc())
        if device is not None and not identity_failed and avd_identity_confirmed(adb, avd):
            try:
                (out / 'failure.xml').write_text(device.dump_hierarchy())
                device.screenshot(str(out / 'failure.jpg'))
            except Exception:
                pass
        raise
    finally:
        # 只读复核仍是目标 AVD 且当前为 root，并且脚本开始时确认是非 root，才恢复；
        # 身份无法确认、原本已是 root 或无法确认当前状态时绝不 unroot。
        identity_at_cleanup = False
        currently_root = False
        if not identity_failed:
            identity_at_cleanup = avd_identity_confirmed(adb, avd)
            if identity_at_cleanup:
                try:
                    currently_root = adb.text('shell', 'id', check=False).startswith('uid=0')
                except Exception:
                    currently_root = False
        unroot_requested = False
        if not identity_failed and identity_at_cleanup and was_root is False and currently_root:
            adb.run('unroot', timeout=30, check=False)
            unroot_requested = True
        report['identityFailure'] = identity_failed
        report['rootBefore'] = was_root
        report['rootAtCleanup'] = currently_root
        report['identityConfirmedAtCleanup'] = identity_at_cleanup
        # 这里只记录已发出 unroot 请求；adbd 重连后的实际 uid 由外层执行者另核。
        report['unrootRequested'] = unroot_requested
        report['unrootVerification'] = 'outer executor checks adb shell id after adbd reconnects'
        report['error'] = str(failure) if failure is not None else None
        (out / 'report.json').write_text(
            json.dumps(report, ensure_ascii=False, indent=2) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('old_apk', type=Path)
    parser.add_argument('new_apk', type=Path)
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）')
    require(args.old_apk.is_file(), f'旧 APK 不存在：{args.old_apk}')
    require(args.new_apk.is_file(), f'新 APK 不存在：{args.new_apk}')
    configured = os.environ.get('MINA_ARTIFACTS')
    artifacts = Path(configured).expanduser() if configured else DEFAULT_ARTIFACTS
    if not artifacts.is_absolute():
        artifacts = ROOT / artifacts
    artifacts = artifacts.resolve()
    artifacts.mkdir(parents=True, exist_ok=True)
    lock_dir = Path(os.environ.get('ANDROID_AVD_HOME') or artifacts)
    lock_dir.mkdir(parents=True, exist_ok=True)
    with (lock_dir / f'{serial}.lock').open('a') as lock:
        deadline = time.monotonic() + LOCK_TIMEOUT
        while True:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f'等待模拟器锁超时：{lock.name}')
                time.sleep(1)
        out = Path(tempfile.mkdtemp(prefix='overwrite-', dir=artifacts))
        execute(args.old_apk, args.new_apk, out, serial, avd)


if __name__ == '__main__':
    main()

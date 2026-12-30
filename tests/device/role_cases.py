"""#11 角色设定的假服务/边界场景构造器（纯主机代码，不访问真实服务）。

标准取自 `docs/design/issue-11-role-setting.md`：
- 角色裁剪首尾空白；全空白视为清空；最多 2000 个 Unicode 标量；
- 长度错误优先于控制字符错误；仅允许 LF/CR/制表符作为控制字符；
- 有效角色进入请求 `messages` 首位 `{"role":"system","content":...}`，空/全空白省略；
- 角色不进入对话历史/消息 ID/6000 字上下文预算，受 64 KiB 请求体上限兜底；
- 可与 #8 `stream`、#10 `reasoning_effort` 组合；保存不发起请求；
- 目标配置请求矩阵不在设备执行，由实现侧 Rust/Kotlin 测试分层覆盖。
"""

from streaming_cases import json_completion, typical_sse_script

MAX_ROLE_CHARS = 2000
ROLE_LABEL = '角色设定'
ROLE_PLACEHOLDER = '例如：说话温和、简洁的陪伴者。'
ROLE_HELPER = '描述你希望 mina 保持的身份、语气或回答方式；留空则使用默认设置。'
ROLE_COUNT_HINT = '最多 2000 字'
ROLE_TOO_LONG_TEXT = '角色设定最多 2000 字'
ROLE_INVALID_TEXT = '角色设定包含不支持的字符'
ROLE_SAVED_KEY_BADGE = '已保存'

# 角色字段内校验顺序与边界（长度按 Unicode 标量计数；长度优先于控制字符）。
ROLE_VALIDATION_VECTORS = (
    {'name': 'empty', 'input': '', 'expected': 'empty'},
    {'name': 'spaces_tabs_newlines', 'input': ' \t\r\n ', 'expected': 'empty'},
    {'name': 'fullwidth_space', 'input': '\u3000\n', 'expected': 'empty'},
    {'name': 'trim_keep_internal', 'input': '  line1\nline2\tindented  ',
     'expected': 'ok', 'normalized': 'line1\nline2\tindented'},
    {'name': 'exact_2000', 'input': '你' * MAX_ROLE_CHARS,
     'expected': 'ok', 'normalized': '你' * MAX_ROLE_CHARS},
    {'name': 'exact_2000_with_spaces', 'input': '  ' + '你' * MAX_ROLE_CHARS + '  ',
     'expected': 'ok'},
    {'name': 'over_2000_unicode', 'input': '你' * (MAX_ROLE_CHARS + 1),
     'expected': 'role_too_long'},
    {'name': 'over_2000_ascii', 'input': 'a' * (MAX_ROLE_CHARS + 1),
     'expected': 'role_too_long'},
    {'name': 'all_whitespace_over_2000', 'input': ' ' * (MAX_ROLE_CHARS + 1),
     'expected': 'empty'},
    {'name': 'control_nul', 'input': 'a\x00b', 'expected': 'role_invalid'},
    {'name': 'control_bel', 'input': 'a\x07b', 'expected': 'role_invalid'},
    {'name': 'control_esc', 'input': 'a\x1bb', 'expected': 'role_invalid'},
    {'name': 'allowed_lf_cr_tab', 'input': 'line1\r\n\tline2', 'expected': 'ok',
     'normalized': 'line1\r\n\tline2'},
    {'name': 'length_before_control', 'input': 'a' * MAX_ROLE_CHARS + '\x00',
     'expected': 'role_too_long'},
    {'name': 'exact_with_control', 'input': 'a' * (MAX_ROLE_CHARS - 1) + '\x00',
     'expected': 'role_invalid'},
)

ROLE_ERROR_CODES = ('role_too_long', 'role_invalid')

# 请求构造组合：角色（无/空/有效）× #8 stream × #10 effort × 目标/非目标形态。
ROLE_REQUEST_MATRIX = (
    {'name': 'no_role_default', 'role': None, 'stream': False, 'effort': None,
     'system': False},
    {'name': 'empty_role', 'role': '', 'stream': False, 'effort': None,
     'system': False},
    {'name': 'whitespace_role', 'role': ' \n\t ', 'stream': False, 'effort': None,
     'system': False},
    {'name': 'role_trimmed', 'role': '  温和\n  简洁  ', 'stream': False,
     'effort': None, 'system': True, 'normalized': '温和\n  简洁'},
    {'name': 'role_stream', 'role': '角色', 'stream': True, 'effort': None,
     'system': True},
    {'name': 'role_target_high', 'role': '角色', 'stream': False,
     'effort': 'high', 'system': True},
    {'name': 'role_stream_target_max', 'role': '角色', 'stream': True,
     'effort': 'max', 'system': True},
    {'name': 'non_target_role', 'role': '角色', 'stream': False,
     'effort': None, 'system': True},
)

ROLE_CONTEXTS = (
    {'name': 'user_only', 'context': [{'role': 'user', 'content': 'hi'}]},
    {'name': 'user_assistant_user', 'context': [
        {'role': 'user', 'content': 'hi'},
        {'role': 'assistant', 'content': 'yo'},
        {'role': 'user', 'content': 'again'},
    ]},
)


def normalized_role(role):
    if role is None:
        return ''
    return str(role).strip()


def role_messages(context, role):
    """按契约生成 messages：有效角色在首位 system，空/全空白完全省略。"""
    role = normalized_role(role)
    messages = []
    if role:
        messages.append({'role': 'system', 'content': role})
    messages.extend(context)
    return messages


def request_body(model, context, *, role=None, stream=False, effort=None):
    """构造符合 #8/#10/#11 契约的请求体（仅用于离设备假服务客户端/边界断言）。"""
    body = {'model': model, 'messages': role_messages(context, role),
            'stream': stream}
    if effort is not None:
        body['reasoning_effort'] = effort
    return body


def reply_json(model, content, *, reasoning=None, finish_reason='stop'):
    return json_completion(model, content, finish_reason=finish_reason,
                           reasoning_content=reasoning, full_metadata=True)


def reply_sse(model, content, *, reasoning=None, finish_reason='stop'):
    reasoning_parts = (reasoning,) if reasoning else ()
    return typical_sse_script(
        model, (content,), finish_reason=finish_reason, include_done=True,
        include_role=True, include_usage=True, reasoning_parts=reasoning_parts,
        full_metadata=True)


def scenario_summary():
    """#11 场景/预期分类清单。"""
    return [
        {'name': 'role_system_first_and_trimmed', 'expected': 'system first, trimmed'},
        {'name': 'empty_whitespace_role_omits_system', 'expected': 'no system message'},
        {'name': 'role_validation_2000_boundary', 'expected': 'ok'},
        {'name': 'role_too_long', 'expected': 'role_too_long'},
        {'name': 'role_invalid_control', 'expected': 'role_invalid'},
        {'name': 'length_before_control', 'expected': 'role_too_long'},
        {'name': 'role_not_in_history_or_budget', 'expected': 'system generated per request'},
        {'name': 'role_with_stream_and_effort', 'expected': 'combined fields'},
        {'name': 'role_saved_without_request', 'expected': 'no model request'},
        {'name': 'role_source_model_switch_preserved', 'expected': 'role retained'},
        {'name': 'role_manual_retry_current', 'expected': 'retry uses current role'},
        {'name': 'role_old_invalid_config_ignored', 'expected': 'treated empty, key preserved'},
        {'name': 'role_privacy_logs_backup', 'expected': 'role not in logs/diagnostics/backup'},
        {'name': 'role_write_failure_keeps_old_file', 'expected': 'old settings unchanged'},
    ]

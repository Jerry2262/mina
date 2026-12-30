"""#10 思考强度的假服务/边界场景构造器（纯主机代码，不访问真实服务）。

标准取自已批准 `docs/design/issue-10-reasoning-effort.md`：
- 目标判定精确为规范化后的 `https://api.deepseek.com` + `deepseek-flash`；
- 目标且非默认档位才在请求顶层发送 `reasoning_effort`（low/high/max）；
- 默认/非目标/未设置省略字段；400/422 等拒绝只发一条请求，不自动去参/降档；
- 思考内容（reasoning_content）不展示、不保存；与 #8 stream 可组合。

本模块只生成请求/响应/配置向量，不实现产品规则；产品行为由设备验收与
实现分支的主机/JVM 测试分别覆盖。绝不包含真实密钥或真实网络请求。
"""

from streaming_cases import (json_completion, typical_sse_script)

TARGET_BASE_URL = 'https://api.deepseek.com'
TARGET_MODEL = 'deepseek-flash'
EFFORTS = ('low', 'high', 'max')
EFFORT_LABELS = {'default': '默认', 'low': '低', 'high': '高', 'max': '最高'}
TARGET_HELPER = '模型默认档位为高。'
NON_TARGET_HINT = '仅 DeepSeek 官方 Flash 支持此设置。'
CHANGED_HINT = '基础地址或模型名已变化：思考强度已回到默认。'
REJECTION_GUIDE = '如果请求被拒绝，可将思考强度改回默认后手动重试。'

# 设计 §3.3 的目标判定边界；实际规范化由 Rust/Kotlin 实现与主机/JVM 测试覆盖。
TARGET_MATCH_VECTORS = (
    ('https://api.deepseek.com', 'deepseek-flash', True),
    ('https://api.deepseek.com/', 'deepseek-flash', True),
    ('  https://api.deepseek.com  ', '  deepseek-flash  ', True),
    ('https://API.DeepSeek.COM:443/', 'deepseek-flash', True),
    ('https://api.deepseek.com:443', 'deepseek-flash', True),
    ('https://api.deepseek.com/v1', 'deepseek-flash', False),
    ('https://api.deepseek.com/openai', 'deepseek-flash', False),
    ('https://api.deepseek.com:8443', 'deepseek-flash', False),
    ('https://api.deepseek.com', 'deepseek-v4-pro', False),
    ('https://api.deepseek.com', 'deepseek-v4-flash', False),
    ('https://api.deepseek.com', 'DeepSeek-Flash', False),
    ('https://api.deepseek.com', 'deepseek-flash-v2', False),
    ('https://api.example.com', 'deepseek-flash', False),
    ('https://proxy.example/v1', 'deepseek-flash', False),
    ('http://api.deepseek.com', 'deepseek-flash', False),
    ('https://api.deepseek.com./', 'deepseek-flash', False),
    ('https://api.deepseek.com/chat/completions', 'deepseek-flash', False),
)

# 请求矩阵：name, base_url, model, saved effort (None=默认/未设置), stream, expected request field。
REQUEST_MATRIX = (
    {'name': 'target_default_omit', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': None, 'stream': False,
     'expected_reasoning_effort': None},
    {'name': 'target_low', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': 'low', 'stream': False,
     'expected_reasoning_effort': 'low'},
    {'name': 'target_high', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': 'high', 'stream': False,
     'expected_reasoning_effort': 'high'},
    {'name': 'target_max', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': 'max', 'stream': False,
     'expected_reasoning_effort': 'max'},
    {'name': 'target_default_stream', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': None, 'stream': True,
     'expected_reasoning_effort': None},
    {'name': 'target_high_stream', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': 'high', 'stream': True,
     'expected_reasoning_effort': 'high'},
    {'name': 'target_max_stream', 'base_url': TARGET_BASE_URL,
     'model': TARGET_MODEL, 'effort': 'max', 'stream': True,
     'expected_reasoning_effort': 'max'},
    {'name': 'non_target_local_default', 'base_url': 'https://127.0.0.1/v1',
     'model': TARGET_MODEL, 'effort': None, 'stream': False,
     'expected_reasoning_effort': None},
    {'name': 'non_target_model_default', 'base_url': TARGET_BASE_URL,
     'model': 'deepseek-v4-pro', 'effort': None, 'stream': False,
     'expected_reasoning_effort': None},
    {'name': 'non_target_local_stream', 'base_url': 'https://127.0.0.1/v1',
     'model': TARGET_MODEL, 'effort': None, 'stream': True,
     'expected_reasoning_effort': None},
)

REJECTION_STATUSES = (400, 422)
REJECTION_BODY = '{"error":{"message":"fake provider detail"}}'

# 设备侧仅连接 127.0.0.1 本地假服务；目标配置请求矩阵不在设备执行，
# 由实现侧 Rust/Kotlin 测试分层覆盖，设备目标请求单列未覆盖。下列分组供复用/分层引用。
NON_TARGET_MATRIX = tuple(item for item in REQUEST_MATRIX
                          if item['name'].startswith('non_target'))
TARGET_SHAPE_MATRIX = tuple(item for item in REQUEST_MATRIX
                            if item['name'].startswith('target'))


def body_for(model, messages, *, stream=False, effort=None):
    """构造符合 #8/#10 契约的请求体（仅用于离设备假服务客户端）。"""
    body = {'model': model, 'messages': messages, 'stream': stream}
    if effort is not None:
        body['reasoning_effort'] = effort
    return body


def target_sse_script(model, content, *, reasoning=None, stream=True,
                      finish_reason='stop'):
    """目标/非目标均可用的正常 SSE 响应；可带 reasoning_content（必须被忽略）。"""
    reasoning_parts = (reasoning,) if reasoning else ()
    return typical_sse_script(
        model, (content,), finish_reason=finish_reason, include_done=True,
        include_role=True, include_usage=True, reasoning_parts=reasoning_parts,
        full_metadata=True)


def target_json_completion(model, content, *, reasoning=None,
                           finish_reason='stop'):
    return json_completion(model, content, finish_reason=finish_reason,
                           reasoning_content=reasoning, full_metadata=True)


def target_request_cases():
    """给边界自测/验收摘要用的矩阵；不改写实现规则。"""
    return list(REQUEST_MATRIX)


def scenario_summary():
    """验收摘要用的 #10 场景/预期分类清单。"""
    return [
        {'name': 'target_default_omits', 'expected': 'no reasoning_effort'},
        {'name': 'target_explicit_high', 'expected': 'reasoning_effort=high'},
        {'name': 'target_low_max', 'expected': 'low/high/max exact'},
        {'name': 'target_default_stream', 'expected': 'stream true + omit'},
        {'name': 'target_high_stream', 'expected': 'stream true + high'},
        {'name': 'non_target_omits', 'expected': 'no reasoning_effort'},
        {'name': 'switch_away_back_reset_null', 'expected': 'default + explicit null saved'},
        {'name': 'stream_switch_preserved', 'expected': '#8 stream_enabled unchanged'},
        {'name': 'save_no_request', 'expected': 'no model request on settings save'},
        {'name': 'reject_400_422_single_request', 'expected': 'rejected, one request, no auto retry'},
        {'name': 'manual_retry_current_config', 'expected': 'retry uses current saved effort'},
        {'name': 'old_settings_missing_invalid', 'expected': 'treated unset, key preserved'},
        {'name': 'explicit_clear', 'expected': 'null clears saved effort'},
        {'name': 'reasoning_content_not_shown', 'expected': 'ignored and not saved'},
        {'name': 'limits_too_large_no_save', 'expected': 'too_large/timeout, no auto retry'},
        {'name': 'summary_no_key', 'expected': 'no API key in summary/logs'},
    ]

"""#8 流式验收的 SSE/JSON 场景构造器（纯主机代码，可被假服务与设备脚本复用）。

这里只生成“服务端会发出的字节/负载”，不依赖真机、WebView 或实现内部接口。
标准取自已批准 `docs/design/issue-8-streaming-output.md` §5.3/§5.4；场景按设计
覆盖正常完成、截断/过滤/错误优先级、畸形/无终止/断连、200 JSON 兼容与四类限额。
构造器不写入任何真实密钥/域名/模型；模型名由调用方用假服务的随机测试模型传入。
"""

import json

LIMIT_SINGLE_FRAME = 64 * 1024
LIMIT_DATA_EVENTS = 65_600
LIMIT_RAW_SSE_BYTES = 20 * 1024 * 1024
LIMIT_FINAL_CONTENT = 256 * 1024
LIMIT_JSON_BODY = 256 * 1024


def _compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':'))


def sse_data(payload, *, event=None, event_id=None, retry=None,
             crlf=False, multiline=False):
    """生成一个完整 SSE 事件（以空行结束）；dict/list 自动序列化为紧凑 JSON。

    `payload` 为字符串时按原样放入 data（用于 `[DONE]` 或故意构造的畸形/多行 JSON）。
    `multiline=True` 时把字符串按换行拆成多个 `data:` 行，验证实现按规范以换行拼接。
    """
    if isinstance(payload, (dict, list)):
        text = _compact(payload)
    else:
        text = str(payload)
    lines = []
    if event is not None:
        lines.append(f'event: {event}')
    if event_id is not None:
        lines.append(f'id: {event_id}')
    if retry is not None:
        lines.append(f'retry: {retry}')
    if multiline:
        lines.extend(f'data: {part}' for part in text.split('\n'))
    else:
        lines.append(f'data: {text}')
    eol = '\r\n' if crlf else '\n'
    return (eol.join(lines) + eol + eol).encode('utf-8')


def sse_done(*, crlf=False):
    return sse_data('[DONE]', crlf=crlf)


def sse_comment(text='keep-alive', *, crlf=False):
    """注释/keep-alive 行；没有 data 字段，不产生事件。"""
    eol = '\r\n' if crlf else '\n'
    return (f': {text}{eol}{eol}').encode('utf-8')


def completion_chunk(model, *, content=None, role=None, finish_reason=None,
                     reasoning_content=None, refusal=None, usage=None, error=None,
                     delta_extra=None, full_metadata=False, created=1_767_000_000,
                     system_fingerprint='fp_mina_test'):
    """一个 `chat.completion.chunk` 事件负载；字段按设计语义而非实现内部类型命名。"""
    delta = {}
    if role is not None:
        delta['role'] = role
    if content is not None:
        delta['content'] = content
    if reasoning_content is not None:
        delta['reasoning_content'] = reasoning_content
    if refusal is not None:
        delta['refusal'] = refusal
    if delta_extra:
        delta.update(delta_extra)
    chunk = {
        'choices': [{
            'index': 0,
            'delta': delta,
            'finish_reason': finish_reason,
        }],
    }
    if full_metadata:
        chunk.update({
            'id': 'chatcmpl-mina-test',
            'object': 'chat.completion.chunk',
            'created': created,
            'model': model,
            'system_fingerprint': system_fingerprint,
        })
        chunk['choices'][0]['logprobs'] = None
        if usage is not None:
            chunk['usage'] = usage
    elif usage is not None:
        chunk['usage'] = usage
    if error is not None:
        chunk['error'] = error
    return chunk


def json_completion(model, content, *, finish_reason='stop', refusal=None,
                    reasoning_content=None, error=None, extra=None,
                    full_metadata=False, created=1_767_000_000):
    """一个完整 `chat.completion` JSON 响应负载（200 JSON 兼容与非流式共用）。"""
    message = {'role': 'assistant', 'content': content}
    if refusal is not None:
        message['refusal'] = refusal
    if reasoning_content is not None:
        message['reasoning_content'] = reasoning_content
    body = {
        'choices': [{
            'index': 0,
            'message': message,
            'finish_reason': finish_reason,
        }],
    }
    if error is not None:
        body['error'] = error
    if extra:
        body.update(extra)
    if full_metadata:
        body.update({
            'id': 'chatcmpl-mina-test',
            'object': 'chat.completion',
            'created': created,
            'model': model,
        })
    return body


def typical_sse_script(model, content_parts, *, finish_reason='stop',
                       include_done=True, include_role=True, include_usage=True,
                       comments=False, unknown=False, crlf=False,
                       reasoning_parts=(), full_metadata=False,
                       refusal=None, leading_empty_role=True):
    """正常/变体流的典型帧序列：注释/role/reasoning/未知/内容/usage/finish/[DONE]。

    返回 bytes 列表（每项一个完整 SSE 事件）；需要延迟时由调用方转成
    `(delay, chunk)` 脚本。`finish_reason=None` 可构造“只有内容与 EOF”的无终止流。
    """
    chunks = []
    if comments:
        chunks.append(sse_comment('keep-alive'))
    if comments:
        chunks.append(sse_comment('padding', crlf=crlf))
    if include_role:
        role = completion_chunk(model, role='assistant', full_metadata=full_metadata)
        chunks.append(sse_data(role, crlf=crlf))
    if unknown:
        unknown_chunk = completion_chunk(
            model, content='', full_metadata=full_metadata,
            delta_extra={'unknown_future_field': {'nested': True}})
        chunks.append(sse_data(unknown_chunk, event='future.event',
                               event_id='evt-unknown', retry=1000, crlf=crlf))
    for part in reasoning_parts:
        chunk = completion_chunk(model, reasoning_content=part,
                                 full_metadata=full_metadata)
        chunks.append(sse_data(chunk, crlf=crlf))
    for part in content_parts:
        if part is None:
            continue
        chunk = completion_chunk(model, content=part, full_metadata=full_metadata,
                                 refusal=refusal)
        chunks.append(sse_data(chunk, crlf=crlf))
    if include_usage:
        usage = {'prompt_tokens': 7, 'completion_tokens': 11, 'total_tokens': 18}
        usage_chunk = completion_chunk(model, usage=usage,
                                       full_metadata=full_metadata)
        chunks.append(sse_data(usage_chunk, crlf=crlf))
    if finish_reason is not None:
        finish_chunk = completion_chunk(model, finish_reason=finish_reason,
                                        full_metadata=full_metadata)
        chunks.append(sse_data(finish_chunk, crlf=crlf))
    if include_done:
        chunks.append(sse_done(crlf=crlf))
    return chunks


def utf8_cross_chunk_script(model, text='你好，mina 🙂', *, finish_reason='stop'):
    """把含多字节 UTF-8 的事件拆到字符中间的两个字节块，验证增量解码。"""
    chunks = typical_sse_script(
        model, (text,), finish_reason=finish_reason, include_done=True,
        include_usage=False, include_role=False)
    raw = b''.join(chunks)
    encoded = text.encode('utf-8')
    index = raw.index(encoded)
    split_at = index + 1  # 落在第一个多字节字符的内部
    return [raw[:split_at], raw[split_at:]]


def error_then_done_script(model):
    """流内 error 后仍发送 [DONE]；错误必须优先且不得保存/展示正文。"""
    return [
        sse_data(completion_chunk(model, content='filtered-or-error-content')),
        sse_data({'error': {'message': 'secret provider detail'}}),
        sse_done(),
    ]


def error_then_finish_done_script(model):
    return [
        sse_data(completion_chunk(model, content='must-not-save')),
        sse_data({'error': {'message': 'secret provider detail'}}),
        sse_data(completion_chunk(model, finish_reason='stop')),
        sse_done(),
    ]


def finish_reason_variant_script(model, finish_reason, *,
                                 content='visible-unfinished-text', done=True):
    return typical_sse_script(model, (content,), finish_reason=finish_reason,
                              include_done=done, include_role=False,
                              include_usage=False)


def refusal_script(model, *, finish_reason='stop'):
    """delta.refusal 非空；即使随后 finish_reason=stop/[DONE] 也按过滤失败处理。"""
    return typical_sse_script(
        model, ('must-not-be-shown',), finish_reason=finish_reason,
        include_done=True, include_role=False, include_usage=False,
        refusal='blocked')


def no_termination_script(model, content='partial-text'):
    """只有内容、没有 finish_reason 也没有 [DONE]；干净 EOF 前无终止按失败处理。"""
    return typical_sse_script(model, (content,), finish_reason=None,
                              include_done=False, include_role=False,
                              include_usage=False)


def finish_without_done_script(model, content='complete-by-finish'):
    """finish_reason=stop 后干净 EOF（无 [DONE]），允许按正常完成处理。"""
    return typical_sse_script(model, (content,), finish_reason='stop',
                              include_done=False, include_role=False,
                              include_usage=False)


def done_without_finish_script(model, content='complete-by-done'):
    """无 finish_reason，收到 [DONE]；兼容按正常完成处理（内容非空）。"""
    return typical_sse_script(model, (content,), finish_reason=None,
                              include_done=True, include_role=False,
                              include_usage=False)


def long_reasoning_then_short_content_script(model, *, reasoning_chunks=40,
                                             reasoning_char='r', content='ok'):
    """长 reasoning_content 先于短 content，仍在 20 MiB/65,600 事件预算内。

    reasoning 必须被忽略（不显示/不保存/不记日志），但字节仍计入原始流量。
    """
    return typical_sse_script(
        model, (content,), finish_reason='stop', include_done=True,
        include_role=True, include_usage=True,
        reasoning_parts=(reasoning_char * 500,) * reasoning_chunks,
        full_metadata=True)


def single_frame_over_limit_script(model, limit=LIMIT_SINGLE_FRAME):
    """单个 data 事件（含拼接后的载荷）超过 64 KiB；应 too_large，不保存。"""
    return [sse_data(completion_chunk(model, content='a' * (limit + 4096)))]


def too_many_data_events_script(model, count=LIMIT_DATA_EVENTS + 1):
    """events > 65,600；每帧很小，先触发事件数上限而非字节上限。"""
    frame = sse_data(completion_chunk(model, content=''))
    return [frame] * count


def raw_sse_over_limit_script(limit=LIMIT_RAW_SSE_BYTES):
    """累计原始 SSE 字节 > 20 MiB（注释行，单行远小于 64 KiB，无 data 事件）。"""
    line = b':' + b'x' * 1022 + b'\n'  # 1024 字节，低于单行 64 KiB
    count = limit // len(line) + 2
    return [line] * count


def content_over_limit_script(model, limit=LIMIT_FINAL_CONTENT):
    """最终 content > 256 KiB；单事件 < 64 KiB、原始流 < 20 MiB，触发内容上限。"""
    text = 'a' * (limit + 4096)
    step = 16_000
    chunks = [sse_data(completion_chunk(model, content=text[i:i + step]))
              for i in range(0, len(text), step)]
    chunks.append(sse_data(completion_chunk(model, finish_reason='stop')))
    chunks.append(sse_done())
    return chunks


def non_stream_over_limit_payload(model, limit=LIMIT_JSON_BODY):
    """非流式/200 JSON 响应体 > 256 KiB；完整 JSON 预算失败。"""
    return json_completion(model, 'a' * (limit + 4096))


def sse_200_json_stream_script(model, content='json-on-stream-request'):
    """`stream:true` 却收到 200 JSON；由调用方作为 respond_json 返回。"""
    return json_completion(model, content, finish_reason='stop')


def stream_false_sse_response(model, content='sse-when-stream-disabled'):
    """`stream:false` 却返回 SSE；客户端应按 invalid_response 处理且不自动改流式。"""
    return typical_sse_script(model, (content,), finish_reason='stop',
                              include_done=True, include_role=False,
                              include_usage=False)


def scenario_summary():
    """给证据文件用的场景名称/预期分类清单（不含实现内部细节）。"""
    return [
        {'name': 'typical_stream', 'expected': 'saved'},
        {'name': 'utf8_cross_chunk', 'expected': 'saved'},
        {'name': 'comments_usage_unknown_crlf', 'expected': 'saved'},
        {'name': 'long_reasoning_then_short_content', 'expected': 'saved_ignoring_reasoning'},
        {'name': 'finish_stop_eof', 'expected': 'saved'},
        {'name': 'done_without_finish', 'expected': 'saved'},
        {'name': 'no_termination_eof', 'expected': 'network_not_saved'},
        {'name': 'finish_length', 'expected': 'truncated_not_saved'},
        {'name': 'finish_content_filter', 'expected': 'filtered_not_saved_no_partial'},
        {'name': 'refusal', 'expected': 'filtered_not_saved_no_partial'},
        {'name': 'finish_tool_calls', 'expected': 'invalid_response_not_saved'},
        {'name': 'finish_insufficient_system_resource', 'expected': 'server_not_saved'},
        {'name': 'finish_aborted', 'expected': 'server_not_saved'},
        {'name': 'stream_error_then_done', 'expected': 'server_not_saved'},
        {'name': 'json_200_on_stream_request', 'expected': 'same_request_saved_no_retry'},
        {'name': 'strict_400_with_stream_true', 'expected': 'failed_no_retry'},
        {'name': 'sse_on_stream_false', 'expected': 'invalid_response_not_saved'},
        {'name': 'single_frame_over_64k', 'expected': 'too_large_not_saved'},
        {'name': 'data_events_over_65600', 'expected': 'too_large_not_saved'},
        {'name': 'raw_sse_over_20mib', 'expected': 'too_large_not_saved'},
        {'name': 'content_over_256kib', 'expected': 'too_large_not_saved'},
        {'name': 'non_stream_json_over_256kib', 'expected': 'too_large_not_saved'},
    ]

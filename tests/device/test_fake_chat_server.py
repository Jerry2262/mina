"""本地 HTTPS 假服务与 #8 场景构造器的离设备自测。

只在本机 127.0.0.1 上起假服务并用 Python HTTPS 客户端核对字节，不依赖模拟器、
#8 产品实现或真实模型。测试材料取 `MINA_TEST_CHAT`（默认 `.local/test-chat`）；
缺失时跳过并提示运行 `bash tests/device/setup_test_chat.sh`。

运行：
    uv run --no-project --python 3.12 python tests/device/test_fake_chat_server.py
"""

import http.client
import json
import os
import secrets
import ssl
import sys
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from fake_chat_server import FakeChatServer  # noqa: E402
import streaming_cases as sc  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
CHAT_DIR = Path(os.environ.get('MINA_TEST_CHAT', ROOT / '.local/test-chat'))
CERT = CHAT_DIR / 'server.pem'
KEY = CHAT_DIR / 'server.key'


class FakeChatServerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not CERT.is_file() or not KEY.is_file():
            raise unittest.SkipTest(
                f'缺少测试材料 {CERT}；先运行 bash tests/device/setup_test_chat.sh')

    def setUp(self):
        token = secrets.token_hex(6)
        self.key = f'fake-key-{token}'
        self.model = f'fake-model-{token}'
        self.server = FakeChatServer(CERT, KEY, self.key, self.model).start()
        self.addCleanup(self.server.close)
        self.token = token

    # ---- 请求工具 ---------------------------------------------------------
    def request(self, body, *, stream, accept=None, body_extra=None,
                timeout=15, read=True):
        payload = dict(body)
        if body_extra:
            payload.update(body_extra)
        raw = json.dumps(payload, ensure_ascii=False).encode('utf-8')
        headers = {
            'Authorization': f'Bearer {self.key}',
            'Content-Type': 'application/json',
            'Accept': accept if accept is not None else (
                'text/event-stream, application/json' if stream
                else 'application/json'),
        }
        conn = http.client.HTTPSConnection(
            '127.0.0.1', self.server.port,
            context=ssl._create_unverified_context(), timeout=timeout)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', raw, headers)
        response = conn.getresponse()
        result = {
            'status': response.status,
            'contentType': response.getheader('Content-Type'),
            'contentLength': response.getheader('Content-Length'),
        }
        result['body'] = response.read() if read else None
        return result

    def body(self, stream, *, messages=None):
        return {
            'model': self.model,
            'messages': messages or [{'role': 'user', 'content': 'hi'}],
            'stream': stream,
        }

    def send_sse(self, script, *, expect_stream=True, delay=0.0, abort=False):
        self.server.expect(stream=expect_stream)
        self.server.respond_sse_script([(delay, chunk) for chunk in script],
                                       abort=abort)
        return self.request(self.body(expect_stream), stream=expect_stream)

    def assert_clean_request(self, *, stream=True):
        record = self.server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertIs(record.json.get('stream'), stream)
        self.assertNotIn(self.key, json.dumps(self.server.evidence()))
        self.assertEqual(self.server.count(), 1)

    # ---- 请求契约 ---------------------------------------------------------
    def test_legacy_respond_ok_defaults_to_stream_false(self):
        self.server.respond_ok('legacy-reply')
        result = self.request(self.body(False), stream=False)
        self.assertEqual(result['status'], 200)
        self.assertEqual(
            json.loads(result['body'])['choices'][0]['message']['content'],
            'legacy-reply')
        self.assert_clean_request(stream=False)

    def test_accepts_stream_true_with_event_stream_accept(self):
        self.server.expect(stream=True)
        expected = sc.json_completion(self.model, 'json-on-stream')
        self.server.respond_json(expected)
        result = self.request(self.body(True), stream=True)
        self.assertEqual(result['status'], 200)
        self.assertIn('application/json', result['contentType'].lower())
        self.assertEqual(json.loads(result['body']), expected)
        self.assert_clean_request(stream=True)
        self.assertEqual(self.server.requests_since(0)[0].headers.get('Accept'),
                         'text/event-stream, application/json')

    def test_accepts_stream_false_and_records_sse_response(self):
        script = sc.stream_false_sse_response(self.model)
        self.server.expect(stream=False)
        self.server.respond_sse_script([(0, chunk) for chunk in script])
        result = self.request(self.body(False), stream=False)
        self.assertEqual(result['status'], 200)
        self.assertIn('text/event-stream', result['contentType'].lower())
        self.assertEqual(result['body'], b''.join(script))
        self.assertIsNone(result['contentLength'])
        self.assert_clean_request(stream=False)

    def test_rejects_wrong_stream_accept_and_body_fields(self):
        self.server.expect(stream=True)
        self.server.respond_json(sc.json_completion(self.model, 'still-200'))
        # 发送 stream:false 且 Accept=application/json；即使服务仍回 200，
        # 违规也必须被记录供测试断言（协议/回退由产品实现负责，不在这里替它改请求）。
        result = self.request(self.body(False), stream=False)
        self.assertEqual(result['status'], 200)
        record = self.server.wait_for_request_completed(0)
        self.assertIn('stream is not true', record.violations)
        self.assertIn('Accept mismatch', record.violations)

        mark = self.server.mark()
        self.server.respond_json(sc.json_completion(self.model, 'still-200'))
        result = self.request(
            self.body(True), stream=True,
            body_extra={'stream_options': {'include_usage': True},
                        'temperature': 0.1, 'tools': []})
        self.assertEqual(result['status'], 200)
        record = self.server.wait_for_request_completed(mark)
        self.assertTrue(any('body fields' in item for item in record.violations))
        self.assertEqual(self.server.count(), 2)

    def test_rejects_bad_authorization_and_records_no_secret(self):
        self.server.expect(stream=True)
        self.server.respond_json(sc.json_completion(self.model, 'x'))
        payload = json.dumps(self.body(True)).encode('utf-8')
        conn = http.client.HTTPSConnection(
            '127.0.0.1', self.server.port,
            context=ssl._create_unverified_context(), timeout=10)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', payload, {
            'Authorization': 'Bearer wrong-key',
            'Content-Type': 'application/json',
            'Accept': 'text/event-stream, application/json',
        })
        response = conn.getresponse()
        response.read()
        record = self.server.wait_for_request_completed(0)
        self.assertIn('Authorization mismatch', record.violations)
        self.assertNotIn('wrong-key', json.dumps(self.server.evidence()))

    # ---- SSE 字节序列 -----------------------------------------------------
    def test_sse_script_preserves_chunks_order_and_no_content_length(self):
        script = sc.typical_sse_script(
            self.model, ('第一段', '第二段'), finish_reason='stop',
            comments=True, unknown=True, crlf=False, full_metadata=True)
        result = self.send_sse(script)
        self.assertEqual(result['status'], 200)
        self.assertIn('text/event-stream', result['contentType'].lower())
        self.assertIsNone(result['contentLength'])
        self.assertEqual(result['body'], b''.join(script))
        self.assert_clean_request(stream=True)

    def test_sse_crlf_comments_usage_unknown_and_multiline_data(self):
        script = sc.typical_sse_script(
            self.model, ('alpha', 'beta'), finish_reason='stop',
            comments=True, unknown=True, crlf=True, full_metadata=True)
        # 用多行 data（合法 JSON 内换行）验证服务端可发出、实现应拼接后解析。
        pretty = json.dumps(sc.completion_chunk(
            self.model, content='多行\n数据', full_metadata=True),
            ensure_ascii=False, indent=2)
        script.insert(0, sc.sse_data(pretty, multiline=True, crlf=True))
        result = self.send_sse(script)
        self.assertEqual(result['body'], b''.join(script))
        self.assert_clean_request(stream=True)

    def test_utf8_split_inside_multibyte_character(self):
        parts = sc.utf8_cross_chunk_script(self.model)
        self.assertGreater(len(parts), 1)
        with self.assertRaises(UnicodeDecodeError):
            b''.join(parts[:-1]).decode('utf-8')
        result = self.send_sse(parts)
        self.assertEqual(result['body'], b''.join(parts))
        joined = result['body'].decode('utf-8')
        self.assertIn('你好，mina 🙂', joined)
        self.assert_clean_request(stream=True)

    def test_delayed_chunks_arrive_before_final(self):
        script = sc.typical_sse_script(
            self.model, ('first', 'final'), finish_reason='stop',
            include_usage=False, include_role=False)
        first, later = script[0], b''.join(script[1:])
        self.server.expect(stream=True)
        self.server.respond_sse_script([(0.0, first), (0.35, later)])
        payload = json.dumps(self.body(True)).encode('utf-8')
        conn = http.client.HTTPSConnection(
            '127.0.0.1', self.server.port,
            context=ssl._create_unverified_context(), timeout=10)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', payload, {
            'Authorization': f'Bearer {self.key}',
            'Content-Type': 'application/json',
            'Accept': 'text/event-stream, application/json',
        })
        response = conn.getresponse()
        start = time.monotonic()
        head = response.read(len(first))
        first_elapsed = time.monotonic() - start
        rest = response.read()
        total_elapsed = time.monotonic() - start
        self.assertEqual(head, first)
        self.assertLess(first_elapsed, 0.30)
        self.assertEqual(head + rest, b''.join(script))
        self.assertGreaterEqual(total_elapsed, 0.30)
        self.assert_clean_request(stream=True)

    def test_sse_script_event_gate_blocks_until_released(self):
        script = sc.typical_sse_script(
            self.model, ('before-gate', 'after-gate'), finish_reason='stop',
            include_usage=False, include_role=False)
        first, later = script[0], b''.join(script[1:])
        gate = threading.Event()
        self.server.expect(stream=True)
        self.server.respond_sse_script([(0.0, first), (gate, later)])
        payload = json.dumps(self.body(True)).encode('utf-8')
        conn = http.client.HTTPSConnection(
            '127.0.0.1', self.server.port,
            context=ssl._create_unverified_context(), timeout=10)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', payload, {
            'Authorization': f'Bearer {self.key}',
            'Content-Type': 'application/json',
            'Accept': 'text/event-stream, application/json',
        })
        response = conn.getresponse()
        self.assertEqual(response.read(len(first)), first)
        received = {}

        def read_rest():
            received['body'] = response.read()

        worker = threading.Thread(target=read_rest)
        worker.start()
        worker.join(0.4)
        self.assertTrue(worker.is_alive(), '事件未放行时后续分块不应提前到达')
        with self.assertRaises(TimeoutError):
            self.server.wait_for_request_completed(0, timeout=0.1)
        gate.set()
        worker.join(5)
        self.assertFalse(worker.is_alive(), '放行后后续分块未及时到达')
        self.assertEqual(first + received['body'], b''.join(script))
        self.assert_clean_request(stream=True)

    def test_aborted_stream_is_incomplete_not_full(self):
        script = sc.typical_sse_script(
            self.model, ('partial-before-abort',), finish_reason=None,
            include_done=False, include_usage=False, include_role=False)
        self.server.expect(stream=True)
        self.server.respond_sse_script([(0, chunk) for chunk in script], abort=True)
        try:
            result = self.request(self.body(True), stream=True, timeout=10)
            body = result['body']
            self.assertNotIn(b'[DONE]', body)
            self.assertNotIn(b'"finish_reason":"stop"', body)
        except (http.client.HTTPException, OSError, ssl.SSLError):
            pass
        record = self.server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertEqual(self.server.count(), 1)

    # ---- 状态码/延迟/单请求 ----------------------------------------------
    def test_status_error_returns_once_without_auto_second_request(self):
        self.server.expect(stream=True)
        self.server.respond_status(400, '{"error":"stream not supported"}')
        result = self.request(self.body(True), stream=True)
        self.assertEqual(result['status'], 400)
        self.assertEqual(result['body'], b'{"error":"stream not supported"}')
        self.server.wait_for_request_completed(0)
        time.sleep(0.2)
        self.assertEqual(self.server.count(), 1)

    def test_json_delay_and_hold_are_explicit(self):
        self.server.expect(stream=True)
        self.server.respond_json(
            sc.json_completion(self.model, 'delayed-json'), delay=0.25)
        start = time.monotonic()
        result = self.request(self.body(True), stream=True)
        self.assertGreaterEqual(time.monotonic() - start, 0.2)
        self.assertEqual(result['status'], 200)
        self.assertEqual(json.loads(result['body'])['choices'][0]['message']['content'],
                         'delayed-json')

        mark = self.server.mark()
        self.server.hold_next()
        self.server.expect(stream=False)
        self.server.respond_ok('held')
        # hold_next 挂起下一个请求，release 后返回；用于连接/等待超时场景的骨架。
        import threading
        thread_result = {}
        def do_request():
            thread_result['value'] = self.request(
                self.body(False), stream=False, timeout=5)
        worker = threading.Thread(target=do_request)
        worker.start()
        self.server.wait_for_request(mark)
        self.server.release()
        worker.join(5)
        self.assertFalse(worker.is_alive())
        self.assertEqual(thread_result['value']['status'], 200)

    # ---- 场景构造器（不占设备） -------------------------------------------
    def test_scenario_builders_have_designed_shapes(self):
        typical = sc.typical_sse_script(
            self.model, ('hello',), finish_reason='stop', comments=True,
            unknown=True, full_metadata=True)
        joined = b''.join(typical)
        self.assertIn(b'data: [DONE]', joined)
        self.assertIn(b'event: future.event', joined)
        self.assertIn(b': keep-alive', joined)
        self.assertNotIn(self.key.encode(), joined)
        self.assertIn(b'"finish_reason":"stop"', joined)

        self.assertNotIn(b'[DONE]', b''.join(sc.no_termination_script(self.model)))
        self.assertNotIn(b'"finish_reason":"stop"',
                         b''.join(sc.no_termination_script(self.model)))
        self.assertNotIn(b'[DONE]', b''.join(sc.finish_without_done_script(self.model)))
        self.assertIn(b'[DONE]', b''.join(sc.done_without_finish_script(self.model)))

        error_script = b''.join(sc.error_then_done_script(self.model))
        self.assertIn(b'"error"', error_script)
        self.assertIn(b'data: [DONE]', error_script)
        refusal = b''.join(sc.refusal_script(self.model))
        self.assertIn(b'"refusal":"blocked"', refusal)

        long_script = b''.join(sc.long_reasoning_then_short_content_script(
            self.model, reasoning_chunks=5))
        self.assertIn(b'"reasoning_content"', long_script)
        self.assertIn(b'"content":"ok"', long_script)
        self.assertLess(len(long_script), sc.LIMIT_RAW_SSE_BYTES)

    def test_limit_builders_respect_size_and_count(self):
        single = sc.single_frame_over_limit_script(self.model)
        self.assertEqual(len(single), 1)
        payload = single[0].split(b'data: ', 1)[1].rsplit(b'\n\n', 1)[0]
        self.assertGreater(len(payload), sc.LIMIT_SINGLE_FRAME)
        self.assertLess(len(single[0]), 128 * 1024)

        many = sc.too_many_data_events_script(self.model)
        self.assertEqual(len(many), sc.LIMIT_DATA_EVENTS + 1)
        self.assertLess(sum(map(len, many)), sc.LIMIT_RAW_SSE_BYTES)

        raw = sc.raw_sse_over_limit_script()
        self.assertGreater(sum(map(len, raw)), sc.LIMIT_RAW_SSE_BYTES)
        self.assertTrue(all(len(chunk) < sc.LIMIT_SINGLE_FRAME for chunk in raw))
        self.assertTrue(all(not chunk.startswith(b'data:') for chunk in raw))

        content = sc.content_over_limit_script(self.model)
        self.assertLess(sum(map(len, content)), sc.LIMIT_RAW_SSE_BYTES)
        self.assertTrue(all(len(chunk) < sc.LIMIT_SINGLE_FRAME for chunk in content))
        body = b''.join(content)
        self.assertIn(b'"finish_reason":"stop"', body)
        self.assertGreater(len(body), sc.LIMIT_FINAL_CONTENT)

        json_payload = sc.non_stream_over_limit_payload(self.model)
        encoded = json.dumps(json_payload, ensure_ascii=False).encode('utf-8')
        self.assertGreater(len(encoded), sc.LIMIT_JSON_BODY)

    def test_scenario_summary_names_are_unique(self):
        names = [item['name'] for item in sc.scenario_summary()]
        self.assertEqual(len(names), len(set(names)))
        self.assertIn('json_200_on_stream_request', names)


if __name__ == '__main__':
    unittest.main(verbosity=2)

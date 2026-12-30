"""#10 思考强度假服务与场景构造器的离设备自测（只连接 127.0.0.1，不联网）。

测试边界：
- 假服务严格请求体允许可选 reasoning_effort，并区分默认省略与显式 low/high/max；
- 本地回环 HTTPS 使用既有 127.0.0.1 测试证书（`setup_test_chat.sh`），不模拟官方域名、
  不生成目标主机证书、不修改 hosts/系统信任/网络配置；
- 目标配置请求矩阵（默认省略/显式 low/high/max、stream 组合、400/422 单请求、
  重试等）的产品行为由 #10 实现 Rust/JVM 测试覆盖，设备目标请求单列未覆盖；
  本文件仅验证假服务对请求体形状/响应构造的处理，不能替代目标请求实现测试。
- 非目标请求矩阵、reasoning_content 响应构造、400/422 单请求、额外字段拒绝等保留。

运行：
    bash tests/device/setup_test_chat.sh
    MINA_TEST_CHAT="$PWD/.local/test-chat" \
      uv run --no-project --python 3.12 python tests/device/test_reasoning_server.py
"""

import http.client
import json
import os
import secrets
import ssl
import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from fake_chat_server import FakeChatServer  # noqa: E402
import reasoning_cases as rc  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
CHAT_DIR = Path(os.environ.get('MINA_TEST_CHAT', ROOT / '.local/test-chat'))
CERT = CHAT_DIR / 'server.pem'
KEY = CHAT_DIR / 'server.key'
CA = CHAT_DIR / 'ca.pem'


class ReasoningServerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not CERT.is_file() or not KEY.is_file() or not CA.is_file():
            raise unittest.SkipTest(
                f'缺少测试材料 {CERT}；先运行 bash tests/device/setup_test_chat.sh')

    def setUp(self):
        token = secrets.token_hex(6)
        self.key = f'fake-key-{token}'
        self.model = 'deepseek-flash'
        self.messages = [{'role': 'user', 'content': 'hi'}]

    def _server(self, *, expected_model=None, base_path='/v1'):
        server = FakeChatServer(
            CERT, KEY, self.key, expected_model or self.model,
            base_path=base_path).start()
        self.addCleanup(server.close)
        return server

    def _request(self, server, body, *, stream=False, accept=None,
                 extra_headers=None, path='/v1/chat/completions'):
        """使用本地测试 CA 校验 127.0.0.1 测试证书，只连本地回环。"""
        payload = json.dumps(body, ensure_ascii=False).encode('utf-8')
        headers = {
            'Authorization': f'Bearer {self.key}',
            'Content-Type': 'application/json',
            'Accept': accept if accept is not None else (
                'text/event-stream, application/json' if stream else 'application/json'),
        }
        if extra_headers:
            headers.update(extra_headers)
        context = ssl.create_default_context(cafile=str(CA))
        conn = http.client.HTTPSConnection(
            '127.0.0.1', server.port, context=context, timeout=15)
        self.addCleanup(conn.close)
        conn.request('POST', path, payload, headers)
        response = conn.getresponse()
        return {
            'status': response.status,
            'contentType': response.getheader('Content-Type'),
            'body': response.read(),
        }

    def _assert_clean(self, server, *, stream, reasoning, count=1):
        record = server.wait_for_request_completed(count - 1)
        self.assertEqual(record.violations, [])
        self.assertIs(record.json.get('stream'), stream)
        self.assertEqual(record.json.get('reasoning_effort'), reasoning)
        self.assertNotIn(self.key, json.dumps(server.evidence(), ensure_ascii=False))
        self.assertEqual(server.count(), count)

    def _run_matrix(self, cases):
        for case in cases:
            with self.subTest(case=case['name']):
                server = self._server(expected_model=case['model'])
                server.expect(stream=case['stream'],
                              reasoning_effort=case['expected_reasoning_effort'])
                if case['stream']:
                    script = rc.target_sse_script(self.model, f"reply-{case['name']}")
                    server.respond_sse_script([(0, chunk) for chunk in script])
                else:
                    server.respond_json(rc.target_json_completion(
                        self.model, f"reply-{case['name']}"))
                body = rc.body_for(case['model'], self.messages,
                                   stream=case['stream'], effort=case['effort'])
                result = self._request(server, body, stream=case['stream'])
                self.assertEqual(result['status'], 200)
                if case['stream']:
                    self.assertIn(b'data:', result['body'])
                else:
                    self.assertIn(b'choices', result['body'])
                record = server.wait_for_request_completed(0)
                self.assertEqual(record.violations, [])
                self.assertEqual(record.json.get('reasoning_effort'),
                                 case['expected_reasoning_effort'])
                self.assertEqual(server.count(), 1)

    # ---- 请求体契约 -------------------------------------------------------
    def test_default_omission_vs_explicit_high_are_distinguished(self):
        # 仅验证假服务对请求体的严格区分（本地 127.0.0.1，不是目标主机请求）。
        server = self._server()
        server.expect(stream=False, reasoning_effort=None)
        server.respond_json(rc.target_json_completion(self.model, 'default-reply'))
        result = self._request(server, rc.body_for(
            self.model, self.messages, stream=False))
        self.assertEqual(result['status'], 200)
        record = server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertNotIn('reasoning_effort', record.json)
        self.assertFalse(server.evidence()[0]['reasoningEffortPresent'])

        server.expect(stream=False, reasoning_effort='high')
        server.respond_json(rc.target_json_completion(self.model, 'high-reply'))
        result = self._request(server, rc.body_for(
            self.model, self.messages, stream=False, effort='high'))
        self.assertEqual(result['status'], 200)
        record = server.wait_for_request_completed(1)
        self.assertEqual(record.violations, [])
        self.assertEqual(record.json.get('reasoning_effort'), 'high')
        self.assertTrue(server.evidence()[1]['reasoningEffortPresent'])
        self.assertEqual(server.evidence()[1]['reasoningEffort'], 'high')

    def test_non_target_request_matrix_local_fake_server(self):
        self.assertTrue(rc.NON_TARGET_MATRIX)
        self._run_matrix(rc.NON_TARGET_MATRIX)

    def test_target_shape_request_body_contract_local_fake_server(self):
        # 不向官方主机发送；仅验证假服务对目标形态请求体的严格断言，
        # 产品目标请求路由/发送由 Rust/Kotlin 实现测试覆盖，设备目标请求未覆盖。
        self.assertTrue(rc.TARGET_SHAPE_MATRIX)
        self._run_matrix(rc.TARGET_SHAPE_MATRIX)

    def test_rejects_wrong_or_unexpected_reasoning_effort_and_extra_fields(self):
        server = self._server()
        # 期望默认省略，但显式发送 high。
        server.expect(stream=False, reasoning_effort=None)
        server.respond_json(rc.target_json_completion(self.model, 'x'))
        self._request(server, rc.body_for(self.model, self.messages, effort='high'))
        record = server.wait_for_request_completed(0)
        self.assertIn('unexpected reasoning_effort', record.violations)

        # 期望 high，但省略 / 发送 medium / 发送 none / 发送 max。
        for effort in (None, 'medium', 'none', 'max'):
            server.expect(stream=False, reasoning_effort='high')
            server.respond_json(rc.target_json_completion(self.model, 'x'))
            self._request(server, rc.body_for(self.model, self.messages,
                                              effort=effort))
            record = server.wait_for_request_completed(server.count() - 1)
            self.assertTrue(any('reasoning_effort' in item for item in record.violations),
                            (effort, record.violations))

        # 额外字段仍被拒绝（即使 reasoning_effort 合法）。
        server.expect(stream=False, reasoning_effort='high')
        server.respond_json(rc.target_json_completion(self.model, 'x'))
        body = rc.body_for(self.model, self.messages, effort='high')
        body.update({'temperature': 0.1, 'stream_options': {'include_usage': True}})
        self._request(server, body)
        record = server.wait_for_request_completed(server.count() - 1)
        self.assertTrue(any('body fields' in item for item in record.violations))

    def test_non_target_omits_effort_and_invalid_extra_effort_is_rejected(self):
        server = self._server(expected_model='deepseek-v4-pro')
        server.expect(stream=False, reasoning_effort=None)
        server.respond_json(rc.target_json_completion(self.model, 'ok'))
        result = self._request(server, rc.body_for(
            'deepseek-v4-pro', self.messages, stream=False))
        self.assertEqual(result['status'], 200)
        record = server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertNotIn('reasoning_effort', record.json)

        server.expect(stream=False, reasoning_effort=None)
        server.respond_json(rc.target_json_completion(self.model, 'ok'))
        self._request(server, rc.body_for(
            'deepseek-v4-pro', self.messages, stream=False, effort='high'))
        record = server.wait_for_request_completed(1)
        self.assertIn('unexpected reasoning_effort', record.violations)

    def test_rejection_statuses_are_single_request_no_auto_retry(self):
        for status in rc.REJECTION_STATUSES:
            with self.subTest(status=status):
                server = self._server()
                server.expect(stream=True, reasoning_effort='high')
                server.respond_status(status, rc.REJECTION_BODY)
                result = self._request(
                    server, rc.body_for(self.model, self.messages,
                                        stream=True, effort='high'), stream=True)
                self.assertEqual(result['status'], status)
                self.assertEqual(result['body'], rc.REJECTION_BODY.encode())
                record = server.wait_for_request_completed(0)
                self.assertEqual(record.violations, [])
                self.assertEqual(record.json.get('reasoning_effort'), 'high')
                time.sleep(0.2)
                self.assertEqual(server.count(), 1)

    def test_streaming_with_reasoning_effort_and_reasoning_content_response(self):
        server = self._server()
        server.expect(stream=True, reasoning_effort='max')
        script = rc.target_sse_script(
            self.model, 'final-content', reasoning='secret-reasoning-content')
        server.respond_sse_script([(0, chunk) for chunk in script])
        result = self._request(
            server, rc.body_for(self.model, self.messages, stream=True,
                                effort='max'), stream=True)
        self.assertEqual(result['status'], 200)
        self.assertIn('text/event-stream', result['contentType'].lower())
        joined = result['body'].decode('utf-8')
        self.assertIn('secret-reasoning-content', joined)
        self.assertIn('final-content', joined)
        record = server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertEqual(record.json.get('reasoning_effort'), 'max')
        self.assertIs(record.json.get('stream'), True)

    # ---- 场景构造器与契约清单 --------------------------------------------
    def test_scenario_builders_and_matrix_contracts(self):
        target_default = next(item for item in rc.TARGET_SHAPE_MATRIX
                              if item['name'] == 'target_default_omit')
        target_high = next(item for item in rc.TARGET_SHAPE_MATRIX
                           if item['name'] == 'target_high')
        self.assertIsNone(target_default['expected_reasoning_effort'])
        self.assertIsNone(target_default['effort'])
        self.assertEqual(target_high['expected_reasoning_effort'], 'high')
        self.assertEqual(target_high['effort'], 'high')
        self.assertTrue(all(item['expected_reasoning_effort'] is None
                            for item in rc.NON_TARGET_MATRIX))
        self.assertNotIn('medium', rc.EFFORTS)
        self.assertNotIn('none', rc.EFFORTS)
        self.assertEqual(rc.EFFORT_LABELS['default'], '默认')
        self.assertEqual(rc.EFFORT_LABELS['max'], '最高')
        self.assertEqual(rc.TARGET_HELPER, '模型默认档位为高。')
        self.assertEqual(rc.NON_TARGET_HINT, '仅 DeepSeek 官方 Flash 支持此设置。')
        self.assertEqual(rc.CHANGED_HINT, '基础地址或模型名已变化：思考强度已回到默认。')

        # 目标/非目标边界向量：复用设计判定，不在此处执行产品规则。
        by_pair = {(base, model): expected
                   for base, model, expected in rc.TARGET_MATCH_VECTORS}
        self.assertTrue(by_pair[(rc.TARGET_BASE_URL, rc.TARGET_MODEL)])
        self.assertFalse(by_pair[('https://api.deepseek.com/v1', rc.TARGET_MODEL)])
        self.assertFalse(by_pair[(rc.TARGET_BASE_URL, 'deepseek-v4-pro')])

        sse = b''.join(rc.target_sse_script(
            self.model, 'visible', reasoning='hidden-thought'))
        self.assertIn(b'"reasoning_content":"hidden-thought"', sse)
        self.assertIn(b'"content":"visible"', sse)
        payload = rc.target_json_completion(
            self.model, 'visible-json', reasoning='hidden-json-thought')
        self.assertEqual(payload['choices'][0]['message']['content'], 'visible-json')
        self.assertEqual(payload['choices'][0]['message']['reasoning_content'],
                         'hidden-json-thought')

        names = [item['name'] for item in rc.scenario_summary()]
        self.assertEqual(len(names), len(set(names)))
        for needle in ('target_default_omits', 'target_explicit_high',
                       'switch_away_back_reset_null', 'stream_switch_preserved',
                       'reject_400_422_single_request', 'reasoning_content_not_shown'):
            self.assertIn(needle, names)


if __name__ == '__main__':
    unittest.main(verbosity=2)

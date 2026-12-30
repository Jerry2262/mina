"""#11 角色设定的假服务与场景构造器离设备自测（只连接 127.0.0.1，不联网）。

测试边界：
- 假服务严格请求体允许可选首位 `system` 角色；有效角色必须位于 messages 首位且内容
  等于裁剪后的角色文本，空/全空白角色必须省略；禁止缺失、错位、重复或错内容；
- 与 #8 `stream`、#10 `reasoning_effort` 组合时字段严格断言；
- 仅连接本地回环 HTTPS（既有 127.0.0.1 测试证书），不模拟官方域名、不修改 hosts/
  系统信任/网络配置；目标配置请求矩阵不在设备执行，由实现侧 Rust/Kotlin 测试覆盖；
- 角色校验/存储/控制器/请求构造的产品规则由实现测试与设备验收覆盖，本文件只验证
  假服务请求体契约、场景构造器与边界数据。

运行：
    bash tests/device/setup_test_chat.sh
    MINA_TEST_CHAT="$PWD/.local/test-chat" \
      uv run --no-project --python 3.12 python tests/device/test_role_server.py
"""

import http.client
import json
import os
import secrets
import ssl
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from fake_chat_server import FakeChatServer  # noqa: E402
import role_cases as rc  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
CHAT_DIR = Path(os.environ.get('MINA_TEST_CHAT', ROOT / '.local/test-chat'))
CERT = CHAT_DIR / 'server.pem'
KEY = CHAT_DIR / 'server.key'
CA = CHAT_DIR / 'ca.pem'


class RoleServerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not CERT.is_file() or not KEY.is_file() or not CA.is_file():
            raise unittest.SkipTest(
                f'缺少测试材料 {CERT}；先运行 bash tests/device/setup_test_chat.sh')

    def setUp(self):
        token = secrets.token_hex(6)
        self.key = f'fake-key-{token}'
        self.model = 'deepseek-flash'
        self.context = [{'role': 'user', 'content': 'hi'}]

    def _server(self, *, expected_model=None):
        server = FakeChatServer(CERT, KEY, self.key, expected_model or self.model,
                                base_path='/v1').start()
        self.addCleanup(server.close)
        return server

    def _request(self, server, body, *, stream=False, accept=None):
        payload = json.dumps(body, ensure_ascii=False).encode('utf-8')
        headers = {
            'Authorization': f'Bearer {self.key}',
            'Content-Type': 'application/json',
            'Accept': accept if accept is not None else (
                'text/event-stream, application/json' if stream else 'application/json'),
        }
        context = ssl.create_default_context(cafile=str(CA))
        conn = http.client.HTTPSConnection(
            '127.0.0.1', server.port, context=context, timeout=15)
        self.addCleanup(conn.close)
        conn.request('POST', '/v1/chat/completions', payload, headers)
        response = conn.getresponse()
        return {
            'status': response.status,
            'contentType': response.getheader('Content-Type'),
            'body': response.read(),
        }

    def _configure_reply(self, server, *, stream, effort, role_prompt, name):
        server.expect(stream=stream, reasoning_effort=effort,
                      role_prompt=role_prompt)
        if stream:
            server.respond_sse_script([(0, chunk) for chunk in
                                       rc.reply_sse(self.model, f'reply-{name}')])
        else:
            server.respond_json(rc.reply_json(self.model, f'reply-{name}'))

    # ---- 请求体契约 -------------------------------------------------------
    def test_system_first_trimmed_role_and_privacy(self):
        role = f'  私密角色-{secrets.token_hex(4)}\n  第二行  '
        normalized = role.strip()
        server = self._server()
        self._configure_reply(server, stream=False, effort=None,
                              role_prompt=normalized, name='trim')
        body = rc.request_body(self.model, self.context, role=role)
        result = self._request(server, body)
        self.assertEqual(result['status'], 200)
        record = server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        messages = record.json['messages']
        self.assertEqual(messages[0], {'role': 'system', 'content': normalized})
        self.assertEqual(messages[1], {'role': 'user', 'content': 'hi'})
        self.assertEqual([item['role'] for item in messages], ['system', 'user'])
        evidence = json.dumps(server.evidence(), ensure_ascii=False)
        self.assertIn('system', server.evidence()[0]['roles'])
        self.assertTrue(server.evidence()[0]['systemPresent'])
        self.assertTrue(server.evidence()[0]['systemFirst'])
        self.assertNotIn(normalized, evidence)
        self.assertNotIn(role.strip(), evidence)
        self.assertNotIn(self.key, evidence)

    def test_empty_or_whitespace_role_omits_system(self):
        for role in (None, '', ' \n\t\r ', '\u3000\n'):
            with self.subTest(role=repr(role)):
                server = self._server()
                self._configure_reply(server, stream=False, effort=None,
                                      role_prompt=None, name='empty')
                body = rc.request_body(self.model, self.context, role=role)
                result = self._request(server, body)
                self.assertEqual(result['status'], 200)
                record = server.wait_for_request_completed(0)
                self.assertEqual(record.violations, [])
                self.assertEqual([m['role'] for m in record.json['messages']], ['user'])
                self.assertFalse(server.evidence()[0]['systemPresent'])

    def test_role_with_stream_and_effort_combinations(self):
        for case in rc.ROLE_REQUEST_MATRIX:
            with self.subTest(case=case['name']):
                server = self._server()
                expected_role = rc.normalized_role(case['role']) or None
                self._configure_reply(
                    server, stream=case['stream'], effort=case['effort'],
                    role_prompt=expected_role, name=case['name'])
                body = rc.request_body(self.model, self.context,
                                       role=case['role'], stream=case['stream'],
                                       effort=case['effort'])
                result = self._request(server, body, stream=case['stream'])
                self.assertEqual(result['status'], 200)
                if case['stream']:
                    self.assertIn(b'data:', result['body'])
                else:
                    self.assertIn(b'choices', result['body'])
                record = server.wait_for_request_completed(0)
                self.assertEqual(record.violations, [])
                roles = [m['role'] for m in record.json['messages']]
                self.assertEqual(roles[0] == 'system', case['system'])
                if case['system']:
                    self.assertEqual(roles[0], 'system')
                    self.assertEqual(roles[1:], ['user'])
                    self.assertEqual(record.json['messages'][0]['content'],
                                     expected_role)
                else:
                    self.assertEqual(roles, ['user'])
                self.assertEqual(record.json.get('stream'), case['stream'])
                self.assertEqual(record.json.get('reasoning_effort'), case['effort'])
                self.assertEqual(server.count(), 1)

    def test_role_2000_boundary_and_context_budget_fit(self):
        role = '你' * rc.MAX_ROLE_CHARS
        context = [
            {'role': 'user', 'content': 'a' * 2000},
            {'role': 'assistant', 'content': 'b' * 2000},
            {'role': 'user', 'content': 'c' * 2000},
        ]
        server = self._server()
        self._configure_reply(server, stream=False, effort=None,
                              role_prompt=role, name='boundary')
        body = rc.request_body(self.model, context, role=role)
        raw = json.dumps(body, ensure_ascii=False).encode('utf-8')
        self.assertLess(len(raw), 64 * 1024)
        result = self._request(server, body)
        self.assertEqual(result['status'], 200)
        record = server.wait_for_request_completed(0)
        self.assertEqual(record.violations, [])
        self.assertEqual(record.json['messages'][0]['role'], 'system')
        self.assertEqual(len(record.json['messages'][0]['content']), rc.MAX_ROLE_CHARS)
        self.assertEqual(len(record.json['messages']), 4)
        self.assertNotIn(role, json.dumps(server.evidence(), ensure_ascii=False))

    def test_rejects_missing_misplaced_duplicate_or_wrong_system(self):
        role = '角色'
        user = {'role': 'user', 'content': 'hi'}
        assistant = {'role': 'assistant', 'content': 'yo'}
        cases = [
            ('missing', [user]),
            ('not_first', [user, {'role': 'system', 'content': role}]),
            ('wrong_content', [{'role': 'system', 'content': '别的角色'}, user]),
            ('duplicate', [{'role': 'system', 'content': role},
                           {'role': 'system', 'content': role}, user]),
        ]
        for name, messages in cases:
            with self.subTest(case=name):
                server = self._server()
                self._configure_reply(server, stream=False, effort=None,
                                      role_prompt=role, name=name)
                body = rc.request_body(self.model, [], role=None)
                body['messages'] = messages
                self._request(server, body)
                record = server.wait_for_request_completed(0)
                self.assertTrue(record.violations, (name, record.violations))

        # 期望无角色时出现 system 也必须被记录为违规。
        server = self._server()
        self._configure_reply(server, stream=False, effort=None,
                              role_prompt=None, name='unexpected')
        body = rc.request_body(self.model, self.context, role=role)
        self._request(server, body)
        record = server.wait_for_request_completed(0)
        self.assertIn('unexpected system message', record.violations)

    def test_role_validation_vectors_and_matrix_contracts(self):
        vectors = {item['name']: item for item in rc.ROLE_VALIDATION_VECTORS}
        self.assertEqual(vectors['empty']['expected'], 'empty')
        self.assertEqual(vectors['spaces_tabs_newlines']['expected'], 'empty')
        self.assertEqual(vectors['exact_2000']['expected'], 'ok')
        self.assertEqual(len(vectors['exact_2000']['input']), rc.MAX_ROLE_CHARS)
        self.assertEqual(vectors['over_2000_unicode']['expected'], 'role_too_long')
        self.assertEqual(vectors['over_2000_ascii']['expected'], 'role_too_long')
        self.assertEqual(vectors['all_whitespace_over_2000']['expected'], 'empty')
        self.assertEqual(vectors['control_nul']['expected'], 'role_invalid')
        self.assertEqual(vectors['length_before_control']['expected'], 'role_too_long')
        self.assertEqual(vectors['exact_with_control']['expected'], 'role_invalid')
        self.assertEqual(vectors['allowed_lf_cr_tab']['expected'], 'ok')
        self.assertEqual(set(rc.ROLE_ERROR_CODES), {'role_too_long', 'role_invalid'})

        names = [item['name'] for item in rc.scenario_summary()]
        self.assertEqual(len(names), len(set(names)))
        for needle in ('role_system_first_and_trimmed',
                       'empty_whitespace_role_omits_system',
                       'role_too_long', 'role_invalid_control',
                       'role_with_stream_and_effort',
                       'role_old_invalid_config_ignored'):
            self.assertIn(needle, names)

        self.assertEqual(rc.normalized_role('  角色  '), '角色')
        self.assertEqual(rc.role_messages(self.context, ' \n\t '),
                         [{'role': 'user', 'content': 'hi'}])
        self.assertEqual(rc.role_messages(self.context, ' 角色 ')[0],
                         {'role': 'system', 'content': '角色'})
        sse = b''.join(rc.reply_sse(self.model, 'visible', reasoning='hidden'))
        self.assertIn(b'"reasoning_content":"hidden"', sse)
        self.assertIn(b'"content":"visible"', sse)


if __name__ == '__main__':
    unittest.main(verbosity=2)

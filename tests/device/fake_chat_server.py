"""本地 HTTPS 假 OpenAI 兼容服务，供 tests/device/chat.py 在调试包验收中使用。

只绑定本机 127.0.0.1 的一个临时端口，由 adb reverse 暴露为设备上的
127.0.0.1:<同一端口>。每个服务器实例使用自己的随机假 API Key 与测试模型；
记录请求供断言，但绝不把 Authorization、请求正文或响应正文写入日志/证据。
"""

import json
import socket
import ssl
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ENDPOINT_SUFFIX = '/chat/completions'


class RecordedRequest:
    """一次到达假服务的请求；保留原始头/正文只在内存中用于断言。"""

    def __init__(self, method, path, headers, body, json_body, violations):
        self.method = method
        self.path = path
        self.headers = headers
        self.body = body
        self.json = json_body
        self.violations = violations
        self.completed = False

    @property
    def authorization(self):
        return self.headers.get('Authorization')

    @property
    def body_text(self):
        return self.body.decode('utf-8', errors='replace')

    def messages(self):
        if not isinstance(self.json, dict):
            return []
        messages = self.json.get('messages')
        return messages if isinstance(messages, list) else []

    def roles(self):
        return [item.get('role') if isinstance(item, dict) else None
                for item in self.messages()]

    def evidence(self):
        """可写入证据的脱敏摘要：不含密钥、正文、URL 查询或异常文本。"""
        if isinstance(self.json, dict):
            model = self.json.get('model') if isinstance(self.json.get('model'), str) else None
            stream = self.json.get('stream') if isinstance(self.json.get('stream'), bool) else None
        else:
            model = stream = None
        return {
            'method': self.method,
            'pathMatched': 'path != expected endpoint' not in self.violations,
            'model': model,
            'stream': stream,
            'roles': self.roles(),
            'authorizationPresent': self.authorization is not None,
            'violations': list(self.violations),
        }


class FakeChatServer:
    def __init__(self, certfile, keyfile, expected_key, expected_model,
                 base_path='/v1'):
        self.certfile = str(certfile)
        self.keyfile = str(keyfile)
        self._endpoint = base_path.rstrip('/') + ENDPOINT_SUFFIX
        self._expected_key = expected_key
        self._expected_model = expected_model
        self._requests = []
        self._cond = threading.Condition()
        self._status = 200
        self._response_body = b''
        self._response_content = ''
        self._headers = {}
        self._hold_enabled = False
        self._hold_event = None
        self._server = None
        self._thread = None

    # ---- 生命周期 ---------------------------------------------------------
    def start(self):
        outer = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = 'HTTP/1.1'

            def log_message(self, format, *args):  # 不把请求行/头写进日志
                pass

            def do_POST(self):
                outer._handle(self, 'POST')

            def do_GET(self):
                outer._handle(self, 'GET')

            def do_PUT(self):
                outer._handle(self, 'PUT')

            def do_PATCH(self):
                outer._handle(self, 'PATCH')

            def do_DELETE(self):
                outer._handle(self, 'DELETE')

            def do_HEAD(self):
                outer._handle(self, 'HEAD')

        class Server(ThreadingHTTPServer):
            daemon_threads = True
            allow_reuse_address = True
            address_family = socket.AF_INET

        self._server = Server(('127.0.0.1', 0), Handler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.load_cert_chain(self.certfile, self.keyfile)
        self._server.socket = context.wrap_socket(self._server.socket, server_side=True)
        self._thread = threading.Thread(target=self._server.serve_forever,
                                        kwargs={'poll_interval': 0.1},
                                        name='fake-chat-server', daemon=True)
        self._thread.start()
        return self

    @property
    def port(self):
        return self._server.server_address[1]

    def close(self):
        if self._server is None:
            return
        self.release()
        self._server.shutdown()
        self._server.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)
        self._server = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.close()

    # ---- 场景配置 ---------------------------------------------------------
    def expect(self, *, key=None, model=None):
        with self._cond:
            if key is not None:
                self._expected_key = key
            if model is not None:
                self._expected_model = model

    def respond_ok(self, content):
        with self._cond:
            self._status = 200
            self._response_content = content
            self._response_body = b''
            self._headers = {}

    def respond_status(self, code, body='', headers=None):
        with self._cond:
            self._status = code
            self._response_body = body.encode('utf-8')
            self._headers = dict(headers or {})

    def hold_next(self):
        with self._cond:
            self._hold_enabled = True
            self._hold_event = threading.Event()

    def release(self):
        with self._cond:
            self._hold_enabled = False
            event, self._hold_event = self._hold_event, None
        if event is not None:
            event.set()

    # ---- 请求记录 ---------------------------------------------------------
    @property
    def expected_key(self):
        with self._cond:
            return self._expected_key

    @property
    def expected_model(self):
        with self._cond:
            return self._expected_model

    def mark(self):
        with self._cond:
            return len(self._requests)

    def count(self):
        with self._cond:
            return len(self._requests)

    def wait_for_request(self, index, timeout=15):
        with self._cond:
            self._cond.wait_for(lambda: len(self._requests) > index, timeout)
            if len(self._requests) <= index:
                raise TimeoutError(f'等待假服务收到第 {index + 1} 个请求超时')
            return self._requests[index]

    def wait_for_request_completed(self, index, timeout=15):
        with self._cond:
            self._cond.wait_for(
                lambda: len(self._requests) > index and self._requests[index].completed,
                timeout)
            if len(self._requests) <= index or not self._requests[index].completed:
                raise TimeoutError(f'等待假服务完成第 {index + 1} 个请求超时')
            return self._requests[index]

    def requests_since(self, mark):
        with self._cond:
            return list(self._requests[mark:])

    def evidence(self):
        with self._cond:
            return [request.evidence() for request in self._requests]

    # ---- 处理 -------------------------------------------------------------
    def _handle(self, handler, method):
        length_header = handler.headers.get('Content-Length')
        try:
            length = int(length_header or 0)
        except ValueError:
            length = 0
        body = b''
        if method not in ('GET', 'HEAD') and length > 0:
            body = handler.rfile.read(min(length, 1024 * 1024))
        parsed = None
        if body:
            try:
                parsed = json.loads(body.decode('utf-8'))
            except (UnicodeDecodeError, json.JSONDecodeError):
                parsed = None
        with self._cond:
            expected_key = self._expected_key
            expected_model = self._expected_model
            hold_event = self._hold_event if self._hold_enabled else None
            # 挂起只作用于下一个请求；超时后立即重试的新请求不能被一起挂起。
            if hold_event is not None:
                self._hold_enabled = False
            status = self._status
            response_body = self._response_body
            response_content = self._response_content
            extra_headers = dict(self._headers)
        violations = self._validate(method, handler.path, handler.headers, body,
                                    parsed, expected_key, expected_model)
        request = RecordedRequest(method, handler.path, handler.headers, body,
                                  parsed, violations)
        with self._cond:
            self._requests.append(request)
            self._cond.notify_all()

        try:
            if hold_event is not None:
                hold_event.wait(timeout=120)
            try:
                if status == 200:
                    payload = json.dumps({
                        'id': 'chatcmpl-mina-test',
                        'object': 'chat.completion',
                        'model': expected_model,
                        'choices': [{
                            'index': 0,
                            'message': {'role': 'assistant', 'content': response_content},
                            'finish_reason': 'stop',
                        }],
                    }, ensure_ascii=False).encode('utf-8')
                    self._reply(handler, 200, payload, method, extra_headers)
                else:
                    self._reply(handler, status, response_body, method, extra_headers)
            except (ssl.SSLError, OSError):
                # 设备端进程被杀或超时断开时属预期；不记录请求/响应内容。
                pass
        finally:
            with self._cond:
                request.completed = True
                self._cond.notify_all()

    @staticmethod
    def _reply(handler, status, payload, method, extra_headers):
        handler.send_response(status)
        handler.send_header('Content-Type', 'application/json; charset=utf-8')
        handler.send_header('Content-Length', str(len(payload)))
        handler.send_header('Connection', 'close')
        for name, value in extra_headers.items():
            handler.send_header(name, value)
        handler.end_headers()
        if method != 'HEAD':
            handler.wfile.write(payload)

    def _validate(self, method, path, headers, body, parsed, expected_key,
                  expected_model):
        violations = []
        if method != 'POST':
            violations.append('method != POST')
        if path != self._endpoint:
            # 不回显 path，避免异常 URL 把密钥带进错误消息。
            violations.append('path != expected endpoint')
        auth = headers.get_all('Authorization') or []
        if len(auth) != 1:
            violations.append(f'Authorization header count {len(auth)}')
        elif auth[0] != f'Bearer {expected_key}':
            violations.append('Authorization mismatch')
        if 'application/json' not in (headers.get('Content-Type') or '').casefold():
            violations.append('Content-Type not application/json')
        if 'application/json' not in (headers.get('Accept') or '').casefold():
            violations.append('Accept not application/json')
        if headers.get('Cookie'):
            violations.append('Cookie header present')
        text = body.decode('utf-8', errors='replace')
        if expected_key in text or expected_key in path:
            violations.append('API key in URL or body')
        if not isinstance(parsed, dict):
            violations.append('body is not a JSON object')
            return violations
        if set(parsed) != {'model', 'messages', 'stream'}:
            violations.append(f'body fields {sorted(parsed)}')
        if parsed.get('model') != expected_model:
            violations.append('model mismatch')
        if parsed.get('stream') is not False:
            violations.append('stream is not false')
        messages = parsed.get('messages')
        if not isinstance(messages, list) or not messages:
            violations.append('messages missing or empty')
            return violations
        for index, message in enumerate(messages):
            if not isinstance(message, dict):
                violations.append(f'message {index} is not an object')
                continue
            if set(message) != {'role', 'content'}:
                violations.append(f'message {index} fields {sorted(message)}')
            if message.get('role') not in ('user', 'assistant'):
                violations.append(f'message {index} role invalid')
            content = message.get('content')
            if not isinstance(content, str) or not content:
                violations.append(f'message {index} content invalid')
        return violations

from contextlib import closing
import http.client
import json
from pathlib import Path
import secrets
import tempfile
import threading
import unittest

from receiver import EVENTS, MAX_BYTES, MAX_EVENTS, make_server


class ReportsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name) / 'reports'
        self.token = secrets.token_urlsafe(32)
        self.server = make_server(self.directory, self.token, port=0, keep=2)
        self.addCleanup(self.server.server_close)
        threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(self.server.shutdown)
        self.event = {'at': 1798450000000, 'code': 100, 'event': 'start'}
        self.report = {'version': '0.1.0', 'versionCode': 100, 'androidApi': 34,
                       'events': [self.event]}

    def post(self, data, *, path='/reports', token=None, content_type='application/json'):
        headers = {'Content-Type': content_type}
        if token != '':
            headers['Authorization'] = 'Bearer ' + (token or self.token)
        body = data if isinstance(data, bytes) else json.dumps(data).encode()
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=2)) as client:
            client.request('POST', path, body, headers)
            response = client.getresponse()
            return response.status, response.read()

    def test_send_and_read_by_id(self):
        status, body = self.post(self.report)
        self.assertEqual(status, 201)
        report_id = json.loads(body)['id']
        self.assertRegex(report_id, r'^[0-9a-f]{24}$')
        saved = self.directory / f'{report_id}.json'
        self.assertEqual(json.loads(saved.read_text()), self.report)
        self.assertEqual(saved.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.directory.stat().st_mode & 0o777, 0o700)
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=2)) as client:
            client.request('GET', f'/reports/{report_id}')
            self.assertGreaterEqual(client.getresponse().status, 400)

    def test_auth_size_path_and_payload_boundaries(self):
        for token in ('', 'invalid'):
            self.assertEqual(self.post(self.report, token=token)[0], 401)
        self.assertEqual(self.post(self.report, path='/')[0], 404)
        self.assertEqual(self.post(self.report, content_type='text/plain')[0], 415)
        self.assertEqual(self.post(b'x' * (MAX_BYTES + 1))[0], 413)
        for item in (b'{', b'\xff', b'[' * 2000, [], {'note': 'private'},
                     dict(self.report, versionCode=True), dict(self.report, androidApi=-1),
                     dict(self.report, version='token'), dict(self.report, events=[]),
                     dict(self.report, events=[self.event] * (MAX_EVENTS + 1)),
                     dict(self.report, events=[dict(self.event, event='private')]),
                     dict(self.report, events=[dict(self.event, body='private')])):
            with self.subTest(item=str(item)[:64]):
                self.assertEqual(self.post(item)[0], 400)
        self.assertEqual(list(self.directory.iterdir()), [])

    def test_only_receiver_reports_rotate(self):
        other = self.directory / 'unrelated.json'
        other.touch()
        ids = [json.loads(self.post(self.report)[1])['id'] for _ in range(3)]
        self.assertEqual({p.stem for p in self.directory.iterdir()}, {'unrelated', *ids[1:]})

    def test_full_android_snapshot_fits_limit(self):
        names = sorted(EVENTS)
        events = [dict(self.event, event=names[i % len(names)]) for i in range(MAX_EVENTS)]
        payload = json.dumps(dict(self.report, events=events), indent=2).encode()
        self.assertLessEqual(len(payload), MAX_BYTES)
        self.assertEqual(self.post(payload, content_type='application/json; charset=utf-8')[0], 201)

    def test_refuses_unsafe_storage_or_token(self):
        with self.assertRaises(ValueError):
            make_server(self.directory, 'easy', port=0)
        self.directory.chmod(0o755)
        with self.assertRaises(ValueError):
            make_server(self.directory, self.token, port=0)


if __name__ == '__main__':
    unittest.main()

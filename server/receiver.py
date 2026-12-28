"""Mina's write-only diagnostic inbox. Run behind an HTTPS reverse proxy."""

import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import secrets


MAX_BYTES = 16 * 1024
MAX_EVENTS = 64
EVENTS = {
    'start', 'game_open', 'save_failed', 'maintenance_open',
    'update_check', 'update_ready', 'update_failed',
    'rust_panic', 'jvm_crash', 'native_crash', 'anr',
}


def positive(value, limit=2_100_000_000):
    return type(value) is int and 0 < value <= limit


def valid(report):
    if not isinstance(report, dict) or report.keys() != {'version', 'versionCode', 'androidApi', 'events'}:
        return False
    version = report['version']
    if not isinstance(version, str) or not re.fullmatch(r'[0-9]{1,6}(\.[0-9]{1,2}){2}', version):
        return False
    if not positive(report['versionCode']) or not positive(report['androidApi'], 999):
        return False
    events = report['events']
    return isinstance(events, list) and 0 < len(events) <= MAX_EVENTS and all(
        isinstance(item, dict) and item.keys() == {'at', 'code', 'event'}
        and positive(item['at'], 2**63 - 1) and positive(item['code'])
        and isinstance(item['event'], str) and item['event'] in EVENTS
        for item in events
    )


def store(directory, report, keep):
    # Requests are handled serially. Only rotate files created by this inbox.
    saved = [p for p in directory.iterdir() if re.fullmatch('[a-f0-9]{24}\\.json', p.name)]
    report_id = secrets.token_hex(12)
    path = directory / f'{report_id}.json'
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w', encoding='utf-8') as out:
        json.dump(report, out, separators=(',', ':'))
    for old in sorted(saved, key=lambda p: p.stat().st_mtime_ns, reverse=True)[keep - 1:]:
        old.unlink()
    return report_id


class Inbox(BaseHTTPRequestHandler):
    def log_message(self, *args):
        # Never log request lines or headers: they can contain secrets.
        pass

    def reply(self, status, body=None):
        content = json.dumps(body).encode() if body else b''
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Cache-Control', 'no-store')
        self.send_header('Content-Length', str(len(content)))
        self.end_headers()
        self.wfile.write(content)

    def do_POST(self):
        if self.path != '/reports':
            return self.reply(404)
        auth = self.headers.get_all('Authorization', [])
        if len(auth) != 1 or not secrets.compare_digest(auth[0].encode(), self.server.auth):
            return self.reply(401)
        if self.headers.get_content_type() != 'application/json':
            return self.reply(415)
        lengths = self.headers.get_all('Content-Length', [])
        if 'Transfer-Encoding' in self.headers or len(lengths) != 1 or not re.fullmatch('[0-9]{1,10}', lengths[0]):
            return self.reply(400)
        length = int(lengths[0])
        if length > MAX_BYTES:
            return self.reply(413)
        try:
            data = self.rfile.read(length)
            report = json.loads(data.decode('utf-8'))
            if len(data) != length or not valid(report):
                return self.reply(400)
        except (ValueError, RecursionError):
            return self.reply(400)
        try:
            report_id = store(self.server.directory, report, self.server.keep)
        except OSError:
            return self.reply(503)
        self.reply(201, {'id': report_id})


class LocalServer(HTTPServer):
    def get_request(self):
        conn, address = super().get_request()
        conn.settimeout(10)
        return conn, address


def make_server(directory, token, port=8765, keep=100):
    if not re.fullmatch('[A-Za-z0-9_-]{32,128}', token):
        raise ValueError('Set MINA_REPORT_TOKEN to a random 32–128 character URL-safe token')
    if keep <= 0:
        raise ValueError('Retention must be positive')
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    if directory.is_symlink() or directory.stat().st_mode & 0o077 or directory.stat().st_uid != os.getuid():
        raise ValueError('Use a dedicated private directory owned by the service user (0700)')
    server = LocalServer(('127.0.0.1', port), Inbox)
    server.auth = f'Bearer {token}'.encode()
    server.directory = directory
    server.keep = keep
    return server


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, required=True)
    parser.add_argument('--port', type=int, default=8765)
    args = parser.parse_args()
    with make_server(args.directory, os.environ.get('MINA_REPORT_TOKEN', ''), args.port) as server:
        print(f'Mina inbox: 127.0.0.1:{server.server_port}/reports', flush=True)
        server.serve_forever()

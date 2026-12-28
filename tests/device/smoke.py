"""Exercise a frozen APK on Mina's dedicated test AVD.

Default run = host acceptance + removable 2048 demo. `--host-only` is an
independent acceptance for a host-only build and asserts the demo entry is
absent. Neither mode counts a skipped demo as a pass.
"""

import argparse
import fcntl
import os
from pathlib import Path
import re
import sys
import tempfile
import time
import traceback

from harness import Session, require, sha256
from host import run_host

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
LOCK_TIMEOUT = 900


def smoke(apk, out, host_only, serial, avd):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    mode = 'host-only' if host_only else 'full'
    print(f'{serial} mode={mode} APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    status = 'FAIL'
    failure = None
    demo = 'not-run'
    try:
        session.prepare()
        run_host(session, host_only)
        if host_only:
            demo = 'absent-verified'
            print('MODE host-only：首页已加载、维护入口可用，且已断言无演示入口'
                  '（无「2048」/「演示」）；本次仅验收宿主，不验收 2048 演示',
                  flush=True)
        else:
            try:
                from demo_2048 import run_demo  # 延迟导入：宿主模式不依赖演示模块
                run_demo(session)
            except Exception:
                demo = 'failed'
                raise
            demo = 'verified'
        session.collect_logs()
        session.verify_clean()
        status = 'PASS'
    except Exception as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
        if not (out / 'process.log').exists():
            try:
                session.collect_logs()
            except Exception as error:
                print(f'WARN 收集进程日志失败：{error}', file=sys.stderr)
        session.write_summary(status, failure, host_only, demo)
    if host_only:
        print(f'PASS {digest} 宿主验收（mode=host-only，目标包已断言无演示入口；'
              f'未验收 2048 演示）耗时 {time.monotonic() - started:.1f}s', flush=True)
    else:
        print(f'PASS {digest} 设备验收（mode=full，宿主+演示）'
              f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--host-only', action='store_true',
                        help='只验收无演示宿主包并断言首页无演示入口；'
                        '默认全测要求并验证 2048 演示')
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）；'
            f'自动化验收目标不能是 {avd}/{serial}')
    require(args.apk.is_file(), f'APK 不存在：{args.apk}')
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
        out = Path(tempfile.mkdtemp(prefix='smoke-', dir=artifacts))
        smoke(args.apk, out, args.host_only, serial, avd)


if __name__ == '__main__':
    main()

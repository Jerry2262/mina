"""Demo 2048 device actions and state assertions.

Only imported lazily by the full acceptance run, so host-only runs do not
depend on this file or on a build that contains the demo.
"""

import re
import xml.etree.ElementTree as ET

from harness import PKG, require, until

BOARD = '棋盘（0 为空）：'


def board(device):
    tree = ET.fromstring(device.dump_hierarchy())
    items = {n.get('text') or n.get('content-desc'): n.get('bounds')
             for n in tree.iter('node') if n.get('package') == PKG}
    label = next((s for s in items if s and s.startswith(BOARD)), None)
    if not label:
        return None
    values = tuple(map(int, re.findall(r'\d+', label.removeprefix(BOARD))))
    scores = [next((int(s.split('：')[1]) for s in items if s and s.startswith(key)), None)
              for key in ('分数：', '最高分：')]
    if len(values) != 16 or None in scores:
        return None
    bounds = tuple(map(int, re.findall(r'\d+', items[label])))
    return (values, *scores), bounds


def open_demo(device):
    card = device(text='2048', packageName=PKG)
    require(card.wait(timeout=5),
            '首页缺少 2048 演示入口；若本次构建已移除演示，请显式使用 --host-only 仅验收宿主')
    card.click(timeout=5)
    return until(lambda: board(device), '未进入棋盘')


def enter_demo(session):
    session.launch()
    return open_demo(session.device)


def play(device, state, bounds):
    # 从实际控件边界计算手势；是否应移动只看空隙和相邻值，不模拟随机生成。
    x0, y0, x1, y1 = bounds
    x, y = (x0 + x1) // 2, (y0 + y1) // 2
    r = min(x1 - x0, y1 - y0) // 4
    if device(textStartsWith='游戏结束').exists:
        device(text='重新开始').click()
        state, _ = until(lambda: (b := board(device)) and b[0][1] == 0 and b, '无法重开')
    moved = 0
    for dx, dy in [(-1, 0), (0, -1), (1, 0), (0, 1)]:
        cells, score, best = state
        changes = any(v and 0 <= i % 4 + dx < 4 and 0 <= i // 4 + dy < 4 and
                      cells[i + dx + 4 * dy] in (0, v) for i, v in enumerate(cells))
        device.swipe(x - dx * r, y - dy * r, x + dx * r, y + dy * r, 0.25)
        if changes:
            fresh, _ = until(lambda: (b := board(device)) and b[0][0] != cells and b,
                             '有效滑动后棋盘未更新', 6)
            require(sum(fresh[0]) - sum(cells) in (2, 4), '滑动后新块数值错误')
            require(fresh[1] >= score and fresh[2] == max(best, fresh[1]), '分数异常')
            state = fresh
            moved += 1
    require(moved, '未观察到任何有效移动')
    return state


def run_demo(session):
    device = session.device
    state, bounds = enter_demo(session)
    saved = play(device, state, bounds)
    before = session.pids[-1]
    restored, _ = enter_demo(session)
    require(session.pids[-1] != before and saved == restored,
            '杀进程恢复后棋盘、分数或最高分不一致')
    device.press('back')
    require(device(text='mina', packageName=PKG).wait(timeout=6),
            '演示页系统返回未回到首页')
    process = session.pids[-1]
    reentered, _ = open_demo(device)
    require(session.adb('shell', 'pidof', '-s', PKG) == process,
            '同进程返回首页后重新进入演示时进程意外更换')
    require(reentered == restored, '同进程返回首页再进入后棋盘、分数或最高分不一致')
    print('PASS 演示 2048：冷启、滑动、杀进程恢复、系统返回首页、同进程再进状态保持',
          flush=True)

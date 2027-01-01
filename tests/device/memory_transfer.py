"""#31 角色长期记忆 / #33 记忆转交 设备受控 HTTPS 验收。

仅用于专用自动化 AVD（mina_api34 / emulator-5554）。脚本会卸载安装调试包，
通过 adb reverse 连接本机临时 HTTPS 假服务，覆盖：
- #31：受控整理请求严格 JSON 响应、确认页/提案保存、纠正（记错/变化/移除）、
  核心/索引/明细/已纠正/已移除、重启持久化、#26「记忆整理」实收/阶段/结果/
  只读/不泄露内部字段、空提案/无效响应/失败/无新对话；
- #33：同一原文含 A/B 两个独立标记经整理拆成两条；只转交 A（当前有效版本）
  → 预览/目标页/目标实际对话请求/#26 只含 A 不含 B；角色推断、共同经历、
  来源链与独立副本；取消/返回改选不写；链式 A→B→C→D 与目标排除链上角色；
  跨路径去重；源后续更正/移除不同步；目标纠正/移除副本；清源保留/清目标删除；
  目标原生整理不读取转交区（无 A/B）；重启持久化与 #26 进程内失效。

不访问公网模型/真实密钥；假 Key、假服务与虚构标记仅在本机内存与忽略目录。
不打印/保存请求正文、假 Key、私钥；证据只写脱敏摘要与场景结果。
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import sys
import tempfile
import time
import traceback

from fake_chat_server import FakeChatServer
from harness import (PKG, Session, find_text_node, node_center, pkg_nodes,
                     require, sha256, until)
import chat_ui as ui
import reasoning as base
import memory_transfer_helpers as mh

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ARTIFACTS = ROOT / '.local/artifacts'
DEFAULT_TEST_CHAT = ROOT / '.local/test-chat'
DEBUG_CA = ROOT / 'android/app/src/debug/res/raw/mina_test_ca.pem'
LOCK_TIMEOUT = 900
OLD_SAVE_PATH = 'files/mina_save_v1.json'
OLD_SAVE = (b'{"version":1,"board":[2,4,8,16,32,64,128,256,0,0,0,0,0,0,0,0],'
            b'"score":128,"best_score":512}')
SOURCE = '阿禾'
TARGET = '小满'
THIRD = '阿星'
FOURTH = '阿远'
MODEL = 'deepseek-flash'


def validate_materials(chat_dir):
    for name in ('ca.pem', 'server.pem', 'server.key'):
        require((chat_dir / name).is_file(),
                f'缺少测试材料 {chat_dir / name}；先运行 bash tests/device/setup_test_chat.sh')
    require(DEBUG_CA.is_file(), f'缺少调试 CA 资源：{DEBUG_CA}')
    require(DEBUG_CA.read_bytes() == (chat_dir / 'ca.pem').read_bytes(),
            '调试资源 CA 与本地测试 CA 不一致；运行 bash tests/device/setup_test_chat.sh 同步')


def _filled(base, target=170):
    # 转交资格要求单句、无聚合连接词；填充文本不能带句号，否则正文会变成多句。
    filler = '这是用于设备验收的虚构填充文本'
    text = base.rstrip('。')
    while len(text) + 1 < target:
        text += filler
    if len(text) + 1 > target:
        text = text[:max(1, target - 1)]
    return (text.rstrip('。') + '。')[:299]


def _no_markers(text, markers):
    for marker in markers:
        require(marker not in text, '请求/页面出现不应发送的内容')


class MemoryRun:
    def __init__(self, session, server, out, key, model):
        self.session = session
        self.server = server
        self.out = out
        self.key = key
        self.model = model
        self.token = secrets.token_hex(4)
        self.prompts = {}
        self.scenarios = []
        self.source_id = None
        self.a_id = None
        self.a = f'标记A-{self.token}'
        self.b = f'标记B-{self.token}'
        self.inf = f'推断-{self.token}'
        self.inf_fix = f'推断待纠正-{self.token}'
        self.shared = f'共同-{self.token}'
        self.temp = f'临时-{self.token}'
        self.change = f'状态-{self.token}'
        self.long1 = f'长条一-{self.token}'
        self.long2 = f'长条二-{self.token}'
        self.long_changed_title = f'长条一更新-{self.token}'
        self.extra_proposal = f'待选提案-{self.token}'
        self.a_body_marker = f'A主体-{self.token}'
        self.b_body_marker = f'B主体-{self.token}'
        self.inf_body_marker = f'推断主体-{self.token}'
        self.shared_body_marker = f'共同主体-{self.token}'
        self.temp_body_marker = f'临时主体-{self.token}'
        self.change_body_marker = f'状态主体-{self.token}'
        self.long_changed_marker = f'长条更新主体-{self.token}'
        self.failed = f'失败残文-{self.token}'
        self.corrected_text = f'更正后-{self.token}'
        self.change_now = f'现在状态-{self.token}'
        self.source_after_change = f'源后续更正-{self.token}'
        self.target_correction = f'目标更正-{self.token}'
        self.profile_marker = f'档案标记-{self.token}'
        self.source_prompt = ''
        self.base = f'https://127.0.0.1:{server.port}/v1'
        self.entries_first = []
        self.target_ids = {}

    # ---- 基础 -------------------------------------------------------------
    def pass_scenario(self, name):
        self.scenarios.append(name)
        (self.out / 'scenarios.json').write_text(
            json.dumps(self.scenarios, ensure_ascii=False, indent=2) + '\n')
        print(f'PASS 场景：{name}', flush=True)

    def _snapshot(self, role_id=None):
        snapshots = mh.memory_snapshots(self.session)
        if role_id is None:
            role_id = self.source_id
        return snapshots.get(role_id)

    def _transfer(self, role_id):
        return mh.transfer_snapshots(self.session).get(role_id)

    def _source_entries(self):
        snap = self._snapshot()
        require(snap is not None, '未找到源角色记忆快照')
        return snap, mh.snapshot_entries(snap)

    def _entry(self, title, **kwargs):
        snap, _ = self._source_entries()
        entry = mh.entry_in_snapshot(snap, title=title, **kwargs)
        require(entry is not None, f'源记忆快照缺少条目：{title}')
        return entry

    def _markers_a(self):
        return (self.a, self.a_body_marker)

    def _markers_b(self):
        return (self.b, self.b_body_marker)

    def _all_prompts(self):
        return tuple(self.prompts.values())

    def _forbidden_organize(self):
        return (self.profile_marker, self.failed, self.b, self.b_body_marker,
                *self._all_prompts())

    def _forbidden_source_organize(self, *, include_failed=False):
        markers = [self.profile_marker, self.source_prompt,
                   *[p for name, p in self.prompts.items() if name != SOURCE]]
        if include_failed:
            markers.append(self.failed)
        return tuple(markers)

    def _body_for(self, base_text, *, target=170):
        return _filled(base_text, target)

    def _dismiss_memory_page(self):
        mh.back_to_chat(self.session)

    def _ensure_detail_topic(self, title, topic):
        """核心条目直接可见；明细条目需先展开索引主题后才能纠正。"""
        if title in mh.page_text(self.session):
            return
        if not mh.page_exists(self.session, '.memory-topic-detail'):
            mh.open_index_topic(self.session, topic)
        until(lambda: title in (mh.try_page_text(self.session) or ''),
              f'记忆明细主题未展开：{topic}', 10)

    def _recent_record_check(self, range_text, *, present=(), absent=(), expand=True,
                             record=None):
        mark = self.server.mark()
        tree = mh.open_recent_memory_record(self.session, range_text,
                                            expect_present=present,
                                            expect_absent=absent,
                                            expand_body=expand,
                                            expected_body=(record.body_text
                                                           if record is not None
                                                           else None))
        mh.back_to_chat(self.session)
        require(self.server.mark() == mark, '#26 回看不应发出模型请求')
        return tree

    # ---- #31 源角色 -------------------------------------------------------
    def source_setup_and_organize(self):
        s = self.session
        mh.switch_role(s, SOURCE)
        self.source_prompt = mh.role_prompt(SOURCE)
        self.prompts = {name: mh.role_prompt(name) for name in mh.ROLE_NAMES}
        # 第 1 轮：同一句原文含 A/B 两个独立标记。
        user1 = (f'请分别记住两件独立的事：{self.a}（{self.a_body_marker}）；'
                 f'{self.b}（{self.b_body_marker}）。')
        reply1 = '好的，我记住了这两件独立的事。'
        record1 = mh.send_chat_turn(s, self.server, SOURCE, user1, reply1,
                                    key=self.key, model=self.model,
                                    allow_memory=False, profile_marker=self.profile_marker)
        require(not record1.violations, '源第 1 轮聊天请求校验失败')
        self.pass_scenario('源角色第 1 轮对话（含同句 A/B 双标记）')

        # 设置档案标记，证明整理请求不携带档案；随后清空，供后续聊天使用。
        mh.set_profile(s, self.profile_marker)
        first_entries = [
            mh.add_entry(self.a, self._body_for(f'用户陈述 {self.a}：{self.a_body_marker}。'),
                         tags=['标记A']),
            mh.add_entry(self.b, self._body_for(f'用户陈述 {self.b}：{self.b_body_marker}。'),
                         tags=['标记B']),
            mh.add_entry(self.inf, self._body_for(
                f'阿禾推断：{self.inf_body_marker}，目前只是推断。', target=180),
                kind='role_inference', participants=['你', SOURCE],
                time_text='2026-12-21 前后的观察', tags=['推断']),
            mh.add_entry(self.inf_fix, self._body_for(
                f'阿禾推断：{self.inf_fix} 需要被纠正。', target=160),
                kind='role_inference', participants=['你', SOURCE],
                time_text='2026-12-22 的观察', tags=['更正']),
            mh.add_entry(self.shared, self._body_for(
                f'你和{SOURCE}一起经历 {self.shared}：{self.shared_body_marker}。'),
                kind='shared_experience', participants=['你', SOURCE],
                time_text='2026-12-28 周末', tags=['共同']),
            mh.add_entry(self.temp, self._body_for(
                f'用户提到 {self.temp}：{self.temp_body_marker}，之后不再记住。'),
                tags=['临时']),
            mh.add_entry(self.change, self._body_for(
                f'用户陈述 {self.change}：{self.change_body_marker}，之后会变化。',
                target=190), tags=['状态']),
            mh.add_entry(self.long1, self._body_for(
                f'用户陈述 {self.long1}：用于核心记忆体积的虚构长文本。', target=220),
                tags=['长条']),
        ]
        self.entries_first = list(first_entries)
        result = mh.organize_memory(
            s, self.server, SOURCE, mh.proposal_payload(first_entries),
            key=self.key, model=self.model, inspect_preview=True,
            preview_required=(self.a, self.b),
            preview_forbidden=(self.profile_marker, *self._all_prompts()),
            deselect_titles=())
        require(result['outcome'] == 'proposal', '整理未生成提案')
        self.source_record1 = result['record']
        record = result['record']
        require(record.messages()[0].get('content') == mh.system_instruction(SOURCE),
                '整理请求 system 不是固定整理指令')
        require(len([m for m in record.messages() if m.get('role') == 'system']) == 1,
                '整理请求出现额外 system（角色设定/档案/转交副本等）')
        _no_markers(record.body_text, self._forbidden_source_organize())
        require(self.a in record.body_text and self.b in record.body_text,
                '整理请求未包含本轮 A/B 原文')
        require(self.a_body_marker in record.body_text
                and self.b_body_marker in record.body_text,
                '整理请求未包含 A/B 正文标记')
        require(record.json.get('stream') is False, '整理请求不是非流式')
        require('reasoning_effort' not in record.json, '整理请求携带 reasoning_effort')
        self.pass_scenario('受控整理确认页/严格 JSON 提案保存（8 条，含 A/B 双标记）')

        self.source_id = mh.role_id_by_memory_markers(s, self.a, self.b)
        snap = self._snapshot()
        require(snap is not None, '源记忆快照缺失')
        require(snap.get('organized_turns') == [1], '源整理轮次应记录第 1 轮')
        entries = mh.snapshot_entries(snap)
        require(len(entries) == 8, f'首次整理应保存 8 条：{len(entries)}')
        for title, kind, label in (
                (self.a, 'user_statement', '用户陈述'),
                (self.b, 'user_statement', '用户陈述'),
                (self.inf, 'role_inference', '角色推断'),
                (self.inf_fix, 'role_inference', '角色推断'),
                (self.shared, 'shared_experience', '共同经历')):
            entry = mh.entry_in_snapshot(snap, title=title)
            require(entry is not None and entry.get('kind') == kind,
                    f'条目类型不符：{title}')
            require(entry.get('source', {}).get('verified') is True,
                    f'整理条目来源不可确认：{title}')
            require(entry.get('source', {}).get('refs'),
                    f'整理条目缺少来源锚点：{title}')
            require(entry.get('recorded_at'), f'条目缺少形成时间：{title}')
        require(mh.entry_in_snapshot(snap, title=self.inf, kind='role_inference',
                                     state='current') is not None,
                '角色推断条目未保存为推断')
        require(mh.entry_in_snapshot(snap, title=self.shared, kind='shared_experience',
                                     state='current') is not None,
                '共同经历条目未保存为共同经历')
        shared = mh.entry_in_snapshot(snap, title=self.shared)
        require(set(shared['participants']) == {'你', SOURCE},
                '共同经历参与者不符')
        require(shared['time'] == '2026-12-28 周末', '共同经历时间不符')
        require(any(e['scope'] == 'core' for e in entries), '缺少核心记忆')
        require(any(e['scope'] == 'detail' for e in entries), '缺少明细记忆')

        # 记忆页核心/索引/明细与类型/状态/来源展示。
        text = mh.page_text(s)
        require('核心记忆' in text, '缺少核心记忆区')
        require('更多记忆（索引）' in text, '缺少二层索引区')
        core = [e for e in entries if e['scope'] == 'core' and e['state'] == 'current']
        require(core, '没有可展示的核心条目')
        shown = next((e for e in core if e['title'] in (self.shared, self.inf, self.change)),
                     core[0])
        require(shown['title'] in text, '核心条目未显示')
        require('来源：对话整理（第 1 轮）' in text, '条目来源未显示')
        detail_entry = next((e for e in entries if e['scope'] == 'detail'), None)
        require(detail_entry is not None, '没有明细条目')
        topic = (detail_entry.get('tags') or ['未分类'])[0]
        mh.open_index_topic(s, topic)
        until(lambda: detail_entry['body'] in (mh.try_page_text(s) or ''),
              '索引明细正文未加载', 10)
        self.pass_scenario('核心/索引/明细、类型/状态/来源/时间/参与者与整理进度')

        # 用户纠正：之前记错了（角色推断→新用户陈述）、现在变了、不再记住。
        mh.correct_memory(s, SOURCE, self.inf_fix, '之前记错了',
                          new_text=self.corrected_text)
        snap = self._snapshot()
        old = mh.entry_in_snapshot(snap, title=self.inf_fix)
        require(old is not None and old['state'] == 'retracted', '记错后旧条目不成立')
        corrected = mh.entry_in_snapshot(snap, body_contains=self.corrected_text)
        require(corrected is not None and corrected['kind'] == 'user_statement',
                '记错后新条目应为用户陈述')
        require(corrected['source']['label'] == '你的更正', '更正来源标签不符')
        require(corrected.get('links', {}).get('corrects') == old['id'],
                '记错关系未关联旧条目')

        mh.correct_memory(s, SOURCE, self.change, '现在变了',
                          new_text=self.change_now, end_time='2026-12-31')
        snap = self._snapshot()
        old = mh.entry_in_snapshot(snap, title=self.change)
        require(old is not None and old['state'] == 'past', '现在变了旧条目应为过去')
        require('2026-12-31' in old['time'] or '以前' in old['time'],
                '过去条目缺少结束/过去语义')
        new = mh.entry_in_snapshot(snap, body_contains=self.change_now)
        require(new is not None and new['state'] == 'current',
                '现在变化未新建当前条目')
        require(new['kind'] == 'user_statement', '用户陈述纠正后类型不符')
        require(new.get('links', {}).get('supersedes') == old['id'],
                '变化关系未关联旧条目')

        mh.correct_memory(s, SOURCE, self.temp, '不再记住')
        snap = self._snapshot()
        removed = mh.entry_in_snapshot(snap, title=self.temp)
        # 移除后标题/正文清空，需按 source refs/状态查找。
        removed = next((e for e in mh.snapshot_entries(snap)
                        if e['state'] == 'removed' and e['source'].get('refs')),
                       None)
        require(removed is not None, '移除条目未保留移除记录/来源锚点')
        require(not removed['title'] and not removed['body'],
                '移除条目仍保留正文/标题')
        mh.expand_corrected_section(s)
        text = mh.page_text(s)
        require('之前记错了，不再作为事实' in text, '已纠正区未显示记错说明')
        require('已移除记录，不保留原文' in text, '已纠正区未显示移除说明')
        self.pass_scenario('用户纠正：记错/现在变了/不再记住与已纠正区')

        # 第 2 轮（后续变化）+ 失败第 3 轮（不得进入整理）。
        mh.back_to_chat(s)
        mh.set_profile(s, '')
        user2 = (f'现在情况有变：{self.long_changed_title}，'
                 f'{self.long_changed_marker}；同时 {self.change_now}。')
        reply2 = '好的，我会按新的情况处理。'
        record2 = mh.send_chat_turn(s, self.server, SOURCE, user2, reply2,
                                    key=self.key, model=self.model,
                                    allow_memory=True, profile_marker=self.profile_marker)
        require(not record2.violations, '源第 2 轮聊天请求校验失败')
        failed = mh.send_chat_turn(
            s, self.server, SOURCE, f'{self.failed} 这轮失败不应进入整理',
            '', key=self.key, model=self.model, fail=True,
            allow_memory=True, profile_marker=self.profile_marker)
        require(not failed.violations, '源失败轮聊天请求校验失败')
        self.pass_scenario('源第 2 轮完整对话与失败轮（残文标记）')

        snap = self._snapshot()
        a_entry = mh.entry_in_snapshot(snap, title=self.a)
        require(a_entry is not None and a_entry['state'] == 'current'
                and self.a_body_marker in a_entry['body'],
                '原始同句拆出的 A 条目缺失/非当前')
        self.a_id = a_entry['id']
        long_entry = mh.entry_in_snapshot(snap, title=self.long1)
        require(long_entry is not None and long_entry['state'] == 'current',
                '独立待变化条目缺失/非当前')
        self.long1_id = long_entry['id']
        change_proposal = mh.change_entry(
            self.long1_id, self.long_changed_title,
            self._body_for(f'用户陈述 {self.long_changed_title}：'
                           f'{self.long_changed_marker}。', target=180),
            kind='user_statement', participants=['你'], tags=['长条', '更新'],
            source_turns=[2])
        extra_proposal = mh.add_entry(
            self.extra_proposal, f'{self.extra_proposal} 不应保存。',
            tags=['待选'], source_turns=[2])
        result = mh.organize_memory(
            s, self.server, SOURCE,
            mh.proposal_payload([change_proposal, extra_proposal]),
            key=self.key, model=self.model, inspect_preview=True,
            preview_required=(self.long_changed_marker, self.change_now),
            preview_forbidden=(self.failed, self.profile_marker,
                               *self._all_prompts()),
            deselect_titles=(self.extra_proposal,))
        require(result['outcome'] == 'proposal', '第二次整理未生成提案')
        require(result.get('selected_label') == '保存所选（1）',
                f'逐条选择数量不符：{result.get("selected_label")}')
        rec = result['record']
        self.source_record2 = rec
        require(self.long_changed_marker in rec.body_text,
                '第二次整理请求缺少独立条目变化内容')
        require(self.failed not in rec.body_text, '失败残文进入整理请求')
        _no_markers(rec.body_text, (self.profile_marker, *self._all_prompts()))
        snap = self._snapshot()
        require(mh.entry_in_snapshot(snap, title=self.a) is not None
                and self.a_body_marker in mh.entry_in_snapshot(snap, title=self.a)['body'],
                '独立条目变化污染了原始 A 条目')
        old = mh.entry_in_snapshot(snap, title=self.long1)
        require(old is not None and old['state'] == 'past', '变化后旧长条条目应为过去')
        changed = mh.entry_in_snapshot(snap, title=self.long_changed_title)
        require(changed is not None and changed['state'] == 'current',
                '变化后独立条目缺失')
        require(changed['body'].find(self.long_changed_marker) >= 0,
                '变化后独立条目正文不符')
        require(changed.get('links', {}).get('supersedes') == old['id'],
                '变化后新条目未关联旧条目')
        require(old.get('links', {}).get('superseded_by') == changed['id'],
                '旧独立条目未标记被取代')
        require(mh.entry_in_snapshot(snap, title=self.extra_proposal) is None,
                '未勾选提案被错误保存')
        require(self.failed not in json.dumps(snap, ensure_ascii=False),
                '失败残文进入记忆快照')
        self.long_changed_id = changed['id']
        self.pass_scenario('逐条提案选择、独立条目变化保存（首轮 A/B 不变）与失败残文排除')

        # 无新对话：只剩失败轮，整理按钮禁用并说明。
        mh.reveal(s, '整理记忆')
        organize_button = mh.reveal(s, '整理记忆')
        require((organize_button.get('enabled') or 'true') == 'false',
                '无新对话时整理按钮仍可用')
        require('没有新的对话可以整理' in mh.page_text(s),
                '无新对话时缺少原因说明')
        self.pass_scenario('无新对话时整理按钮禁用并说明')

        # #26 源角色记忆整理记录：最终请求体/阶段/结果/只读/不泄露。
        mh.back_to_chat(s)
        tree = self._recent_record_check(
            '第 2 轮', present=(self.long_changed_marker, self.change_now, '已生成提案'),
            absent=(self.failed, *self._all_prompts(), self.profile_marker,
                    self.key, self.base, 'batch_id'),
            record=self.source_record2)
        require('收到响应' in tree or '已写出' in tree, '记忆整理记录缺少阶段/结果')
        self._recent_record_check(
            '第 1 轮', present=(self.a, self.b, self.a_body_marker,
                                 self.b_body_marker, '已生成提案'),
            absent=(self.failed, *self._all_prompts(), self.profile_marker,
                    self.key, self.base, 'batch_id'),
            record=self.source_record1)
        self.pass_scenario('源 #26 记忆整理记录：最终请求体/阶段/结果/只读/无内部字段')

    # ---- #33 目标基线 -----------------------------------------------------
    def target_baseline(self):
        s = self.session
        mh.switch_role(s, TARGET)
        record = mh.send_chat_turn(
            s, self.server, TARGET, f'普通问候-{self.token}', '好的，收到。',
            key=self.key, model=self.model, allow_memory=True,
            profile_marker=self.profile_marker)
        require(not record.violations, '目标基线聊天请求校验失败')
        _no_markers(record.body_text, (self.a, self.a_body_marker, self.b,
                                       self.b_body_marker, self.a_body_marker))
        result = mh.organize_memory(s, self.server, TARGET, mh.proposal_payload([]),
                                    key=self.key, model=self.model)
        require(result['outcome'] == 'empty', '目标空提案响应未显示空提案')
        require('本次没有整理出新的记忆，对话仍算未整理' in mh.page_text(s),
                '空提案提示缺失')
        rec = result['record']
        self.target_record = rec
        _no_markers(rec.body_text, (self.a, self.a_body_marker, self.b,
                                    self.b_body_marker, self.a_body_marker,
                                    self.profile_marker, *self._all_prompts()[1:]))
        for role_id, snap in mh.memory_snapshots(s).items():
            if role_id == self.source_id:
                continue
            require(not mh.snapshot_entries(snap),
                    f'目标/其他角色 {role_id} 基线不应有原生记忆')
        mh.back_to_chat(s)
        self._recent_record_check(
            '第 1 轮', present=('已生成提案',),
            absent=(self.a, self.a_body_marker, self.b, self.b_body_marker,
                    self.key, self.base, 'batch_id'),
            record=self.target_record)
        self.pass_scenario('目标空提案、目标原生记忆为空与 #26 无 A/B')

    # ---- #33 转交/链式/去重 ----------------------------------------------
    def transfer_and_chain(self):
        s = self.session
        mh.switch_role(s, SOURCE)
        before = json.dumps(self._snapshot(), sort_keys=True, ensure_ascii=False)

        # 首轮同句拆出的 A/B 均应可选；第 2 轮被取代的独立长条(past)不候选。
        mark = self.server.mark()
        mh._open_transfer_select(s, SOURCE)
        text = mh.page_text(s)
        require(self.a in text, '首轮拆出的 A 未进入转交候选')
        require(self.b in text, '首轮拆出的 B 应可交出（用于确认未选）')
        require(self.long1 not in text,
                '被取代的 past 独立条目进入转交候选')
        mh.tap_text(s, '取消')
        until(lambda: ui.has_text(s.device, (f'{SOURCE}的记忆',)), '取消转交未回记忆页', 10)
        mh.back_to_chat(s)
        require(self.server.mark() == mark, '转交选择/取消不应发出模型请求')

        # 取消/返回改选不写。
        mark = self.server.mark()
        mh.transfer_cancel_and_change_target(
            s, SOURCE, self.a, TARGET, THIRD, excluded=(SOURCE,),
            required=(self.a_body_marker,),
            forbidden=(self.b, self.b_body_marker, self.a_id, self.failed))
        require(self.server.mark() == mark, '转交预览/返回改选不应发出模型请求')
        self._assert_no_transfer_marker(self.a_body_marker)
        require(json.dumps(self._snapshot(), sort_keys=True, ensure_ascii=False) == before,
                '取消/返回/改选改变了源记忆')
        self.pass_scenario('转交取消/返回改选不写、旧 past 不候选')

        # A→B：只选当前 A，验证预览只含 A、不含 B/源 ID/路径/失败残文。
        mark = self.server.mark()
        mh.transfer_flow(
            s, SOURCE, TARGET, [self.a],
            required=(self.a_body_marker,),
            forbidden=(self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', self.batch_placeholder()),
            excluded_targets=(SOURCE,))
        require(self.server.mark() == mark, 'A→B 转交/预览不应发出模型请求')
        require(json.dumps(self._snapshot(), sort_keys=True, ensure_ascii=False) == before,
                'A→B 转交改变了源记忆')
        b_id = mh.role_id_by_transfer_marker(s, self.a_body_marker, chain_length=1)
        self.target_ids[TARGET] = b_id
        b_transfer = self._transfer(b_id)
        require(b_transfer is not None, '目标 B 转交区缺失')
        copies = mh.transfer_copies(b_transfer)
        require(len(copies) == 1, f'首跳目标 B 应恰有 1 条副本：{len(copies)}')
        a_copy = next((c for c in copies if self.a_body_marker in c['entry']['body']), None)
        require(a_copy is not None, '目标 B 缺少 A 副本')
        require(self.b not in json.dumps(b_transfer, ensure_ascii=False)
                and self.b_body_marker not in json.dumps(b_transfer, ensure_ascii=False),
                '目标 B 转交区泄露 B 标记')
        require(self.a_id not in json.dumps(b_transfer, ensure_ascii=False),
                '目标副本复制了源条目 ID')
        entry = a_copy['entry']
        require(entry['scope'] == 'transfer' and entry['kind'] == 'user_statement',
                '目标副本字段/类型不符')
        require(entry['source']['kind'] == 'transfer' and entry['source']['refs'] == [],
                '目标副本来源字段不符')
        origin = a_copy['origin']
        require(origin['original_role']['name'] == SOURCE
                and origin['transferred_from']['name'] == SOURCE,
                '首跳原始来源/直接来源不符')
        require(len(origin['chain']) == 1
                and origin['chain'][0]['from']['name'] == SOURCE
                and origin['chain'][0]['to']['name'] == TARGET
                and origin['chain'][0]['attribution'] == 'transfer'
                and origin['chain'][0]['batch_id'],
                '首跳链字段不符')
        mh.assert_private_marker(s, self.b, role_ids=(b_id,), present=False)
        mh.assert_private_marker(s, self.b_body_marker, role_ids=(b_id,), present=False)
        self.pass_scenario('首轮同句拆出的 A/B：仅转 A → B；预览无 B/源 ID/路径/批次，'
                           '落盘来源链保留批次')

        # 追加推断/共同经历副本到 B，验证类型/参与者/时间/非目标亲历。
        mh.switch_role(s, SOURCE)
        mark = self.server.mark()
        mh.transfer_flow(
            s, SOURCE, TARGET, [self.inf, self.shared],
            required=(self.inf_body_marker, self.shared_body_marker),
            forbidden=(self.b, self.b_body_marker, self.a_id, self.failed, 'no_backup'),
            excluded_targets=(SOURCE,))
        require(self.server.mark() == mark, '追加转交/预览不应发出模型请求')
        b_transfer = self._transfer(b_id)
        copies = mh.transfer_copies(b_transfer)
        require(len(copies) == 3, f'目标 B 追加后应恰有 3 条副本：{len(copies)}')
        inf_copy = next((c for c in copies if self.inf_body_marker in c['entry']['body']), None)
        shared_copy = next((c for c in copies if self.shared_body_marker in c['entry']['body']), None)
        require(inf_copy is not None and shared_copy is not None,
                '目标 B 缺少推断/共同经历副本')
        require(inf_copy['entry']['kind'] == 'role_inference', '推断副本类型不符')
        require(shared_copy['entry']['kind'] == 'shared_experience', '共同经历副本类型不符')
        require(set(inf_copy['entry']['participants']) == {'你', SOURCE},
                '推断副本参与者不符')
        require(set(shared_copy['entry']['participants']) == {'你', SOURCE},
                '共同经历副本参与者不符')
        require(shared_copy['entry']['time'] == '2026-12-28 周末',
                '共同经历副本时间不符')
        require(inf_copy['origin']['original_role']['name'] == SOURCE,
                '推断副本原始来源不符')
        require(TARGET not in shared_copy['entry']['participants'],
                '目标角色不应成为共同经历参与者')
        self.pass_scenario('目标 B 推断/共同经历副本：类型、参与者、时间与归属')

        # 目标 B 页面与 #26 目标实际聊天前核对（不显示 B、源 ID、batch/path）。
        mh.switch_role(s, TARGET)
        mark = self.server.mark()
        mh.open_memory_page(s, TARGET)
        tree = mh.page_text(s)
        b_batches = [hop['batch_id']
                     for copy in mh.transfer_copies(b_transfer)
                     for hop in (copy.get('origin') or {}).get('chain') or []
                     if hop.get('batch_id')]
        for marker in (self.a_body_marker, self.inf_body_marker,
                       self.shared_body_marker, '角色推断', '共同经历',
                       '原始来源：阿禾', '直接来源：阿禾', '阿禾 → 小满',
                       '2026-12-28 周末'):
            require(marker in tree, f'目标 B 副本页缺少：{marker}')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *b_batches):
            require(marker not in tree, '目标 B 副本页泄露内部/禁止内容')
        require('参与者：你、阿禾' in tree, '目标副本参与者未保留源角色')
        mh.back_to_chat(s)
        require(self.server.mark() == mark, '目标副本页查看不应发出模型请求')
        self.pass_scenario('目标 B 页面：独立副本/来源链/类型/参与者/时间/无泄露')

        # B→C、C→D 链式继续转交，目标排除链上角色。
        mh.switch_role(s, TARGET)
        mark = self.server.mark()
        mh.transfer_flow(
            s, TARGET, THIRD, [self.a],
            required=(self.a_body_marker,),
            forbidden=(self.b, self.b_body_marker, self.a_id, self.failed),
            excluded_targets=(SOURCE,))
        require(self.server.mark() == mark, 'B→C 转交/预览不应发出模型请求')
        c_id = mh.role_id_by_transfer_marker(s, self.a_body_marker, chain_length=2)
        self.target_ids[THIRD] = c_id
        c_transfer = self._transfer(c_id)
        require(len(mh.transfer_copies(c_transfer)) == 1,
                'B→C 后目标 C 应恰有 1 条副本')
        c_copy = next(c for c in mh.transfer_copies(c_transfer)
                      if self.a_body_marker in c['entry']['body'])
        require([h['to']['name'] for h in c_copy['origin']['chain']] == [TARGET, THIRD],
                'B→C 链目标不符')
        require(self.b not in json.dumps(c_transfer, ensure_ascii=False)
                and self.b_body_marker not in json.dumps(c_transfer, ensure_ascii=False),
                'C 转交区泄露 B 标记')
        mh.switch_role(s, THIRD)
        mark = self.server.mark()
        mh.transfer_flow(
            s, THIRD, FOURTH, [self.a],
            required=(self.a_body_marker,),
            forbidden=(self.b, self.b_body_marker, self.a_id, self.failed),
            excluded_targets=(SOURCE, TARGET))
        require(self.server.mark() == mark, 'C→D 转交/预览不应发出模型请求')
        d_id = mh.role_id_by_transfer_marker(s, self.a_body_marker, chain_length=3)
        self.target_ids[FOURTH] = d_id
        d_transfer = self._transfer(d_id)
        require(len(mh.transfer_copies(d_transfer)) == 1,
                'C→D 后目标 D 应恰有 1 条副本')
        d_copy = next(c for c in mh.transfer_copies(d_transfer)
                      if self.a_body_marker in c['entry']['body'])
        require([h['to']['name'] for h in d_copy['origin']['chain']]
                == [TARGET, THIRD, FOURTH], 'C→D 链目标不符')
        require(self.b not in json.dumps(d_transfer, ensure_ascii=False)
                and self.b_body_marker not in json.dumps(d_transfer, ensure_ascii=False),
                'D 转交区泄露 B 标记')
        for target_id in (c_id, d_id):
            mh.assert_private_marker(s, self.b, role_ids=(target_id,), present=False)
            mh.assert_private_marker(s, self.b_body_marker, role_ids=(target_id,), present=False)
        mh.switch_role(s, FOURTH)
        mh.open_memory_page(s, FOURTH)
        tree = mh.page_text(s)
        d_batches = [hop['batch_id']
                     for copy in mh.transfer_copies(d_transfer)
                     for hop in (copy.get('origin') or {}).get('chain') or []
                     if hop.get('batch_id')]
        for marker in ('原始来源：阿禾', '直接来源：阿星', '阿禾 → 小满',
                       '小满 → 阿星', '阿星 → 阿远', self.a_body_marker):
            require(marker in tree, f'D 副本页缺少链信息：{marker}')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *d_batches):
            require(marker not in tree, 'D 副本页泄露内部/禁止内容')
        mh.back_to_chat(s)
        self.pass_scenario('B→C→D 多跳继续转交与目标排除链上角色')

        # 跨路径去重：A→C 已有 A→B→C 相同副本，保留已有链、不重复。
        mh.switch_role(s, SOURCE)
        mark = self.server.mark()
        mh.transfer_flow(
            s, SOURCE, THIRD, [self.a], expect_duplicates=True,
            excluded_targets=(SOURCE,))
        require(self.server.mark() == mark, '去重预览/取消不应发出模型请求')
        c_after = self._transfer(c_id)
        c_copies = [c for c in mh.transfer_copies(c_after)
                    if self.a_body_marker in c['entry']['body']]
        require(len(c_copies) == 1 and len(c_copies[0]['origin']['chain']) == 2,
                '去重后 C 副本数量/链不符')
        self.pass_scenario('直接 A→C 与 A→B→C 同内容跨路径去重保留已有链')

        # 记录 batch ID 供请求/页面不泄露断言。
        self.batch_ids = []
        for role_id in (b_id, c_id, d_id):
            snap = self._transfer(role_id) or {}
            for copy in mh.transfer_copies(snap):
                for hop in (copy.get('origin') or {}).get('chain') or []:
                    if hop.get('batch_id'):
                        self.batch_ids.append(hop['batch_id'])
        self.copy_ids = {}
        for role_id in (b_id, c_id, d_id):
            snap = self._transfer(role_id) or {}
            for copy in mh.transfer_copies(snap):
                if self.a_body_marker in copy['entry']['body']:
                    self.copy_ids[role_id] = copy['entry']['id']

    def batch_placeholder(self):
        # 预览/转交前尚无 batch；用不可能出现的占位防误判。
        return f'batch_id-{self.token}'

    def _assert_no_transfer_marker(self, marker):
        for role_id, snap in mh.transfer_snapshots(self.session).items():
            require(marker not in json.dumps(snap, ensure_ascii=False),
                    f'转交区 {role_id} 出现未应写入的内容')

    # ---- 重启持久化 -------------------------------------------------------
    def restart_and_check(self):
        s = self.session
        before = mh.memory_snapshots(s)
        b_before = mh.transfer_snapshots(s)
        mark = self.server.mark()
        s.launch()
        ui.wait_chat_page(s)
        # 进程内 #26 记录失效；持久记忆与转交副本保留。
        mh.switch_role(s, SOURCE)
        mh.open_memory_page(s, SOURCE)
        self._ensure_detail_topic(self.a, '标记A')
        tree = mh.page_text(s)
        require(self.a_body_marker in tree, '重启后源记忆未保留')
        require('之前记错了，不再作为事实' in tree or self.is_collapsed_note(tree),
                '重启后已纠正历史未保留')
        mh.back_to_chat(s)
        mh.open_recent_memory_tab(s, expect_empty=True)
        mh.back_to_chat(s)
        mh.switch_role(s, THIRD)
        mh.open_memory_page(s, THIRD)
        tree = mh.page_text(s)
        require(self.a_body_marker in tree, '重启后目标 C 副本未保留')
        require('原始来源：阿禾' in tree and '小满 → 阿星' in tree,
                '重启后目标副本链未保留')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '重启后目标 C 页面出现禁止内容')
        mh.back_to_chat(s)
        mh.switch_role(s, TARGET)
        mh.open_memory_page(s, TARGET)
        tree = mh.page_text(s)
        require(self.a_body_marker in tree, '重启后目标 B 副本未保留')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '重启后目标 B 页面出现禁止内容')
        mh.back_to_chat(s)
        mh.switch_role(s, FOURTH)
        mh.open_memory_page(s, FOURTH)
        tree = mh.page_text(s)
        require('阿星 → 阿远' in tree and self.a_body_marker in tree,
                '重启后目标 D 链未保留')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '重启后目标 D 页面出现禁止内容')
        mh.back_to_chat(s)
        require(json.dumps(mh.memory_snapshots(s)[self.source_id], sort_keys=True,
                           ensure_ascii=False)
                == json.dumps(before[self.source_id], sort_keys=True, ensure_ascii=False),
                '重启改变了源记忆快照')
        for role_id, snap in b_before.items():
            require(role_id in mh.transfer_snapshots(s),
                    f'重启后转交区 {role_id} 丢失')
        require(self.server.mark() == mark, '重启与查看持久记忆不应发出模型请求')
        self.pass_scenario('重启持久化：记忆/副本保留、#26 进程内记录失效')

    @staticmethod
    def is_collapsed_note(tree):
        return '已纠正 ·' in tree or '已纠正（来自其他角色）' in tree

    # ---- 目标聊天与原生整理 ----------------------------------------------
    def target_chat_and_native_organize(self):
        s = self.session
        mh.switch_role(s, TARGET)
        user = (f'请说说 {self.a}、{self.inf} 和 {self.shared} 这几件事。')
        reply = '好的，我记下了。'
        record = mh.send_chat_turn(
            s, self.server, TARGET, user, reply, key=self.key, model=self.model,
            allow_memory=True, profile_marker=self.profile_marker)
        require(not record.violations, '目标聊天请求校验失败')
        require(record.roles()[0] == 'system', '目标聊天缺少角色设定 system')
        require(record.messages()[0].get('content') == self.prompts[TARGET],
                '目标聊天角色设定被改变')
        body = record.body_text
        for marker in (self.a_body_marker, self.inf_body_marker,
                       self.shared_body_marker):
            require(marker in body, f'目标聊天请求缺少迁移记忆：{marker}')
        forbidden = [self.b, self.b_body_marker, self.failed, self.profile_marker,
                     self.a_id]
        forbidden = [m for m in forbidden if m]
        forbidden.extend(self.batch_ids)
        forbidden.extend(self.copy_ids.values())
        for marker in forbidden:
            require(marker not in body, '目标聊天请求泄露 B/内部 ID/批次/档案')
        require('batch_id' not in body, '目标聊天请求出现 batch_id')
        self.pass_scenario('目标聊天实际请求：命中 A/推断/共同经历，不含 B/内部 ID/batch')

        # #26 目标对话详情：只含 A/推断/共同经历，不含 B。
        mark = self.server.mark()
        tree = mh.open_recent_dialogue_attempt(s, expand_role_memory=True)
        for marker in (self.a_body_marker, self.inf_body_marker,
                       self.shared_body_marker, '角色推断', '共同经历'):
            require(marker in tree, f'目标 #26 回看缺少：{marker}')
        for marker in (self.b, self.b_body_marker, self.failed, self.a_id,
                       *self.batch_ids, *self.copy_ids.values()):
            require(marker not in tree, '目标 #26 回看泄露 B/内部 ID/批次')
        require('batch_id' not in tree, '目标 #26 回看出现 batch_id')
        mh.back_to_chat(s)
        require(self.server.mark() == mark, '目标 #26 对话回看不应发出模型请求')
        self.pass_scenario('目标 #26 请求回看：角色记忆来源含 A，不含 B/内部字段')

        # 目标原生整理不读取转交区：整理请求与 #26 均无 A/B；用不含 A/B 的
        # 普通对话 + 不回显的假回复，避免把对话原文误当转交副本。
        mh.switch_role(s, THIRD)
        record = mh.send_chat_turn(
            s, self.server, THIRD, f'普通聊天C-{self.token}', '普通回复。',
            key=self.key, model=self.model, allow_memory=True,
            profile_marker=self.profile_marker)
        _no_markers(record.body_text, (self.a, self.a_body_marker, self.b,
                                       self.b_body_marker))
        result = mh.organize_memory(
            s, self.server, THIRD,
            '{"proposals":[{"op":"add","entry":{"title":"x"}}]}',
            key=self.key, model=self.model)
        require(result['outcome'] == 'failed', '无效整理响应未按失败处理')
        rec = result['record']
        self.c_record = rec
        _no_markers(rec.body_text, (self.a, self.a_body_marker, self.b,
                                    self.b_body_marker,
                                    self.profile_marker))
        require(mh.role_id_by_transfer_marker(s, self.a_body_marker, chain_length=2) == self.target_ids[THIRD],
                '目标 C 转交副本在整理后丢失')
        mh.back_to_chat(s)
        self._recent_record_check(
            '第 1 轮',
            present=('结果无效',),
            absent=(self.a, self.a_body_marker, self.b, self.b_body_marker,
                    self.key, self.base, 'batch_id'),
            record=self.c_record)
        self.pass_scenario('目标原生整理（无效响应）不读取转交副本、不改变副本')

        mh.switch_role(s, FOURTH)
        record = mh.send_chat_turn(
            s, self.server, FOURTH, f'普通聊天D-{self.token}', '普通回复。',
            key=self.key, model=self.model, allow_memory=True,
            profile_marker=self.profile_marker)
        _no_markers(record.body_text, (self.a, self.a_body_marker, self.b,
                                       self.b_body_marker))
        result = mh.organize_memory(
            s, self.server, FOURTH, '', key=self.key, model=self.model,
            http_status=503)
        require(result['outcome'] == 'failed', '整理服务失败未按失败处理')
        rec = result['record']
        self.d_record = rec
        _no_markers(rec.body_text, (self.a, self.a_body_marker, self.b,
                                    self.b_body_marker,
                                    self.profile_marker))
        require(mh.role_id_by_transfer_marker(s, self.a_body_marker, chain_length=3) == self.target_ids[FOURTH],
                '目标 D 转交副本在整理失败后丢失')
        mh.back_to_chat(s)
        self._recent_record_check(
            '第 1 轮',
            present=('失败',),
            absent=(self.a, self.a_body_marker, self.b, self.b_body_marker,
                    self.key, self.base, 'batch_id'),
            record=self.d_record)
        self.pass_scenario('目标原生整理（服务失败）不读取转交副本、记忆/副本不变')

    # ---- 目标纠正/移除与源后续变化 ---------------------------------------
    def target_and_source_corrections(self):
        s = self.session
        mh.switch_role(s, TARGET)
        mh.open_memory_page(s, TARGET)
        mh.correct_memory(s, TARGET, self.inf, '之前记错了',
                          new_text=self.target_correction)
        b_id = self.target_ids[TARGET]
        b_transfer = self._transfer(b_id)
        old = next((c for c in mh.transfer_copies(b_transfer)
                    if c['entry']['body'] and self.inf_body_marker in c['entry']['body']), None)
        require(old is not None and old['entry']['state'] == 'retracted',
                '目标记错后旧副本应为已纠正')
        new = next((c for c in mh.transfer_copies(b_transfer)
                    if self.target_correction in c['entry']['body']), None)
        require(new is not None and new['entry']['kind'] == 'role_inference',
                '目标副本更正后应保留角色推断类型')
        require(self.target_correction not in json.dumps(self._snapshot(role_id=self.source_id),
                                                          ensure_ascii=False),
                '目标更正不应写回源角色')
        source_inf = self._entry(self.inf)
        require(source_inf['state'] == 'current', '目标更正改变了源推断状态')

        mh.correct_memory(s, TARGET, self.shared, '不再记住')
        b_transfer = self._transfer(b_id)
        removed = next((c for c in mh.transfer_copies(b_transfer)
                        if c['entry']['state'] == 'removed'), None)
        require(removed is not None and not removed['entry']['body'],
                '目标移除副本未保留移除记录/清空正文')
        source_shared = self._entry(self.shared)
        require(source_shared['state'] == 'current' and self.shared_body_marker in source_shared['body'],
                '目标移除改变了源共同经历')
        mh.expand_corrected_section(s, transfer=True)
        tree = mh.page_text(s)
        require('之前记错了，不再作为事实' in tree, '目标副本已纠正区缺少记错说明')
        require('已移除记录，不保留原文' in tree, '目标副本已纠正区缺少移除说明')
        mh.back_to_chat(s)
        self.pass_scenario('目标可纠正/移除副本；源不变；推断类型与移除记录保持')

        # 源后续更正/移除不同步目标；目标 C/D 保留旧 A 版本。
        mh.switch_role(s, SOURCE)
        mh.open_memory_page(s, SOURCE)
        self._ensure_detail_topic(self.a, '标记A')
        mh.correct_memory(s, SOURCE, self.a, '现在变了',
                          new_text=self.source_after_change, end_time='2026-12-31')
        source_a = self._entry(self.a)
        require(source_a['state'] == 'past', '源 A 现在变了应过去')
        new_a4 = mh.entry_in_snapshot(self._snapshot(), body_contains=self.source_after_change)
        require(new_a4 is not None and new_a4['state'] == 'current', '源新 A 未建立')
        c_id = self.target_ids[THIRD]
        c_copy = next(c for c in mh.transfer_copies(self._transfer(c_id))
                      if self.a_body_marker in c['entry']['body'])
        require(c_copy['entry']['state'] == 'current'
                and self.source_after_change not in c_copy['entry']['body'],
                '源更正同步到了目标副本')
        self._ensure_detail_topic(self.a, '标记A')
        mh.correct_memory(s, SOURCE, self.a, '不再记住')
        source_removed = next((e for e in mh.snapshot_entries(self._snapshot())
                               if e['id'] == self.a_id), None)
        require(source_removed is not None and source_removed['state'] == 'removed'
                and not source_removed['body'], '源 A 移除记录/正文不符')
        c_copy = next(c for c in mh.transfer_copies(self._transfer(c_id))
                      if self.a_body_marker in c['entry']['body'])
        require(c_copy['entry']['state'] == 'current'
                and self.a_body_marker in c_copy['entry']['body'],
                '源移除同步到了目标副本')
        mh.back_to_chat(s)
        mh.switch_role(s, THIRD)
        mh.open_memory_page(s, THIRD)
        tree = mh.page_text(s)
        require(self.a_body_marker in tree and self.source_after_change not in tree,
                '目标 C 页面被源后续更正/移除同步')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '目标 C 页面出现不应展示的内部/禁止内容')
        mh.back_to_chat(s)
        self.pass_scenario('源后续更正/移除不同步目标副本；目标保留旧 A 版本')

    # ---- 清源/清目标单点 -------------------------------------------------
    def independent_clear(self):
        s = self.session
        c_id = self.target_ids[THIRD]
        d_id = self.target_ids[FOURTH]
        b_id = self.target_ids[TARGET]
        c_before_clear = self._transfer(c_id)
        require(c_before_clear is not None, '清源前目标 C 转交快照缺失')
        c_revision_before = c_before_clear.get('revision')
        require(self.a_body_marker in json.dumps(self._transfer(c_id), ensure_ascii=False),
                '清源前目标 C 副本缺失')
        mh.switch_role(s, SOURCE)
        mh.clear_current_role(s, SOURCE)
        mh.open_memory_page(s, SOURCE)
        require('还没有记忆' in mh.page_text(s), '清源后源记忆页未为空')
        mh.back_to_chat(s)
        for role_id in (b_id, c_id, d_id):
            require(self.a_body_marker in json.dumps(self._transfer(role_id), ensure_ascii=False),
                    f'清源删除了目标 {role_id} 副本')
        mh.switch_role(s, THIRD)
        mh.open_memory_page(s, THIRD)
        text = mh.page_text(s)
        require(self.a_body_marker in text, '清源后目标 C 副本页面不可见')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in text, '清源后目标 C 页面出现禁止内容')
        mh.back_to_chat(s)
        self.pass_scenario('清源角色保留目标 B/C/D 副本（单点独立副本语义）')

        mh.switch_role(s, THIRD)
        mh.clear_current_role(s, THIRD)
        c_after_clear = mh.transfer_snapshots(s).get(c_id)
        require(c_after_clear is not None, '清目标 C 后未写入空转交快照')
        require(c_after_clear.get('copies') == []
                and c_after_clear.get('role_id') == c_id,
                '清目标 C 后转交快照应保留空副本与角色号')
        require(c_after_clear.get('revision') == c_revision_before + 1,
                '清目标 C 后转交区修订号未推进')
        require(self.a_body_marker not in json.dumps(c_after_clear, ensure_ascii=False),
                '清目标 C 后空转交快照仍含旧副本正文')
        for role_id in (b_id, d_id):
            require(self.a_body_marker in json.dumps(self._transfer(role_id), ensure_ascii=False),
                    f'清目标 C 误删了角色 {role_id} 副本')
        mh.open_memory_page(s, THIRD)
        require('还没有记忆' in mh.page_text(s), '清目标 C 后记忆页未为空')
        mh.back_to_chat(s)
        mh.switch_role(s, TARGET)
        mh.open_memory_page(s, TARGET)
        tree = mh.page_text(s)
        require(self.a_body_marker in tree, '清目标 C 误删目标 B 副本')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '清目标 C 后目标 B 页面出现禁止内容')
        mh.back_to_chat(s)
        mh.switch_role(s, FOURTH)
        mh.open_memory_page(s, FOURTH)
        tree = mh.page_text(s)
        require(self.a_body_marker in tree, '清目标 C 误删目标 D 副本')
        for marker in (self.b, self.b_body_marker, self.a_id, self.failed,
                       'no_backup', 'batch_id', self.key, self.base,
                       *self.batch_ids):
            require(marker not in tree, '清目标 C 后目标 D 页面出现禁止内容')
        mh.back_to_chat(s)
        self.pass_scenario('清目标 C 写入空快照并推进 revision；B/D 副本保留（不重复清全部）')

    # ---- 运行与产出 -------------------------------------------------------
    def run(self):
        s = self.session
        self.prompts = mh.configure_roles(
            s, base=self.base, model=self.model, key=self.key)
        self.source_prompt = self.prompts[SOURCE]
        self.pass_scenario('四角色配置（同一本地服务）')
        self.source_setup_and_organize()
        self.target_baseline()
        self.transfer_and_chain()
        self.restart_and_check()
        self.target_chat_and_native_organize()
        self.target_and_source_corrections()
        self.independent_clear()
        return self.scenarios


def execute(apk, out, serial, avd, chat_dir):
    started = time.monotonic()
    digest = sha256(apk)
    (out / 'apk.sha256').write_text(f'{digest}  {apk.name}\n')
    print(f'{serial} 记忆/转交设备验收 APK sha256={digest} 证据目录：{out}', flush=True)
    session = Session(apk, out, digest, serial, avd)
    key = 'sk-mina-test-memory-' + secrets.token_urlsafe(24)
    model = MODEL
    status = 'FAIL'
    failure = None
    scenarios = []
    server = None
    guard = None
    run = None
    network_disabled = None
    network_restored = None
    try:
        session.prepare(uninstall=True)
        guard = base.NetworkGuard(session, out)
        session.private_mkdir('files')
        session.private_write(OLD_SAVE_PATH, OLD_SAVE)
        server = FakeChatServer(chat_dir / 'server.pem', chat_dir / 'server.key',
                                key, model).start()
        session.adb('reverse', f'tcp:{server.port}', f'tcp:{server.port}')
        session.launch()
        ui.wait_chat_page(session)
        guard.disable()
        network_disabled = guard.state.get('phase') == 'disabled'
        run = MemoryRun(session, server, out, key, model)
        scenarios = run.run()
        session.collect_logs()
        session.verify_clean()
        require(key not in session.logs, 'logcat 出现假密钥')
        require(run.a not in session.logs and run.b not in session.logs
                and run.a_body_marker not in session.logs,
                'logcat 出现记忆正文/标记')
        require(session.private_read(OLD_SAVE_PATH) == OLD_SAVE,
                '旧 2048 存档在记忆/转交验收后发生变化')
        status = 'PASS'
    except Exception as exc:
        failure = exc
        session.capture_failure()
        (out / 'failure.txt').write_text(traceback.format_exc())
        raise
    finally:
        restore_error = None
        if guard is not None and guard.modified:
            try:
                guard.restore()
                network_restored = guard.state.get('phase') == 'restored'
            except Exception as error:
                restore_error = error
                network_restored = False
                if failure is None:
                    failure = error
                    status = 'FAIL'
                print(f'ERROR 网络恢复失败：{error}', file=sys.stderr)
        elif guard is not None and guard.state.get('phase') == 'not_started':
            guard._write_state('unchanged')
        if server is not None:
            try:
                session.adb('reverse', '--remove', f'tcp:{server.port}', check=False)
            except Exception:
                pass
            (out / 'requests.json').write_text(
                json.dumps(server.evidence(), ensure_ascii=False, indent=2) + '\n')
            server.close()
        if not (out / 'process.log').exists():
            try:
                session.collect_logs()
            except Exception as error:
                print(f'WARN 收集进程日志失败：{error}', file=sys.stderr)
        if run is not None:
            scenarios = run.scenarios
        network_state = guard.state if guard is not None else {
            'phase': 'not_created', 'modified': False}
        session.write_summary(status, failure, {
            'scenarios': scenarios,
            'targetRequestMatrixDevice': (
                '目标聊天与目标原生整理均用受控假服务；双标记 A/B 拆分由假服务严格返回两条独立提案，'
                '真实模型拆条质量/幻觉未验证'),
            'network': network_state,
            'externalNetworkDisabled': network_disabled,
            'externalNetworkRestored': network_restored,
            'restoreError': str(restore_error) if restore_error is not None else None,
            'uncovered': [
                '真实模型整理质量/幻觉/漏记',
                '来源不可确认（source.verified=false）副本的设备构造（产品 UI 无路径；主机测试覆盖）',
                '转交结果不明/在途取消/目标转交区锁定（主机或 clear-qa 失败注入覆盖）',
                '320dp/200% 字体/读屏/键盘/真实服务兼容性',
                '清全部角色、部分失败、清除恢复与重启不复活（由 clear-qa 覆盖）',
            ],
        })
        if restore_error is not None and failure is restore_error:
            raise restore_error
    print(f'PASS {digest} 记忆/转交设备验收（{len(scenarios)} 个场景）'
          f'耗时 {time.monotonic() - started:.1f}s', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('apk', type=Path)
    parser.add_argument('--out', type=Path, default=None,
                        help='证据根目录；脚本在其下建唯一子目录')
    parser.add_argument('--test-chat', type=Path, default=None)
    args = parser.parse_args()
    serial = os.environ.get('ANDROID_SERIAL', 'emulator-5554')
    avd = os.environ.get('MINA_AVD', 'mina_api34')
    manual_avd = os.environ.get('MINA_MANUAL_AVD', 'mina_manual')
    manual_serial = os.environ.get('MINA_MANUAL_SERIAL', 'emulator-5556')
    require(re.fullmatch(r'emulator-\d+', serial), '只接受 Android 模拟器序列号')
    require(serial != manual_serial and avd != manual_avd,
            f'拒绝操作人工模拟器（{manual_avd}/{manual_serial}）')
    require(args.apk.is_file(), f'APK 不存在：{args.apk}')
    chat_dir = args.test_chat or Path(os.environ.get('MINA_TEST_CHAT') or DEFAULT_TEST_CHAT)
    chat_dir = chat_dir.expanduser().resolve()
    validate_materials(chat_dir)
    configured = args.out or os.environ.get('MINA_ARTIFACTS')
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
        out = Path(tempfile.mkdtemp(prefix='memory-transfer-', dir=artifacts))
        execute(args.apk, out, serial, avd, chat_dir)


if __name__ == '__main__':
    main()

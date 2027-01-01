//! 目标角色独立的转交区。单文件快照是唯一提交点；Markdown 和本地匹配视图
//! 均按提交顺序从副本派生，不使用原生记忆的目录、索引或 revision。

use super::clear::ClearBlockReason;
use super::memory::{
    self, MemoryEntry, MemoryScope, MemorySnapshot, MemorySourceKind, UserCorrectionAction,
};
use super::memory_store::{
    dir_sync, write_file_atomic, MemoryClearOutcome, MemoryCommit, MemoryUnavailableReason as Error,
};
use super::memory_transfer::{self, Source, TransferCopy};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferSnapshot {
    version: u32,
    pub role_id: u64,
    pub revision: u64,
    pub copies: Vec<TransferCopy>,
}

impl TransferSnapshot {
    fn empty(role_id: u64) -> Self {
        Self {
            version: VERSION,
            role_id,
            revision: 0,
            copies: vec![],
        }
    }

    fn valid(&self, role_id: u64) -> bool {
        let mut ids = HashSet::new();
        self.version == VERSION
            && self.role_id == role_id
            && (self.revision != 0 || self.copies.is_empty())
            && self.copies.iter().all(|copy| {
                let e = &copy.entry;
                memory_transfer::valid_copy_id(&e.id)
                    && ids.insert(&e.id)
                    && e.scope == MemoryScope::Transfer
                    && e.source.kind == MemorySourceKind::Transfer
                    && e.source.refs.is_empty()
                    && memory::validate_entry_fields(e).is_ok()
            })
    }

    /// 仅测试保留的旧批量投影：事实、来源可确认且链有效返回 Some；非事实返回 None。
    /// #32 选取请使用 `selection_projections`，避免把已移除/已纠正误记为来源无法确认。
    #[cfg(test)]
    pub fn projections(&self, holder: u64) -> Vec<Option<(&MemoryEntry, String, String)>> {
        self.copies
            .iter()
            .map(|copy| copy.projection(holder))
            .collect()
    }

    /// #32 选取投影：非事实副本（retracted/removed）返回 Some，保留原 state 供 #32 记
    /// Corrected/Removed；事实但来源不可确认或链无效返回 None；holder 不符时全部 None。
    /// 与 `context_selection::TransferProjection` 的 `(entry, 来源标签, 完整链)` 形状一致。
    pub fn selection_projections(
        &self,
        holder: u64,
    ) -> Vec<Option<(&MemoryEntry, String, String)>> {
        if self.role_id != holder {
            return vec![None; self.copies.len()];
        }
        self.copies
            .iter()
            .map(|copy| copy.selection_projection(holder))
            .collect()
    }
}

/// #32/#33 有效记忆组合：原生与转交必须同时可用；任一侧不可用、转交锁定或组合修订号
/// 溢出时返回 None。调用方必须走 native=None、transfers=[] 的有效记忆不可用路径，
/// 不得只保留原生半套视图或回退旧转交快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveMemory<'a> {
    pub native: &'a MemorySnapshot,
    pub native_revision: u64,
    pub transfers: Vec<Option<(&'a MemoryEntry, String, String)>>,
    pub memory_revision: u64,
}

/// 组合当前角色的有效记忆。`transfer` 为 None 表示转交区不可读、待查锁定或清除未完成；
/// 任一侧不可用即整体不可用（fail-closed），不得只保留原生或回退旧快照。
pub fn effective_memory<'a>(
    native: Option<&'a MemorySnapshot>,
    transfer: Option<&'a TransferSnapshot>,
    holder: u64,
) -> Option<EffectiveMemory<'a>> {
    let native = native?;
    let transfer = transfer?;
    if transfer.role_id != holder {
        return None;
    }
    Some(EffectiveMemory {
        native,
        native_revision: native.native_revision,
        transfers: transfer.selection_projections(holder),
        memory_revision: memory::combined_memory_revision(
            native.memory_revision,
            transfer.revision,
        )?,
    })
}

// 仅在替换结果不明时锁住该接收方。保存提交前后两种精确状态；重查不补写。
struct Pending {
    batch_id: Option<String>,
    before: TransferSnapshot,
    after: TransferSnapshot,
}

pub struct TransferStore {
    root: PathBuf,
    pending: HashMap<u64, Pending>,
    // 清除已开始但尚未完成：保持不可读、不可更正/删除/新写入，直到重试成功。
    clearing: HashSet<u64>,
    // 目标清除作废的待查批次：重新检查只报告未保留，不重写。
    discarded: HashMap<u64, Option<String>>,
    #[cfg(test)]
    fault: Option<TransferFault>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferFault {
    ParentSync,
    Write,
    Sync,
    Recheck,
    ClearSync,
}

#[cfg(test)]
impl TransferStore {
    /// 控制器主机测试注入：ParentSync/Write 触发 NotCommitted，Sync/Recheck 触发 Unknown，
    /// ClearSync 触发清除 Incomplete。生产构建不存在该入口。
    pub(crate) fn set_fault_for_test(&mut self, fault: Option<TransferFault>) {
        self.fault = fault;
    }
}

/// 不把异常、目录或符号链接当成缺失的普通文件。
fn present(path: &Path, directory: bool) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(m) if if directory { m.is_dir() } else { m.is_file() } => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Storage),
    }
}

/// 仅尽力读取旧修订号，用于清除损坏、版本过新或不可读的普通文件时仍推进修订号。
fn best_effort_revision(path: &Path) -> u64 {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("revision")?.as_u64())
        .unwrap_or(0)
}

impl TransferStore {
    /// 传入应用已存在的 no_backup 根目录，每个控制器只持有一个实例，串行调用。
    pub fn new(no_backup: &Path) -> Self {
        Self {
            root: no_backup.join("transfers"),
            pending: HashMap::new(),
            clearing: HashSet::new(),
            discarded: HashMap::new(),
            #[cfg(test)]
            fault: None,
        }
    }

    fn file(&self, role: u64) -> PathBuf {
        self.root.join(format!("role-{role}.json"))
    }

    fn prepare(&self) -> Result<(), Error> {
        let parent = self.root.parent().ok_or(Error::Storage)?;
        if !present(parent, true)? {
            return Err(Error::Storage);
        }
        if !present(&self.root, true)? {
            fs::create_dir(&self.root).map_err(|_| Error::Storage)?;
        }
        // 上次首次建目录可能在父目录同步前失败；重试时也必须同步。
        #[cfg(test)]
        if self.fault == Some(TransferFault::ParentSync) {
            return Err(Error::Storage);
        }
        dir_sync(parent).then_some(()).ok_or(Error::Storage)
    }

    fn read(&self, role: u64) -> Result<TransferSnapshot, Error> {
        let path = self.file(role);
        if !present(self.root.parent().ok_or(Error::Storage)?, true)? {
            return Err(Error::Storage);
        }
        if !present(&self.root, true)? || !present(&path, false)? {
            return Ok(TransferSnapshot::empty(role));
        }
        let bytes = fs::read(path).map_err(|_| Error::Storage)?;
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let header: Header = serde_json::from_slice(&bytes).map_err(|_| Error::Corrupt)?;
        if header.version > VERSION {
            return Err(Error::Newer);
        }
        let snapshot: TransferSnapshot =
            serde_json::from_slice(&bytes).map_err(|_| Error::Corrupt)?;
        // 链冲突保留原样供查看/移除；projection 和 candidate 逐条拒绝，不追溯源。
        if !snapshot.valid(role) {
            return Err(Error::Corrupt);
        }
        Ok(snapshot)
    }

    /// 待查批次锁定或清除未完成时，目标转交区不可读、不可更正/删除/新写入。
    pub fn locked(&self, role: u64) -> bool {
        self.pending.contains_key(&role) || self.clearing.contains(&role)
    }

    /// 读取已提交转交区；待查锁定或清除未完成时返回 Storage。调用方必须走有效记忆
    /// 不可用路径，不得回退到旧快照。
    pub fn load(&self, role: u64) -> Result<TransferSnapshot, Error> {
        if self.locked(role) {
            return Err(Error::Storage);
        }
        let snapshot = self.read(role)?;
        // 未提交的临时文件永远不是恢复来源。
        let tmp = self.file(role).with_extension("json.tmp");
        if present(&tmp, false)? {
            fs::remove_file(tmp).map_err(|_| Error::Storage)?;
        }
        Ok(snapshot)
    }

    pub fn role_clear_block(&self, role: u64) -> Option<ClearBlockReason> {
        match self.read(role) {
            Ok(_) => None,
            Err(Error::Newer) => Some(ClearBlockReason::UnsupportedVersion),
            Err(_) => Some(ClearBlockReason::Storage),
        }
    }

    /// 仅接受 Batch::confirm 本次返回的新副本；revision 取确认时复核过的目标转交区。
    pub fn append(
        &mut self,
        role: u64,
        revision: u64,
        batch: &str,
        copies: Vec<TransferCopy>,
    ) -> MemoryCommit {
        let Ok(before) = self.load(role) else {
            return MemoryCommit::NotCommitted;
        };
        if revision != before.revision
            || copies.is_empty()
            || batch.trim().is_empty()
            || before
                .copies
                .iter()
                .any(|c| c.origin.chain.last().is_some_and(|h| h.batch_id == batch))
        {
            return MemoryCommit::NotCommitted;
        }
        let mut after = before.clone();
        let last = copies[0].origin.chain.last().cloned();
        for copy in copies {
            let Some(hop) = copy.origin.chain.last() else {
                return MemoryCommit::NotCommitted;
            };
            if !Source::Received(&copy).candidate(role)
                || copy.entry.version != 1
                || copy.corrected_here
                || !copy.entry.links.is_empty()
                || hop.batch_id != batch
                || last.as_ref().is_none_or(|first| {
                    first.from != hop.from
                        || first.to != hop.to
                        || first.transferred_at != hop.transferred_at
                })
                || after
                    .copies
                    .iter()
                    .any(|existing| copy.duplicate_of(existing).is_some() && existing.valid(role))
            {
                return MemoryCommit::NotCommitted;
            }
            after.copies.push(copy);
        }
        self.commit(before, after, Some(batch.into()))
    }

    pub fn correct(
        &mut self,
        role: u64,
        revision: u64,
        id: &str,
        action: UserCorrectionAction,
        replacement: Option<(&str, &str)>,
        end_time: Option<&str>,
        now: &str,
    ) -> MemoryCommit {
        let Ok(before) = self.load(role) else {
            return MemoryCommit::NotCommitted;
        };
        if before.revision != revision {
            return MemoryCommit::NotCommitted;
        }
        let mut after = before.clone();
        let Some(copy) = after.copies.iter_mut().find(|c| c.entry.id == id) else {
            return MemoryCommit::NotCommitted;
        };
        let Ok((old, new)) = memory_transfer::correct(copy, action, replacement, end_time, now)
        else {
            return MemoryCommit::NotCommitted;
        };
        *copy = old;
        if let Some(new) = new {
            after.copies.push(new);
        }
        self.commit(before, after, None)
    }

    fn commit(
        &mut self,
        before: TransferSnapshot,
        mut after: TransferSnapshot,
        batch_id: Option<String>,
    ) -> MemoryCommit {
        let role = before.role_id;
        let Some(revision) = before.revision.checked_add(1) else {
            return MemoryCommit::NotCommitted;
        };
        after.revision = revision;
        if !after.valid(role) || self.prepare().is_err() {
            return MemoryCommit::NotCommitted;
        }
        let Ok(bytes) = serde_json::to_vec(&after) else {
            return MemoryCommit::NotCommitted;
        };
        #[cfg(test)]
        if self.fault == Some(TransferFault::Write) {
            return MemoryCommit::NotCommitted;
        }
        if write_file_atomic(&self.file(role), &bytes).is_err() {
            return MemoryCommit::NotCommitted;
        }
        // 唯一替换点之后，任何同步或读回失败都不能声称未写入。
        self.pending.insert(
            role,
            Pending {
                batch_id,
                before,
                after,
            },
        );
        #[cfg(test)]
        if self.fault == Some(TransferFault::Sync) {
            return MemoryCommit::Unknown;
        }
        self.resolve(role)
    }

    /// 批次和更正分别用 Some(批次号) / None；旧回调不能解除另一批的锁。
    pub fn recheck(&mut self, role: u64, batch: Option<&str>) -> MemoryCommit {
        // 清除未完成时不得从缓存 before/after 猜测，也不得提前报告未保留。
        if self.clearing.contains(&role) {
            return MemoryCommit::Unknown;
        }
        if self
            .pending
            .get(&role)
            .is_some_and(|p| p.batch_id.as_deref() == batch)
        {
            return self.resolve(role);
        }
        if self
            .discarded
            .get(&role)
            .is_some_and(|discarded| discarded.as_deref() == batch)
        {
            return MemoryCommit::NotCommitted;
        }
        MemoryCommit::Unknown
    }

    fn resolve(&mut self, role: u64) -> MemoryCommit {
        #[cfg(test)]
        if self.fault == Some(TransferFault::Recheck) {
            return MemoryCommit::Unknown;
        }
        if present(&self.root, true) != Ok(true) || !dir_sync(&self.root) {
            return MemoryCommit::Unknown;
        }
        let Ok(actual) = self.read(role) else {
            return MemoryCommit::Unknown;
        };
        let pending = &self.pending[&role];
        let result = if actual == pending.after {
            MemoryCommit::Committed {
                memory_revision: actual.revision,
            }
        } else if actual == pending.before {
            MemoryCommit::NotCommitted
        } else {
            return MemoryCommit::Unknown;
        };
        self.pending.remove(&role);
        result
    }

    /// 只在 #27 已冻结范围并可靠写入清除标记后调用。作废待查批次；空快照仅保留
    /// 修订号和角色号，使清除前的转交或更正不能凭旧 revision 写回。失败时保持锁定
    /// 与不可读，直到重试成功；每次重试都会推进 revision。
    pub fn clear_role(&mut self, role: u64) -> MemoryClearOutcome {
        if let Some(pending) = self.pending.remove(&role) {
            self.discarded.insert(role, pending.batch_id);
        }
        self.clearing.insert(role);
        if self.clear(role).is_ok() {
            self.clearing.remove(&role);
            MemoryClearOutcome::Cleared
        } else {
            MemoryClearOutcome::Incomplete
        }
    }

    /// 只在 #27 已冻结范围并可靠写入清除标记后调用。无论转交区是否为空都推进修订号，
    /// 使清除前的预览不能凭旧 revision 写回；损坏、版本过新或不可读的普通文件也覆盖为
    /// 空快照，符号链接、目录与父目录异常仍视为未完成。
    fn clear(&self, role: u64) -> Result<(), Error> {
        let path = self.file(role);
        let parent = self.root.parent().ok_or(Error::Storage)?;
        if !present(parent, true)? {
            return Err(Error::Storage);
        }
        let old_revision = if present(&self.root, true)? {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => 0,
                Ok(metadata) if metadata.is_file() => best_effort_revision(&path),
                _ => return Err(Error::Storage),
            }
        } else {
            0
        };
        self.prepare()?;
        let tmp = path.with_extension("json.tmp");
        if present(&tmp, false)? {
            fs::remove_file(tmp).map_err(|_| Error::Storage)?;
        }
        let mut empty = TransferSnapshot::empty(role);
        empty.revision = old_revision.checked_add(1).ok_or(Error::Storage)?;
        let bytes = serde_json::to_vec(&empty).map_err(|_| Error::Storage)?;
        write_file_atomic(&path, &bytes).map_err(|_| Error::Storage)?;
        #[cfg(test)]
        if self.fault == Some(TransferFault::ClearSync) {
            return Err(Error::Storage);
        }
        dir_sync(&self.root).then_some(()).ok_or(Error::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::super::memory_transfer::{tests::native, Batch, Role};
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicU64, Ordering};
    use MemoryClearOutcome::{Cleared, Incomplete};
    use MemoryCommit::{Committed, NotCommitted, Unknown};

    const SENT: &str = "2026-12-22T15:10:20Z";
    const NOW: &str = "2026-12-23T15:10:20Z";
    const CREATED: &str = "2026-12-20T09:00:00Z";
    const LATER: &str = "2026-12-23T09:00:00Z";
    const FORWARD: &str = "2026-12-24T09:00:00Z";
    const CONTINUE: &str = "2026-12-25T09:00:00Z";

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "mina-transfers-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn store(&self) -> TransferStore {
            TransferStore::new(&self.0)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn role(id: u64) -> Role {
        Role {
            id,
            name: format!("角色{id}"),
        }
    }

    fn source_entry(title: &str, body: &str, tag: &str) -> MemoryEntry {
        let mut entry = native();
        entry.title = title.into();
        entry.body = body.into();
        entry.tags = vec![tag.into()];
        entry
    }

    fn copies(to: u64, batch_id: &str) -> Vec<TransferCopy> {
        let a = native();
        let mut b = a.clone();
        b.id = "m_123".into();
        b.title = "绿茶".into();
        b.body = "你喜欢喝绿茶。".into();
        let batch = Batch {
            from: &role(0),
            to: &role(to),
            at: SENT,
            id: batch_id,
        };
        let selected = [
            (Source::Native(&a), "t_1".into()),
            (Source::Native(&b), "t_2".into()),
        ];
        let preview = batch.preview(&selected, &[]).unwrap();
        batch.confirm(&preview, &selected, &[]).unwrap()
    }

    #[test]
    fn restart_preserves_only_selected_transfer_fields_and_ignores_tmp() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert!(store.load(1).unwrap().copies.is_empty());
        assert!(!store.root.exists());
        let expected = copies(1, "one");
        assert_eq!(
            store.append(1, 0, "one", expected.clone()),
            Committed { memory_revision: 1 }
        );
        let file = store.file(1);
        let text = fs::read_to_string(&file).unwrap();
        for forbidden in [
            "未选事项",
            "m_abc",
            "m_def",
            "fingerprint",
            "message_id",
            "organize",
            "detail",
        ] {
            assert!(!text.contains(forbidden));
        }
        assert!(text.contains("\"scope\":\"transfer\""));
        assert!(text.contains("\"kind\":\"transfer\""));
        let stale = file.with_extension("json.tmp");
        fs::write(&stale, b"unfinished").unwrap();
        let loaded = tmp.store().load(1).unwrap();
        assert!(loaded.copies == expected);
        assert!(!stale.exists());
        assert!(loaded.copies[0].markdown(1).unwrap().contains("乌龙茶"));
        assert!(store.load(0).unwrap().copies.is_empty());
        assert!(!tmp.0.join("memory").exists());
    }

    #[test]
    fn projections_follow_transfer_order_and_hide_invalid_or_removed_copies() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let loaded = store.load(1).unwrap();
        let views = loaded.projections(1);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].as_ref().unwrap().0.id, "t_1");
        assert_eq!(views[1].as_ref().unwrap().0.id, "t_2");
        assert!(views
            .iter()
            .all(|view| view.as_ref().unwrap().1.contains("迁移")));
        assert!(loaded.projections(2).iter().all(Option::is_none));
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            Committed { memory_revision: 2 }
        );
        let loaded = store.load(1).unwrap();
        let views = loaded.projections(1);
        assert!(views[0].is_none());
        assert_eq!(views[1].as_ref().unwrap().0.id, "t_2");
    }

    #[test]
    fn effective_memory_fails_closed_and_preserves_none_projections() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let transfer = store.load(1).unwrap();
        let mut native = MemorySnapshot::empty();
        native.memory_revision = 2;
        native.native_revision = 7;
        let effective = effective_memory(Some(&native), Some(&transfer), 1).unwrap();
        assert_eq!(effective.memory_revision, (2u64 << 32) | 1);
        assert_eq!(effective.native_revision, 7);
        assert_eq!(effective.transfers.len(), 2);
        assert!(effective.transfers.iter().all(Option::is_some));

        // 任一侧不可用、持有角色不符或组合修订号溢出都 fail-closed。
        assert!(effective_memory(None, Some(&transfer), 1).is_none());
        assert!(effective_memory(Some(&native), None, 1).is_none());
        assert!(effective_memory(Some(&native), Some(&transfer), 2).is_none());
        let mut overflow = native.clone();
        overflow.memory_revision = u32::MAX as u64 + 1;
        assert!(effective_memory(Some(&overflow), Some(&transfer), 1).is_none());
        let mut transfer_overflow = transfer.clone();
        transfer_overflow.revision = u32::MAX as u64 + 1;
        assert!(effective_memory(Some(&native), Some(&transfer_overflow), 1).is_none());

        // 来源无法确认的副本保留为 None，交给 #32 记入未选入/来源无法确认。
        let mut unverified = transfer.clone();
        unverified.copies[0].entry.source.verified = false;
        let effective = effective_memory(Some(&native), Some(&unverified), 1).unwrap();
        assert!(effective.transfers[0].is_none());
        assert!(effective.transfers[1].is_some());

        // effective_memory 使用 selection_projections：非事实保留状态，事实来源不可确认仍为 None。
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            Committed { memory_revision: 2 }
        );
        let removed = store.load(1).unwrap();
        let effective = effective_memory(Some(&native), Some(&removed), 1).unwrap();
        assert_eq!(
            effective.transfers[0].as_ref().unwrap().0.state,
            memory::MemoryState::Removed
        );
        assert!(effective.transfers[1].is_some());
    }

    #[test]
    fn selection_projections_keep_non_fact_and_hide_unconfirmed_or_invalid_facts() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let loaded = store.load(1).unwrap();
        assert!(loaded.projections(1).iter().all(Option::is_some));
        assert!(loaded.selection_projections(1).iter().all(Option::is_some));
        assert!(loaded.projections(2).iter().all(Option::is_none));
        assert!(loaded.selection_projections(2).iter().all(Option::is_none));

        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            Committed { memory_revision: 2 }
        );
        assert_eq!(
            store.correct(1, 2, "t_2", UserCorrectionAction::Mistaken, None, None, NOW),
            Committed { memory_revision: 3 }
        );
        let loaded = store.load(1).unwrap();
        assert!(loaded.projections(1).iter().all(Option::is_none));
        let selection = loaded.selection_projections(1);
        assert_eq!(selection.len(), 2);
        assert_eq!(
            selection[0].as_ref().unwrap().0.state,
            memory::MemoryState::Removed
        );
        assert_eq!(
            selection[1].as_ref().unwrap().0.state,
            memory::MemoryState::Retracted
        );
        // 错误持有角色即使是非事实副本也全部 None。
        assert!(loaded.selection_projections(2).iter().all(Option::is_none));

        // 事实但来源不可确认：None。
        let mut unverified_source = native();
        unverified_source.source.verified = false;
        let batch = Batch {
            from: &role(0),
            to: &role(1),
            at: SENT,
            id: "unverified",
        };
        let selected = [(Source::Native(&unverified_source), "t_u".into())];
        let preview = batch.preview(&selected, &[]).unwrap();
        let unverified = batch.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(
            store.append(1, 3, "unverified", unverified),
            Committed { memory_revision: 4 }
        );
        let loaded = store.load(1).unwrap();
        assert!(loaded.projections(1)[2].is_none());
        assert!(loaded.selection_projections(1)[2].is_none());

        // 事实但链无效：旧 projections 与 selection_projections 都 None。
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let mut invalid = store.load(1).unwrap();
        invalid.copies[0].origin.chain.clear();
        assert!(invalid.projections(1)[0].is_none());
        assert!(invalid.selection_projections(1)[0].is_none());
    }

    #[test]
    fn test_fault_setter_covers_controller_failure_modes() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.set_fault_for_test(Some(TransferFault::ParentSync));
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        store.set_fault_for_test(Some(TransferFault::Write));
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        store.set_fault_for_test(None);
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        store.set_fault_for_test(Some(TransferFault::Sync));
        assert_eq!(store.append(2, 0, "two", copies(2, "two")), Unknown);
        store.set_fault_for_test(None);
        assert_eq!(
            store.recheck(2, Some("two")),
            Committed { memory_revision: 1 }
        );
        store.set_fault_for_test(Some(TransferFault::Sync));
        assert_eq!(
            store.correct(2, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            Unknown
        );
        store.set_fault_for_test(Some(TransferFault::Recheck));
        assert_eq!(store.recheck(2, None), Unknown);
        store.set_fault_for_test(None);
        assert_eq!(store.recheck(2, None), Committed { memory_revision: 2 });
        store.set_fault_for_test(Some(TransferFault::ClearSync));
        assert_eq!(store.clear_role(2), Incomplete);
        store.set_fault_for_test(None);
        assert_eq!(store.clear_role(2), Cleared);
    }

    #[test]
    fn pending_and_clear_on_one_role_never_affect_another_role() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.set_fault_for_test(Some(TransferFault::Sync));
        assert_eq!(store.append(1, 0, "ab", copies(1, "ab")), Unknown);
        store.set_fault_for_test(None);
        // A→C 写入与读取不受 A→B 结果不明锁定影响。
        assert_eq!(
            store.append(2, 0, "ac", copies(2, "ac")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
        assert!(store.locked(1));
        assert_eq!(store.load(1).err(), Some(Error::Storage));

        let batch = Batch {
            from: &role(2),
            to: &role(0),
            at: SENT,
            id: "a-owned",
        };
        let selected = [(Source::Native(&native()), "t_a".into())];
        let preview = batch.preview(&selected, &[]).unwrap();
        let owned = batch.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(
            store.append(0, 0, "a-owned", owned),
            Committed { memory_revision: 1 }
        );
        let b_file = fs::read(store.file(1)).unwrap();
        let c_file = fs::read(store.file(2)).unwrap();
        assert_eq!(store.clear_role(0), Cleared);
        assert_eq!(fs::read(store.file(1)).unwrap(), b_file);
        assert_eq!(fs::read(store.file(2)).unwrap(), c_file);
        assert!(store.locked(1));
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
        assert_eq!(
            store.recheck(1, Some("ab")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(store.load(1).unwrap().copies.len(), 2);
    }

    #[test]
    fn two_pending_roles_recheck_and_clear_independently() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.set_fault_for_test(Some(TransferFault::Sync));
        assert_eq!(store.append(1, 0, "ab", copies(1, "ab")), Unknown);
        store.set_fault_for_test(Some(TransferFault::Sync));
        assert_eq!(store.append(2, 0, "ac", copies(2, "ac")), Unknown);
        store.set_fault_for_test(None);
        assert!(store.locked(1) && store.locked(2));
        assert_eq!(
            store.recheck(1, Some("ab")),
            Committed { memory_revision: 1 }
        );
        assert!(!store.locked(1));
        assert!(store.locked(2));
        assert_eq!(store.load(1).unwrap().copies.len(), 2);
        assert_eq!(store.load(2).err(), Some(Error::Storage));
        assert_eq!(store.clear_role(1), Cleared);
        assert!(store.locked(2));
        assert_eq!(
            store.recheck(2, Some("ac")),
            Committed { memory_revision: 1 }
        );
        assert!(!store.locked(2));
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
    }

    #[test]
    fn clearing_every_role_removes_all_transfer_content() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        for role in 1..=3 {
            assert_eq!(
                store.append(role, 0, "one", copies(role, "one")),
                Committed { memory_revision: 1 }
            );
        }
        for role in 1..=3 {
            assert_eq!(store.clear_role(role), Cleared);
            assert!(store.load(role).unwrap().copies.is_empty());
        }
        for role in 1..=3 {
            let loaded = store.load(role).unwrap();
            assert_eq!(loaded.revision, 2);
            assert!(loaded.copies.is_empty());
        }
    }

    #[test]
    fn mixed_native_and_received_sources_share_batch_and_continue_transfer() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        let roles = [
            Role {
                id: 0,
                name: "小满".into(),
            },
            Role {
                id: 1,
                name: "阿禾".into(),
            },
            Role {
                id: 2,
                name: "阿星".into(),
            },
            Role {
                id: 3,
                name: "阿远".into(),
            },
            Role {
                id: 4,
                name: "阿明".into(),
            },
        ];
        let b_native = native();
        let a_source = source_entry("去公园", "2026/12/20 去河边/公园", "河边");
        let c_source = source_entry("喜欢绿茶", "你喜欢喝绿茶。", "绿茶");
        let ab = Batch {
            from: &roles[0],
            to: &roles[1],
            at: SENT,
            id: "ab",
        }
        .preview(&[(Source::Native(&a_source), "t_ab".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        let cb = Batch {
            from: &roles[2],
            to: &roles[1],
            at: SENT,
            id: "cb",
        }
        .preview(&[(Source::Native(&c_source), "t_cb".into())], &[])
        .unwrap()
        .remove(0)
        .copy;
        let (ab_corrected, _) = memory_transfer::correct(
            &ab,
            UserCorrectionAction::Changed,
            None,
            Some("上周"),
            LATER,
        )
        .unwrap();
        assert!(ab_corrected.corrected_here);

        let mixed = Batch {
            from: &roles[1],
            to: &roles[3],
            at: FORWARD,
            id: "mixed",
        };
        let selected = [
            (Source::Native(&b_native), "t_b".into()),
            (Source::Received(&ab_corrected), "t_a".into()),
            (Source::Received(&cb), "t_c".into()),
        ];
        let preview = mixed.preview(&selected, &[]).unwrap();
        assert!(preview.iter().all(|row| row.duplicate.is_none()));
        let copies = mixed.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(copies.len(), 3);
        assert_eq!(
            store.append(3, 0, "mixed", copies),
            Committed { memory_revision: 1 }
        );
        let loaded = store.load(3).unwrap();
        assert_eq!(loaded.copies.len(), 3);
        assert!(loaded.projections(3).iter().all(Option::is_some));
        assert!(loaded.selection_projections(3).iter().all(Option::is_some));
        for copy in &loaded.copies {
            assert_eq!(copy.origin.transferred_from.id, 1);
            let hop = copy.origin.chain.last().unwrap();
            assert_eq!((hop.from.id, hop.to.id), (1, 3));
            assert_eq!(hop.transferred_at, FORWARD);
            assert_eq!(hop.batch_id, "mixed");
            assert_eq!(hop.to, roles[3]);
        }
        let b_copy = &loaded.copies[0];
        assert_eq!(b_copy.origin.original_role.id, 1);
        assert_eq!(b_copy.origin.chain.len(), 1);
        assert_eq!(
            b_copy.origin.chain[0].attribution,
            memory_transfer::Attribution::Transfer
        );
        let a_copy = &loaded.copies[1];
        assert_eq!(a_copy.origin.original_role.id, 0);
        assert_eq!(a_copy.origin.chain.len(), 2);
        assert_eq!(a_copy.origin.chain[0].batch_id, "ab");
        assert_eq!(
            a_copy.origin.chain[1].attribution,
            memory_transfer::Attribution::CorrectedTransfer
        );
        assert_eq!(a_copy.entry.recorded_at, LATER);
        assert_eq!(a_copy.origin.original_recorded_at, CREATED);
        let c_copy = &loaded.copies[2];
        assert_eq!(c_copy.origin.original_role.id, 2);
        assert_eq!(c_copy.origin.chain.len(), 2);
        assert_eq!(c_copy.origin.chain[0].batch_id, "cb");
        assert_eq!(
            c_copy.origin.chain[1].attribution,
            memory_transfer::Attribution::Transfer
        );

        // 继续转交：D→E 保留 A→B→D→E 完整链与原始形成时间。
        let continue_batch = Batch {
            from: &roles[3],
            to: &roles[4],
            at: CONTINUE,
            id: "continue",
        };
        let selected = [(Source::Received(&loaded.copies[1]), "t_e".into())];
        let preview = continue_batch.preview(&selected, &[]).unwrap();
        let forwarded = continue_batch.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(
            store.append(4, 0, "continue", forwarded),
            Committed { memory_revision: 1 }
        );
        let final_copy = &store.load(4).unwrap().copies[0];
        assert_eq!(final_copy.origin.original_role.id, 0);
        assert_eq!(final_copy.origin.transferred_from.id, 3);
        assert_eq!(final_copy.origin.chain.len(), 3);
        assert_eq!(final_copy.origin.chain[2].from.id, 3);
        assert_eq!(final_copy.origin.chain[2].to.id, 4);
        assert_eq!(
            final_copy.origin.chain[2].attribution,
            memory_transfer::Attribution::Transfer
        );
        assert_eq!(final_copy.entry.recorded_at, LATER);
        assert_eq!(final_copy.origin.original_recorded_at, CREATED);
        assert!(final_copy.projection(4).is_some());

        // 混合来源写入后，重复 B 原生副本全部重复：confirm 返回 None。
        let dup = Batch {
            from: &roles[1],
            to: &roles[3],
            at: "2026-12-26T09:00:00Z",
            id: "dup",
        };
        let selected = [(Source::Native(&b_native), "t_dup".into())];
        let preview = dup.preview(&selected, &loaded.copies).unwrap();
        assert!(preview[0].duplicate.is_some());
        assert!(dup.confirm(&preview, &selected, &loaded.copies).is_none());
    }

    #[test]
    fn batch_ids_and_chains_coexist_and_duplicate_batch_ids_are_rejected() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let existing = store.load(1).unwrap().copies;
        let a_source = source_entry("去公园", "2026/12/20 去河边/公园", "河边");
        let c_source = source_entry("喜欢绿茶", "你喜欢喝绿茶。", "绿茶");
        let batch_two = Batch {
            from: &role(0),
            to: &role(1),
            at: SENT,
            id: "two",
        };
        let selected = [(Source::Native(&a_source), "t_3".into())];
        let preview = batch_two.preview(&selected, &existing).unwrap();
        let two = batch_two.confirm(&preview, &selected, &existing).unwrap();
        assert_eq!(
            store.append(1, 1, "two", two),
            Committed { memory_revision: 2 }
        );
        let existing = store.load(1).unwrap().copies;
        let batch_three = Batch {
            from: &role(2),
            to: &role(1),
            at: LATER,
            id: "three",
        };
        let selected = [(Source::Native(&c_source), "t_4".into())];
        let preview = batch_three.preview(&selected, &existing).unwrap();
        let three = batch_three.confirm(&preview, &selected, &existing).unwrap();
        assert_eq!(
            store.append(1, 2, "three", three),
            Committed { memory_revision: 3 }
        );
        let loaded = store.load(1).unwrap();
        assert_eq!(loaded.copies.len(), 4);
        let batches: Vec<_> = loaded
            .copies
            .iter()
            .map(|copy| copy.origin.chain.last().unwrap().batch_id.as_str())
            .collect();
        assert_eq!(batches, ["one", "one", "two", "three"]);
        assert_ne!(
            loaded.copies[2].origin.original_role.id,
            loaded.copies[3].origin.original_role.id
        );
        assert!(loaded.selection_projections(1).iter().all(Option::is_some));
        let dup = Batch {
            from: &role(0),
            to: &role(1),
            at: SENT,
            id: "one",
        };
        assert!(dup
            .preview(&[(Source::Native(&a_source), "t_5".into())], &loaded.copies)
            .is_none());
        assert_eq!(store.append(1, 3, "one", copies(1, "one")), NotCommitted);
        assert_eq!(store.load(1).unwrap().revision, 3);
    }

    #[test]
    fn unparseable_or_incomplete_json_is_corrupt_or_newer_and_preserved() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let base = serde_json::to_value(store.load(1).unwrap()).unwrap();
        let path = store.file(1);
        let cases: Vec<(&str, fn(&mut Value), Error)> = vec![
            (
                "missing batch_id",
                |v| {
                    v["copies"][0]["origin"]["chain"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("batch_id");
                },
                Error::Corrupt,
            ),
            (
                "missing original_recorded_at",
                |v| {
                    v["copies"][0]["origin"]
                        .as_object_mut()
                        .unwrap()
                        .remove("original_recorded_at");
                },
                Error::Corrupt,
            ),
            (
                "missing attribution",
                |v| {
                    v["copies"][0]["origin"]["chain"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("attribution");
                },
                Error::Corrupt,
            ),
            (
                "missing origin",
                |v| {
                    v["copies"][0].as_object_mut().unwrap().remove("origin");
                },
                Error::Corrupt,
            ),
            (
                "unknown hop field",
                |v| {
                    v["copies"][0]["origin"]["chain"][0]["unexpected"] = Value::Bool(true);
                },
                Error::Corrupt,
            ),
            (
                "unknown snapshot field",
                |v| {
                    v["unexpected"] = Value::Bool(true);
                },
                Error::Corrupt,
            ),
            (
                "newer version",
                |v| {
                    v["version"] = Value::from(2);
                },
                Error::Newer,
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut value = base.clone();
            mutate(&mut value);
            let bytes = serde_json::to_vec(&value).unwrap();
            fs::write(&path, &bytes).unwrap();
            assert_eq!(store.load(1).err(), Some(expected), "{name}");
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
            assert!(store.role_clear_block(1).is_some(), "{name}");
        }
        fs::write(&path, b"{").unwrap();
        assert_eq!(store.load(1).err(), Some(Error::Corrupt));
        assert_eq!(fs::read(&path).unwrap(), b"{");
        let native = MemorySnapshot::empty();
        assert!(effective_memory(Some(&native), None, 1).is_none());
    }

    #[test]
    fn parseable_chain_mismatch_loads_but_rejects_projection_and_can_be_corrected() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        let a_to_b = copies(1, "ab");
        let b_copy = a_to_b[0].clone();
        let batch_bc = Batch {
            from: &role(1),
            to: &role(2),
            at: LATER,
            id: "bc",
        };
        let selected = [(Source::Received(&b_copy), "t_c".into())];
        let preview = batch_bc.preview(&selected, &[]).unwrap();
        let c_copies = batch_bc.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(
            store.append(2, 0, "bc", c_copies),
            Committed { memory_revision: 1 }
        );
        let base = serde_json::to_value(store.load(2).unwrap()).unwrap();
        let path = store.file(2);
        let cases: Vec<(&str, fn(&mut Value))> = vec![
            ("transferred_from", |v| {
                v["copies"][0]["origin"]["transferred_from"]["id"] = Value::from(99);
            }),
            ("original_source_verified", |v| {
                v["copies"][0]["origin"]["original_source_verified"] = Value::Bool(false);
            }),
            ("last_to", |v| {
                v["copies"][0]["origin"]["chain"][1]["to"]["id"] = Value::from(99);
            }),
            ("time_order", |v| {
                v["copies"][0]["origin"]["chain"][1]["transferred_at"] =
                    Value::from("2026-12-20T09:00:00Z");
            }),
            ("cycle", |v| {
                v["copies"][0]["origin"]["chain"][1]["to"]["id"] = Value::from(0);
            }),
            ("label", |v| {
                v["copies"][0]["entry"]["source"]["label"] = Value::from("另一个标签");
            }),
        ];
        for (name, mutate) in cases {
            let mut value = base.clone();
            mutate(&mut value);
            let bytes = serde_json::to_vec(&value).unwrap();
            fs::write(&path, &bytes).unwrap();
            let loaded = store
                .load(2)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(loaded.revision, 1, "{name}");
            assert!(!Source::Received(&loaded.copies[0]).candidate(2), "{name}");
            assert!(loaded.copies[0].projection(2).is_none(), "{name}");
            assert!(loaded.selection_projections(2)[0].is_none(), "{name}");
            let origin_before = serde_json::to_value(&loaded.copies[0].origin).unwrap();
            assert_eq!(
                store.correct(2, 1, "t_c", UserCorrectionAction::Remove, None, None, NOW),
                Committed { memory_revision: 2 },
                "{name}"
            );
            let after = store.load(2).unwrap();
            assert_eq!(after.revision, 2, "{name}");
            assert_eq!(
                after.copies[0].entry.state,
                memory::MemoryState::Removed,
                "{name}"
            );
            assert_eq!(
                serde_json::to_value(&after.copies[0].origin).unwrap(),
                origin_before,
                "{name}"
            );
            assert!(after.projections(2)[0].is_none(), "{name}");
            assert!(after.selection_projections(2)[0].is_some(), "{name}");
        }
    }

    #[test]
    fn clear_incomplete_keeps_role_locked_unavailable_and_other_roles_intact() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(
            store.append(2, 0, "two", copies(2, "two")),
            Committed { memory_revision: 1 }
        );
        let other = fs::read(store.file(2)).unwrap();
        store.fault = Some(TransferFault::ClearSync);
        assert_eq!(store.clear_role(1), Incomplete);
        assert!(store.locked(1));
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        assert_eq!(store.append(1, 1, "two", copies(1, "two")), NotCommitted);
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            NotCommitted
        );
        assert_eq!(fs::read(store.file(2)).unwrap(), other);
        assert!(!store.locked(2));
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
        store.fault = None;
        assert_eq!(store.clear_role(1), Cleared);
        assert!(!store.locked(1));
        let clean = store.load(1).unwrap();
        assert_eq!(clean.revision, 3);
        assert!(clean.copies.is_empty());
        assert_eq!(fs::read(store.file(2)).unwrap(), other);
    }

    #[test]
    fn unknown_batch_and_incomplete_clear_stay_locked_until_retry_succeeds() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        store.fault = Some(TransferFault::ClearSync);
        assert_eq!(store.clear_role(1), Incomplete);
        assert!(store.locked(1));
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        // 清除未完成时重查不得从缓存猜测，也不得提前报告未保留。
        assert_eq!(store.recheck(1, Some("one")), Unknown);
        assert_eq!(store.recheck(1, None), Unknown);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        store.fault = None;
        assert_eq!(store.clear_role(1), Cleared);
        assert!(!store.locked(1));
        assert_eq!(store.recheck(1, Some("one")), NotCommitted);
        let clean = store.load(1).unwrap();
        assert_eq!(clean.revision, 3);
        assert!(clean.copies.is_empty());
        assert_eq!(store.append(1, 2, "late", copies(1, "late")), NotCommitted);
    }

    #[test]
    fn recheck_reads_storage_instead_of_trusting_cached_after() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        store.fault = None;
        // 存储实际仍是未提交前的空快照；不能因内存缓存了 after 就报成功。
        fs::write(
            store.file(1),
            b"{\"version\":1,\"role_id\":1,\"revision\":0,\"copies\":[]}",
        )
        .unwrap();
        assert_eq!(store.recheck(1, Some("one")), NotCommitted);
        assert!(!store.locked(1));
        assert!(store.load(1).unwrap().copies.is_empty());
    }

    #[test]
    fn parent_sync_and_pre_rename_failures_never_commit_or_replace_old_data() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::ParentSync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        assert!(!store.file(1).exists());
        store.fault = None;
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let saved = fs::read(store.file(1)).unwrap();
        store.fault = Some(TransferFault::Write);
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            NotCommitted
        );
        assert_eq!(fs::read(store.file(1)).unwrap(), saved);
        assert!(!store.locked(1));
        store.fault = None;
        let mut wrong = copies(2, "two");
        wrong[1].entry.scope = MemoryScope::Core;
        assert_eq!(store.append(2, 0, "two", wrong), NotCommitted);
        let mut wrong = copies(2, "two");
        wrong[1].entry.source.kind = MemorySourceKind::UserCorrection;
        assert_eq!(store.append(2, 0, "two", wrong), NotCommitted);
        assert_eq!(store.append(2, 0, "two", copies(1, "two")), NotCommitted);
        assert!(!store.file(2).exists());
    }

    #[test]
    fn post_rename_failure_locks_only_target_until_exact_batch_is_durable() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        assert!(store.locked(1));
        assert!(store.load(1).is_err());
        assert_eq!(store.recheck(1, Some("wrong")), Unknown);
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            NotCommitted
        );
        assert_eq!(
            store.append(1, 1, "other", copies(1, "other")),
            NotCommitted
        );
        store.fault = Some(TransferFault::Recheck);
        assert_eq!(store.recheck(1, Some("one")), Unknown);
        store.fault = None;
        assert_eq!(
            store.append(2, 0, "two", copies(2, "two")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(store.clear_role(0), Cleared);
        assert!(store.locked(1));
        assert_eq!(
            store.recheck(1, Some("one")),
            Committed { memory_revision: 1 }
        );
        assert!(!store.locked(1));
        assert_eq!(store.load(1).unwrap().copies.len(), 2);
    }

    #[test]
    fn missing_partial_and_conflicting_batches_are_never_rewritten() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        store.fault = None;
        let path = store.file(1);
        assert_eq!(store.recheck(1, None), Unknown);
        assert!(store.locked(1));
        let mut snapshot = store.read(1).unwrap();
        snapshot.copies[0].entry.title = "冲突".into();
        for len in [2, 1] {
            snapshot.copies.truncate(len);
            let bytes = serde_json::to_vec(&snapshot).unwrap();
            fs::write(&path, &bytes).unwrap();
            assert_eq!(store.recheck(1, Some("one")), Unknown);
            assert!(store.locked(1));
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(&path).unwrap();
        assert_eq!(store.recheck(1, Some("one")), NotCommitted);
        assert!(!store.locked(1));
        assert!(!path.exists());
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(store.load(1).unwrap().copies.len(), 2);
    }

    #[test]
    fn clear_discards_unknown_batch_and_temp_even_after_sync_retry() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        let path = store.file(1);
        let stale = path.with_extension("json.tmp");
        fs::copy(&path, &stale).unwrap();
        store.fault = Some(TransferFault::ClearSync);
        assert_eq!(store.clear_role(1), Incomplete);
        assert!(!stale.exists());
        store.fault = None;
        assert_eq!(store.clear_role(1), Cleared);
        assert!(!store.locked(1));
        assert_eq!(store.recheck(1, Some("one")), NotCommitted);
        assert_eq!(store.recheck(1, Some("other")), Unknown);
        assert_eq!(store.append(1, 1, "late", copies(1, "late")), NotCommitted);
        let clean = tmp.store().load(1).unwrap();
        assert_eq!(clean.revision, 3);
        assert!(clean.copies.is_empty());
        assert!(!fs::read_to_string(&path).unwrap().contains("乌龙茶"));
        assert_eq!(store.clear_role(2), Cleared);
        assert_eq!(store.append(2, 0, "late", copies(2, "late")), NotCommitted);
    }

    #[test]
    fn stale_temp_without_committed_snapshot_is_not_recovered_and_load_removes_it() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.prepare().unwrap();
        let stale = store.file(1).with_extension("json.tmp");
        fs::write(&stale, b"unfinished").unwrap();
        assert!(store.load(1).unwrap().copies.is_empty());
        assert!(!stale.exists());
        assert!(!store.file(1).exists());
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
    }

    #[test]
    fn clearing_one_role_keeps_other_roles_and_advances_even_empty_revision() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(
            store.append(2, 0, "two", copies(2, "two")),
            Committed { memory_revision: 1 }
        );
        let other = fs::read(store.file(2)).unwrap();
        assert_eq!(store.clear_role(1), Cleared);
        assert_eq!(fs::read(store.file(2)).unwrap(), other);
        assert_eq!(store.load(1).unwrap().revision, 2);
        assert!(store.load(1).unwrap().copies.is_empty());
        // 清除前固定 revision 1 的迟到批次必须被拒绝。
        assert_eq!(store.append(1, 1, "late", copies(1, "late")), NotCommitted);
        // 转交区已为空但 revision 非零时，再次清除仍必须推进 revision。
        assert_eq!(store.clear_role(1), Cleared);
        assert_eq!(store.load(1).unwrap().revision, 3);
        assert!(store.load(1).unwrap().copies.is_empty());
        assert_eq!(store.append(1, 2, "late", copies(1, "late")), NotCommitted);
        // 清除后的新预览按新 revision 仍可正常写入。
        assert_eq!(
            store.append(1, 3, "fresh", copies(1, "fresh")),
            Committed { memory_revision: 4 }
        );
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
        let role1 = fs::read(store.file(1)).unwrap();
        assert_eq!(store.clear_role(2), Cleared);
        assert_eq!(fs::read(store.file(1)).unwrap(), role1);
        assert_eq!(store.load(2).unwrap().revision, 2);
    }

    #[test]
    fn target_lock_is_released_only_by_the_matching_recheck() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.fault = Some(TransferFault::Sync);
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), Unknown);
        store.fault = None;
        assert!(store.locked(1) && !store.locked(2));
        assert_eq!(
            store.append(2, 0, "two", copies(2, "two")),
            Committed { memory_revision: 1 }
        );
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            NotCommitted
        );
        assert_eq!(
            store.recheck(1, Some("one")),
            Committed { memory_revision: 1 }
        );
        assert!(!store.locked(1));
        store.fault = Some(TransferFault::Sync);
        assert_eq!(
            store.correct(1, 1, "t_1", UserCorrectionAction::Remove, None, None, NOW),
            Unknown
        );
        store.fault = None;
        assert_eq!(store.recheck(1, Some("one")), Unknown);
        assert!(store.locked(1));
        assert_eq!(store.recheck(1, None), Committed { memory_revision: 2 });
        assert!(!store.locked(1));
        let loaded = store.load(1).unwrap();
        assert!(loaded.copies[0].entry.title.is_empty());
        assert_eq!(store.load(2).unwrap().copies.len(), 2);
    }

    #[test]
    fn real_missing_parent_or_wrong_root_type_blocks_without_creating_data() {
        let tmp = Temp::new();
        let missing = tmp.0.join("missing");
        let mut store = TransferStore::new(&missing);
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        assert_eq!(store.clear_role(1), Incomplete);
        assert!(store.role_clear_block(1).is_some());
        assert!(!missing.exists());

        let tmp = Temp::new();
        let mut store = tmp.store();
        fs::write(&store.root, "不是目录").unwrap();
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        assert_eq!(store.clear_role(1), Incomplete);
        assert_eq!(fs::read_to_string(&store.root).unwrap(), "不是目录");
    }

    #[test]
    fn real_role_file_and_temp_type_anomalies_are_not_treated_as_regular_files() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.prepare().unwrap();
        fs::create_dir(store.file(1)).unwrap();
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
        assert_eq!(store.clear_role(1), Incomplete);
        assert!(store.file(1).is_dir());
        let stale = store.file(2).with_extension("json.tmp");
        fs::create_dir(&stale).unwrap();
        assert_eq!(store.load(2).err(), Some(Error::Storage));
        assert_eq!(store.clear_role(2), Incomplete);
        assert!(stale.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn real_permission_failure_preserves_old_snapshot_and_allows_clear_retry() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let saved = fs::read(store.file(1)).unwrap();
        fs::set_permissions(&store.root, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(store.root.join("probe"), b"x").is_ok() {
            let _ = fs::remove_file(store.root.join("probe"));
            fs::set_permissions(&store.root, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        assert_eq!(store.append(1, 1, "two", copies(1, "two")), NotCommitted);
        assert_eq!(fs::read(store.file(1)).unwrap(), saved);
        assert!(!store.locked(1));
        assert_eq!(store.clear_role(1), Incomplete);
        assert_eq!(fs::read(store.file(1)).unwrap(), saved);
        fs::set_permissions(&store.root, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(store.clear_role(1), Cleared);
        assert_eq!(tmp.store().load(1).unwrap().revision, 2);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_regular_file_blocks_reads_but_clear_overwrites_it() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        let path = store.file(1);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_ok() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            return;
        }
        assert_eq!(store.load(1).err(), Some(Error::Storage));
        assert!(store.role_clear_block(1).is_some());
        assert_eq!(store.append(1, 1, "two", copies(1, "two")), NotCommitted);
        assert_eq!(store.clear_role(1), Cleared);
        let clean = tmp.store().load(1).unwrap();
        assert_eq!(clean.revision, 1);
        assert!(clean.copies.is_empty());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn clear_overwrites_corrupt_newer_and_cross_role_regular_files_after_clear_freeze() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.prepare().unwrap();
        let path = store.file(1);
        let other = store.file(2);
        let other_text = "{\"version\":1,\"role_id\":2,\"revision\":9,\"copies\":[]}";
        fs::write(&other, other_text).unwrap();
        for (text, expected, revision) in [
            ("{\"version\":2}", Error::Newer, 1),
            ("{\"version\":2,\"revision\":9}", Error::Newer, 10),
            ("{", Error::Corrupt, 1),
            (
                "{\"version\":1,\"role_id\":2,\"revision\":5,\"copies\":[]}",
                Error::Corrupt,
                6,
            ),
        ] {
            fs::write(&path, text).unwrap();
            let stale = path.with_extension("json.tmp");
            fs::write(&stale, b"unfinished").unwrap();
            assert_eq!(store.load(1).err(), Some(expected));
            assert!(store.role_clear_block(1).is_some());
            assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            assert_eq!(store.clear_role(1), Cleared);
            assert!(!stale.exists());
            let clean = tmp.store().load(1).unwrap();
            assert_eq!(clean.revision, revision);
            assert!(clean.copies.is_empty());
            assert!(!fs::read_to_string(&path).unwrap().contains("乌龙茶"));
            assert_eq!(fs::read_to_string(&other).unwrap(), other_text);
        }
    }

    #[test]
    fn correction_and_deletion_are_atomic_and_independent_of_downstream_copy() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        assert_eq!(
            store.append(1, 0, "one", copies(1, "one")),
            Committed { memory_revision: 1 }
        );
        store.fault = Some(TransferFault::Sync);
        assert_eq!(
            store.correct(
                1,
                1,
                "t_1",
                UserCorrectionAction::Changed,
                Some(("t_3", "你喜欢喝红茶")),
                None,
                NOW
            ),
            Unknown
        );
        store.fault = None;
        assert_eq!(store.recheck(1, None), Committed { memory_revision: 2 });
        let loaded = tmp.store().load(1).unwrap();
        assert!(!Source::Received(&loaded.copies[0]).candidate(1));
        let batch = Batch {
            from: &role(1),
            to: &role(2),
            id: "two",
            at: NOW,
        };
        let selected = [(Source::Received(&loaded.copies[2]), "t_4".into())];
        let preview = batch.preview(&selected, &[]).unwrap();
        let forwarded = batch.confirm(&preview, &selected, &[]).unwrap();
        assert_eq!(
            store.append(2, 0, "two", forwarded),
            Committed { memory_revision: 1 }
        );
        assert_eq!(
            store.correct(1, 2, "t_3", UserCorrectionAction::Remove, None, None, NOW),
            Committed { memory_revision: 3 }
        );
        assert!(!fs::read_to_string(store.file(1)).unwrap().contains("红茶"));
        assert_eq!(store.clear_role(1), Cleared);
        let downstream = tmp.store().load(2).unwrap();
        assert_eq!(downstream.copies[0].entry.body, "你喜欢喝红茶");
        assert!(downstream.copies[0]
            .projection(2)
            .unwrap()
            .1
            .contains("更正并转交"));
    }

    #[test]
    fn unsupported_corrupt_and_cross_role_files_are_preserved_and_block_writes() {
        let tmp = Temp::new();
        let mut store = tmp.store();
        store.prepare().unwrap();
        let path = store.file(1);
        for (text, expected) in [
            ("{\"version\":2}", Error::Newer),
            ("{", Error::Corrupt),
            (
                "{\"version\":1,\"role_id\":2,\"revision\":1,\"copies\":[]}",
                Error::Corrupt,
            ),
        ] {
            fs::write(&path, text).unwrap();
            assert_eq!(store.load(1).err(), Some(expected));
            assert!(store.role_clear_block(1).is_some());
            assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_root_file_or_temp_never_leads_outside_transfer_area() {
        use std::os::unix::fs::symlink;
        let tmp = Temp::new();
        let mut store = tmp.store();
        let external = tmp.0.join("external");
        fs::write(&external, "保留").unwrap();
        symlink(&tmp.0, &store.root).unwrap();
        assert_eq!(store.clear_role(1), Incomplete);
        fs::remove_file(&store.root).unwrap();
        store.prepare().unwrap();
        for path in [store.file(1), store.file(1).with_extension("json.tmp")] {
            symlink(&external, &path).unwrap();
            assert_eq!(store.load(1).err(), Some(Error::Storage));
            assert_eq!(store.append(1, 0, "one", copies(1, "one")), NotCommitted);
            assert_eq!(store.clear_role(1), Incomplete);
            assert_eq!(fs::read_to_string(&external).unwrap(), "保留");
            fs::remove_file(&path).unwrap();
        }
    }
}

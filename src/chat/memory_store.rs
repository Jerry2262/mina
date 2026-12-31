//! 角色记忆存储：每角色目录的代次快照、原子提交、派生 Markdown/检索文件、读取恢复与清除。
//! 只读写记忆根目录下规范 `role-<N>/` 的已知名称；不跟随符号链接，不触碰聊天、设置、档案或其他角色。

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[cfg(test)]
use std::cell::RefCell;

use super::clear::ClearBlockReason;
use super::memory::{self, MemorySnapshot, MEMORY_VERSION};

const ROLE_DIR_PREFIX: &str = "role-";
const CURRENT_FILE: &str = "current";
const CURRENT_TMP_FILE: &str = "current.tmp";
const REVISION_FILE: &str = "revision";
const GEN_DIR_PREFIX: &str = "gen-";
const SNAPSHOT_FILE: &str = "snapshot.json";
const CORE_FILE: &str = "core.md";
const DETAILS_DIR: &str = "details";
const CORRECTIONS_FILE: &str = "corrections.md";
const INDEX_FILE: &str = "index.md";
const SEARCH_FILE: &str = "search.json";
const TMP_SUFFIX: &str = ".tmp";

/// 记忆不可读的原因；不含正文或路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryUnavailableReason {
    Corrupt,
    Newer,
    Storage,
}

/// 读取记忆的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryLoad {
    Ready(MemorySnapshot),
    Unavailable(MemoryUnavailableReason),
}

/// 提交结果：只有确认 current 替换且角色目录同步成功才返回 `Committed`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCommit {
    Committed { memory_revision: u64 },
    NotCommitted,
    Unknown,
}

/// 清除结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryClearOutcome {
    Cleared,
    Incomplete,
}

/// 测试故障注入；仅用于区分失败阶段，不影响生产行为。
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct MemoryStoreFaults {
    pub fail_load_read: bool,
    pub fail_recheck_sync: bool,
    pub fail_snapshot_write: bool,
    pub fail_derived_write: bool,
    pub fail_rebuild_derived: bool,
    pub fail_gen_dir_create: bool,
    pub fail_gen_dir_sync: bool,
    pub fail_current_write: bool,
    pub fail_current_sync: bool,
    pub fail_current_rename: bool,
    pub fail_role_dir_sync: bool,
    pub fail_cleanup: bool,
    pub fail_clear_revision_write: bool,
    pub fail_clear_remove: Option<String>,
    pub fail_clear_role_dir_sync: bool,
    pub fail_clear_root_sync: bool,
}

enum MemoryReadState {
    Ready {
        snapshot: MemorySnapshot,
        current_gen: Option<u64>,
    },
    Unavailable(MemoryUnavailableReason),
}

pub struct MemoryStore {
    root: PathBuf,
    #[cfg(test)]
    faults: RefCell<MemoryStoreFaults>,
}

impl MemoryStore {
    /// 记忆根目录（`no_backup/memory`）；角色 0 也使用 `role-0/`。
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            #[cfg(test)]
            faults: RefCell::new(MemoryStoreFaults::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_faults(&self, faults: MemoryStoreFaults) {
        *self.faults.borrow_mut() = faults;
    }

    #[cfg(test)]
    pub(crate) fn clear_faults(&self) {
        *self.faults.borrow_mut() = MemoryStoreFaults::default();
    }

    #[cfg(test)]
    fn faults<T>(&self, read: impl FnOnce(&MemoryStoreFaults) -> T) -> T {
        read(&self.faults.borrow())
    }

    fn role_dir(&self, role_id: u64) -> PathBuf {
        self.root.join(format!("{ROLE_DIR_PREFIX}{role_id}"))
    }

    fn gen_dir(&self, role_id: u64, generation: u64) -> PathBuf {
        self.role_dir(role_id)
            .join(format!("{GEN_DIR_PREFIX}{generation}"))
    }

    /// 读取当前记忆；不存在的角色为空记忆（不创建目录）。
    pub fn load(&self, role_id: u64) -> MemoryLoad {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_load_read) {
            return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage);
        }
        match self.read_state(role_id) {
            MemoryReadState::Unavailable(reason) => MemoryLoad::Unavailable(reason),
            MemoryReadState::Ready {
                snapshot,
                current_gen: None,
            } => {
                self.cleanup_role_dir_best_effort(role_id, None);
                MemoryLoad::Ready(snapshot)
            }
            MemoryReadState::Ready {
                snapshot,
                current_gen: Some(generation),
            } => {
                self.cleanup_role_dir_best_effort(role_id, Some(generation));
                if self.derived_needs_rebuild(role_id, generation, &snapshot) {
                    let _ = self.rebuild_derived_internal(role_id, generation, &snapshot);
                }
                MemoryLoad::Ready(snapshot)
            }
        }
    }

    /// 同步角色目录与当前代次文件后重读；同步失败返回 `Unavailable(Storage)`。
    pub fn recheck(&self, role_id: u64) -> MemoryLoad {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_recheck_sync) {
            return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage);
        }
        let role_dir = self.role_dir(role_id);
        match fs::symlink_metadata(&role_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return MemoryLoad::Ready(MemorySnapshot::empty());
            }
            Err(_) => return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage),
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage),
        }
        if !sync_path(&role_dir) {
            return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage);
        }
        let current = role_dir.join(CURRENT_FILE);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_file() => {
                if !sync_path(&current) {
                    return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage);
                }
                if let Ok(text) = fs::read_to_string(&current) {
                    if let Some(generation) = parse_current_text(&text) {
                        let gen_dir = role_dir.join(format!("{GEN_DIR_PREFIX}{generation}"));
                        if let Ok(metadata) = fs::symlink_metadata(&gen_dir) {
                            if metadata.file_type().is_dir() {
                                if !sync_path(&gen_dir) {
                                    return MemoryLoad::Unavailable(
                                        MemoryUnavailableReason::Storage,
                                    );
                                }
                                let snapshot_path = gen_dir.join(SNAPSHOT_FILE);
                                if let Ok(metadata) = fs::symlink_metadata(&snapshot_path) {
                                    if metadata.file_type().is_file() && !sync_path(&snapshot_path)
                                    {
                                        return MemoryLoad::Unavailable(
                                            MemoryUnavailableReason::Storage,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let revision_path = role_dir.join(REVISION_FILE);
                if let Ok(metadata) = fs::symlink_metadata(&revision_path) {
                    if metadata.file_type().is_file() && !sync_path(&revision_path) {
                        return MemoryLoad::Unavailable(MemoryUnavailableReason::Storage);
                    }
                }
            }
            _ => {}
        }
        self.load(role_id)
    }

    /// 显式重建当前代次的派生文件；空记忆无派生文件返回 Ok，不可读或重建失败返回 Err。
    pub fn rebuild_derived(&self, role_id: u64) -> Result<(), ()> {
        match self.read_state(role_id) {
            MemoryReadState::Unavailable(_) => Err(()),
            MemoryReadState::Ready {
                snapshot,
                current_gen: None,
            } => {
                let _ = snapshot;
                Ok(())
            }
            MemoryReadState::Ready {
                snapshot,
                current_gen: Some(generation),
            } => self.rebuild_derived_internal(role_id, generation, &snapshot),
        }
    }

    /// 原子提交新快照：写新代次并同步，再替换 current 并同步角色目录。
    /// 替换前任何失败保留旧快照并可确认未提交；替换后或目录同步失败返回 `Unknown`。
    pub fn commit(&self, role_id: u64, snapshot: &MemorySnapshot) -> MemoryCommit {
        if memory::validate_snapshot(snapshot).is_err() {
            return MemoryCommit::NotCommitted;
        }
        let (current_snapshot, current_gen) = match self.read_state(role_id) {
            MemoryReadState::Unavailable(_) => return MemoryCommit::NotCommitted,
            MemoryReadState::Ready {
                snapshot,
                current_gen,
            } => (snapshot, current_gen),
        };
        let Some(expected_memory) = current_snapshot.memory_revision.checked_add(1) else {
            return MemoryCommit::NotCommitted;
        };
        let Some(expected_native) = current_snapshot.native_revision.checked_add(1) else {
            return MemoryCommit::NotCommitted;
        };
        if snapshot.memory_revision != expected_memory
            || snapshot.native_revision != expected_native
        {
            return MemoryCommit::NotCommitted;
        }
        let next_gen = match current_gen {
            Some(generation) => match generation.checked_add(1) {
                Some(next) => next,
                None => return MemoryCommit::NotCommitted,
            },
            None => 1,
        };
        let role_dir = self.role_dir(role_id);
        match fs::symlink_metadata(&role_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if fs::create_dir_all(&role_dir).is_err() {
                    return MemoryCommit::NotCommitted;
                }
            }
            Err(_) => return MemoryCommit::NotCommitted,
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return MemoryCommit::NotCommitted,
        }
        let gen_dir = self.gen_dir(role_id, next_gen);
        match fs::symlink_metadata(&gen_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(metadata) if metadata.file_type().is_dir() => {
                if remove_tree(&gen_dir).is_err() {
                    return MemoryCommit::NotCommitted;
                }
            }
            Ok(_) => return MemoryCommit::NotCommitted,
            Err(_) => return MemoryCommit::NotCommitted,
        }
        #[cfg(test)]
        if self.faults(|faults| faults.fail_gen_dir_create) {
            return MemoryCommit::NotCommitted;
        }
        if fs::create_dir(&gen_dir).is_err() {
            return MemoryCommit::NotCommitted;
        }

        let snapshot_bytes = match serde_json::to_vec(snapshot) {
            Ok(bytes) => bytes,
            Err(_) => return self.abort_commit(&role_dir, &gen_dir, current_gen),
        };
        #[cfg(test)]
        if self.faults(|faults| faults.fail_snapshot_write) {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        if write_file_atomic(&gen_dir.join(SNAPSHOT_FILE), &snapshot_bytes).is_err() {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        if self
            .write_derived_bundle(&gen_dir, snapshot, false)
            .is_err()
        {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        let mut gen_sync_ok = true;
        #[cfg(test)]
        if self.faults(|faults| faults.fail_gen_dir_sync) {
            gen_sync_ok = false;
        }
        if gen_sync_ok && !dir_sync(&gen_dir) {
            gen_sync_ok = false;
        }
        if !gen_sync_ok {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        if !self.write_current_tmp(&role_dir, next_gen) {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        #[cfg(test)]
        if self.faults(|faults| faults.fail_current_rename) {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        if fs::rename(role_dir.join(CURRENT_TMP_FILE), role_dir.join(CURRENT_FILE)).is_err() {
            return self.abort_commit(&role_dir, &gen_dir, current_gen);
        }
        // 替换已发生：之后任何失败或无法确认都只能报 Unknown。
        #[cfg(test)]
        if self.faults(|faults| faults.fail_role_dir_sync) {
            return MemoryCommit::Unknown;
        }
        if !dir_sync(&role_dir) {
            return MemoryCommit::Unknown;
        }
        self.cleanup_role_dir_best_effort(role_id, Some(next_gen));
        MemoryCommit::Committed {
            memory_revision: snapshot.memory_revision,
        }
    }

    /// 删除该角色记忆目录内全部内容；成功后仅保留推进后的无内容修订号元数据。
    pub fn clear_role(&self, role_id: u64) -> MemoryClearOutcome {
        let role_dir = self.role_dir(role_id);
        match fs::symlink_metadata(&role_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return MemoryClearOutcome::Cleared;
            }
            Err(_) => return MemoryClearOutcome::Incomplete,
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return MemoryClearOutcome::Incomplete,
        }
        if validate_clear_tree(&role_dir).is_err() {
            return MemoryClearOutcome::Incomplete;
        }
        let entries = match list_dir(&role_dir) {
            Ok(entries) => entries,
            Err(()) => return MemoryClearOutcome::Incomplete,
        };
        if entries.is_empty() {
            return MemoryClearOutcome::Cleared;
        }
        let existing_revision = read_revision_file(&role_dir);
        let state = self.read_state(role_id);
        let target = match &state {
            MemoryReadState::Ready {
                snapshot,
                current_gen: Some(_),
            } => match (
                snapshot.memory_revision.checked_add(1),
                snapshot.native_revision.checked_add(1),
            ) {
                (Some(memory), Some(native)) => Some((memory, native)),
                _ => return MemoryClearOutcome::Incomplete,
            },
            _ => {
                let from_snapshot = self.best_effort_snapshot_revisions(role_id);
                match (from_snapshot, existing_revision) {
                    (Some((memory, native)), Some((old_memory, old_native))) => {
                        Some((memory.max(old_memory), native.max(old_native)))
                    }
                    (Some(target), None) => Some(target),
                    (None, existing) => existing,
                }
            }
        };
        let has_content_entries = entries
            .iter()
            .any(|(name, _)| name == CURRENT_FILE || parse_generation_name(name).is_some());
        let keep_revision =
            target.is_some() || (existing_revision.is_some() && !has_content_entries);
        let only_kept_revision = entries.len() == 1
            && entries[0].0 == REVISION_FILE
            && existing_revision.is_some()
            && target.is_none();
        if only_kept_revision {
            // 可能来自上次删除后目录同步失败的重试：再次同步确认无内容状态持久。
            return if self.sync_clear_dirs(&role_dir) {
                MemoryClearOutcome::Cleared
            } else {
                MemoryClearOutcome::Incomplete
            };
        }
        if let Some((memory_revision, native_revision)) = target {
            #[cfg(test)]
            if self.faults(|faults| faults.fail_clear_revision_write) {
                return MemoryClearOutcome::Incomplete;
            }
            let text = format!("{memory_revision} {native_revision}\n");
            if write_file_atomic(&role_dir.join(REVISION_FILE), text.as_bytes()).is_err() {
                return MemoryClearOutcome::Incomplete;
            }
            // 修订号先持久，再删除内容；重试幂等，不会重复递增。
            if !dir_sync(&role_dir) {
                return MemoryClearOutcome::Incomplete;
            }
        }
        if self
            .delete_clear_tree(&role_dir, "", keep_revision)
            .is_err()
        {
            return MemoryClearOutcome::Incomplete;
        }
        if !self.sync_clear_dirs(&role_dir) {
            return MemoryClearOutcome::Incomplete;
        }
        MemoryClearOutcome::Cleared
    }

    fn sync_clear_dirs(&self, role_dir: &Path) -> bool {
        let mut role_sync_ok = true;
        #[cfg(test)]
        if self.faults(|faults| faults.fail_clear_role_dir_sync) {
            role_sync_ok = false;
        }
        if role_sync_ok && !dir_sync(role_dir) {
            role_sync_ok = false;
        }
        if !role_sync_ok {
            return false;
        }
        let mut root_sync_ok = true;
        #[cfg(test)]
        if self.faults(|faults| faults.fail_clear_root_sync) {
            root_sync_ok = false;
        }
        if root_sync_ok && !dir_sync(&self.root) {
            root_sync_ok = false;
        }
        root_sync_ok
    }

    /// 只读核对角色是否还有记忆内容：无角色目录、空目录、仅 revision 或临时文件 → Some(false)；
    /// 有 current/gen-* → Some(true)；异常项、符号链接或列目录失败 → None。
    pub fn has_role_data(&self, role_id: u64) -> Option<bool> {
        let role_dir = self.role_dir(role_id);
        match fs::symlink_metadata(&role_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return None,
        }
        let entries = fs::read_dir(&role_dir).ok()?;
        let mut has_data = false;
        for entry in entries {
            let entry = entry.ok()?;
            let name_os = entry.file_name();
            let name = name_os.to_str()?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).ok()?;
            if name == REVISION_FILE {
                if !metadata.file_type().is_file() {
                    return None;
                }
                let text = fs::read_to_string(&path).ok()?;
                parse_revision_text(&text)?;
                continue;
            }
            if name.ends_with(TMP_SUFFIX) {
                if !metadata.file_type().is_file() {
                    return None;
                }
                continue;
            }
            if name == CURRENT_FILE {
                if !metadata.file_type().is_file() {
                    return None;
                }
                has_data = true;
                continue;
            }
            if parse_generation_name(name).is_some() {
                if !metadata.file_type().is_dir() {
                    return None;
                }
                has_data = true;
                continue;
            }
            return None;
        }
        Some(has_data)
    }

    /// 该角色记忆是否阻止清除：高版本→UnsupportedVersion；损坏/读取失败/类型异常→Storage；
    /// 可读、空或仅无内容修订号→None。
    pub fn role_clear_block(&self, role_id: u64) -> Option<ClearBlockReason> {
        match self.read_state(role_id) {
            MemoryReadState::Ready { .. } => None,
            MemoryReadState::Unavailable(MemoryUnavailableReason::Newer) => {
                Some(ClearBlockReason::UnsupportedVersion)
            }
            MemoryReadState::Unavailable(_) => Some(ClearBlockReason::Storage),
        }
    }

    fn read_state(&self, role_id: u64) -> MemoryReadState {
        let role_dir = self.role_dir(role_id);
        match fs::symlink_metadata(&role_dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return MemoryReadState::Ready {
                    snapshot: MemorySnapshot::empty(),
                    current_gen: None,
                };
            }
            Err(_) => return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
        }
        let current = role_dir.join(CURRENT_FILE);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_file() => {
                let bytes = match fs::read(&current) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage)
                    }
                };
                let text = match std::str::from_utf8(&bytes) {
                    Ok(text) => text,
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt)
                    }
                };
                let Some(generation) = parse_current_text(text) else {
                    return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt);
                };
                let gen_dir = role_dir.join(format!("{GEN_DIR_PREFIX}{generation}"));
                match fs::symlink_metadata(&gen_dir) {
                    Ok(metadata) if metadata.file_type().is_dir() => {}
                    Ok(_) => return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt);
                    }
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage)
                    }
                }
                let snapshot_path = gen_dir.join(SNAPSHOT_FILE);
                match fs::symlink_metadata(&snapshot_path) {
                    Ok(metadata) if metadata.file_type().is_file() => {}
                    Ok(_) => return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt);
                    }
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage)
                    }
                }
                let bytes = match fs::read(&snapshot_path) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage)
                    }
                };
                let value: Value = match serde_json::from_slice(&bytes) {
                    Ok(value) => value,
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt)
                    }
                };
                if value
                    .get("version")
                    .and_then(Value::as_u64)
                    .is_some_and(|version| version > u64::from(MEMORY_VERSION))
                {
                    return MemoryReadState::Unavailable(MemoryUnavailableReason::Newer);
                }
                let snapshot: MemorySnapshot = match serde_json::from_value(value) {
                    Ok(snapshot) => snapshot,
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt)
                    }
                };
                if memory::validate_snapshot(&snapshot).is_err() {
                    return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt);
                }
                MemoryReadState::Ready {
                    snapshot,
                    current_gen: Some(generation),
                }
            }
            Ok(_) => MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::read_dir(&role_dir) {
                    Ok(entries) => {
                        for entry in entries {
                            let Ok(entry) = entry else {
                                return MemoryReadState::Unavailable(
                                    MemoryUnavailableReason::Storage,
                                );
                            };
                            let name = entry.file_name();
                            if let Some(name) = name.to_str() {
                                if name.starts_with(GEN_DIR_PREFIX) {
                                    return MemoryReadState::Unavailable(
                                        MemoryUnavailableReason::Corrupt,
                                    );
                                }
                            }
                        }
                    }
                    Err(_) => {
                        return MemoryReadState::Unavailable(MemoryUnavailableReason::Storage)
                    }
                }
                let revision_path = role_dir.join(REVISION_FILE);
                match fs::symlink_metadata(&revision_path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        MemoryReadState::Ready {
                            snapshot: MemorySnapshot::empty(),
                            current_gen: None,
                        }
                    }
                    Err(_) => MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
                    Ok(metadata) if metadata.file_type().is_file() => {
                        let bytes = match fs::read(&revision_path) {
                            Ok(bytes) => bytes,
                            Err(_) => {
                                return MemoryReadState::Unavailable(
                                    MemoryUnavailableReason::Storage,
                                )
                            }
                        };
                        let text = match std::str::from_utf8(&bytes) {
                            Ok(text) => text,
                            Err(_) => {
                                return MemoryReadState::Unavailable(
                                    MemoryUnavailableReason::Corrupt,
                                )
                            }
                        };
                        let Some((memory_revision, native_revision)) = parse_revision_text(text)
                        else {
                            return MemoryReadState::Unavailable(MemoryUnavailableReason::Corrupt);
                        };
                        let mut snapshot = MemorySnapshot::empty();
                        snapshot.memory_revision = memory_revision;
                        snapshot.native_revision = native_revision;
                        MemoryReadState::Ready {
                            snapshot,
                            current_gen: None,
                        }
                    }
                    Ok(_) => MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
                }
            }
            Err(_) => MemoryReadState::Unavailable(MemoryUnavailableReason::Storage),
        }
    }

    /// 读取快照中可解析的修订号（不校验快照整体），用于损坏/高版本内容清除时尽量推进修订号。
    fn best_effort_snapshot_revisions(&self, role_id: u64) -> Option<(u64, u64)> {
        let role_dir = self.role_dir(role_id);
        let current = fs::read_to_string(role_dir.join(CURRENT_FILE)).ok()?;
        let generation = parse_current_text(&current)?;
        let bytes = fs::read(
            role_dir
                .join(format!("{GEN_DIR_PREFIX}{generation}"))
                .join(SNAPSHOT_FILE),
        )
        .ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let memory_revision = value.get("memory_revision")?.as_u64()?;
        let native_revision = value.get("native_revision")?.as_u64()?;
        Some((
            memory_revision.checked_add(1)?,
            native_revision.checked_add(1)?,
        ))
    }

    fn write_current_tmp(&self, role_dir: &Path, next_gen: u64) -> bool {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_current_write) {
            return false;
        }
        let tmp = role_dir.join(CURRENT_TMP_FILE);
        match fs::symlink_metadata(&tmp) {
            Ok(metadata) if metadata.file_type().is_dir() => return false,
            Ok(_) => {
                if fs::remove_file(&tmp).is_err() {
                    return false;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => file,
            Err(_) => return false,
        };
        let text = format!("{next_gen}\n");
        let mut ok = file.write_all(text.as_bytes()).is_ok();
        #[cfg(test)]
        if ok && self.faults(|faults| faults.fail_current_sync) {
            ok = false;
        }
        if ok && file.sync_all().is_err() {
            ok = false;
        }
        drop(file);
        ok
    }

    fn abort_commit(
        &self,
        role_dir: &Path,
        gen_dir: &Path,
        current_gen: Option<u64>,
    ) -> MemoryCommit {
        let _ = fs::remove_file(role_dir.join(CURRENT_TMP_FILE));
        let _ = remove_tree(gen_dir);
        let leftover = fs::symlink_metadata(gen_dir).is_ok();
        if leftover && current_gen.is_none() {
            MemoryCommit::Unknown
        } else {
            MemoryCommit::NotCommitted
        }
    }

    fn derived_needs_rebuild(
        &self,
        role_id: u64,
        generation: u64,
        snapshot: &MemorySnapshot,
    ) -> bool {
        let gen_dir = self.gen_dir(role_id, generation);
        for name in [CORE_FILE, CORRECTIONS_FILE, INDEX_FILE] {
            if !is_regular_file(&gen_dir.join(name)) {
                return true;
            }
        }
        let search_path = gen_dir.join(SEARCH_FILE);
        match fs::read(&search_path) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) => {
                    if value
                        .get("built_for_native_revision")
                        .and_then(Value::as_u64)
                        != Some(snapshot.native_revision)
                    {
                        return true;
                    }
                }
                Err(_) => return true,
            },
            Err(_) => return true,
        }
        let details_dir = gen_dir.join(DETAILS_DIR);
        match fs::symlink_metadata(&details_dir) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                for entry in snapshot
                    .entries
                    .iter()
                    .filter(|entry| entry.scope == memory::MemoryScope::Detail && entry.is_fact())
                {
                    if !is_regular_file(&details_dir.join(format!("{}.md", entry.id))) {
                        return true;
                    }
                }
            }
            _ => return true,
        }
        false
    }

    /// 写入派生文件（core/corrections/index/search/details）；成功时已同步 details 目录。
    /// `rebuild` 模式负责清理不再属于当前条目的明细文件；提交模式在全新代次中写入。
    fn write_derived_bundle(
        &self,
        gen_dir: &Path,
        snapshot: &MemorySnapshot,
        rebuild: bool,
    ) -> Result<(), ()> {
        #[cfg(test)]
        {
            let fails = self.faults(|faults| {
                if rebuild {
                    faults.fail_rebuild_derived
                } else {
                    faults.fail_derived_write
                }
            });
            if fails {
                return Err(());
            }
        }
        match fs::symlink_metadata(gen_dir) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            _ => return Err(()),
        }
        let details_dir = gen_dir.join(DETAILS_DIR);
        match fs::symlink_metadata(&details_dir) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&details_dir).map_err(|_| ())?;
            }
            _ => return Err(()),
        }
        let expected: Vec<&memory::MemoryEntry> = snapshot
            .entries
            .iter()
            .filter(|entry| entry.scope == memory::MemoryScope::Detail && entry.is_fact())
            .collect();
        if rebuild {
            let expected_names: std::collections::HashSet<String> = expected
                .iter()
                .map(|entry| format!("{}.md", entry.id))
                .collect();
            let entries = fs::read_dir(&details_dir).map_err(|_| ())?;
            for entry in entries {
                let entry = entry.map_err(|_| ())?;
                let name_os = entry.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).map_err(|_| ())?;
                if metadata.file_type().is_dir() {
                    continue;
                }
                if name.ends_with(TMP_SUFFIX) {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                if name.ends_with(".md") && !expected_names.contains(name) {
                    fs::remove_file(&path).map_err(|_| ())?;
                }
            }
        }
        for entry in &expected {
            write_file_atomic(
                &details_dir.join(format!("{}.md", entry.id)),
                memory::render_detail(entry).as_bytes(),
            )?;
        }
        write_file_atomic(
            &gen_dir.join(CORE_FILE),
            memory::render_core(snapshot).as_bytes(),
        )?;
        write_file_atomic(
            &gen_dir.join(CORRECTIONS_FILE),
            memory::render_corrections(snapshot).as_bytes(),
        )?;
        write_file_atomic(
            &gen_dir.join(INDEX_FILE),
            memory::render_index(snapshot).as_bytes(),
        )?;
        write_file_atomic(
            &gen_dir.join(SEARCH_FILE),
            memory::render_search(snapshot).as_bytes(),
        )?;
        if !dir_sync(&details_dir) {
            return Err(());
        }
        Ok(())
    }

    fn rebuild_derived_internal(
        &self,
        role_id: u64,
        generation: u64,
        snapshot: &MemorySnapshot,
    ) -> Result<(), ()> {
        let gen_dir = self.gen_dir(role_id, generation);
        self.write_derived_bundle(&gen_dir, snapshot, true)?;
        if !dir_sync(&gen_dir) {
            return Err(());
        }
        Ok(())
    }

    /// 尽力清理非当前代次、临时文件；当前存在时清除陈旧 revision 元数据。失败忽略。
    fn cleanup_role_dir_best_effort(&self, role_id: u64, keep_gen: Option<u64>) {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_cleanup) {
            return;
        }
        let role_dir = self.role_dir(role_id);
        let Ok(entries) = fs::read_dir(&role_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            let path = entry.path();
            if name == REVISION_FILE {
                if keep_gen.is_some() && is_regular_file(&path) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            if name.ends_with(TMP_SUFFIX) {
                if is_regular_file(&path) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            if let Some(generation) = parse_generation_name(name) {
                if Some(generation) == keep_gen {
                    remove_temp_files_in(&path);
                    remove_temp_files_in(&path.join(DETAILS_DIR));
                    continue;
                }
                match fs::symlink_metadata(&path) {
                    Ok(metadata) if metadata.file_type().is_dir() => {
                        let _ = remove_tree(&path);
                    }
                    _ => {}
                }
            }
        }
    }

    /// 清除时的先决检查：任何符号链接或非普通文件/目录项都不处理并返回未完成。
    fn delete_clear_tree(&self, dir: &Path, rel: &str, keep_revision: bool) -> Result<(), ()> {
        let entries = fs::read_dir(dir).map_err(|_| ())?;
        for entry in entries {
            let entry = entry.map_err(|_| ())?;
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy().into_owned();
            if keep_revision && rel.is_empty() && name == REVISION_FILE {
                continue;
            }
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            #[cfg(test)]
            if self.faults(|faults| faults.fail_clear_remove.as_deref() == Some(child_rel.as_str()))
            {
                return Err(());
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(|_| ())?;
            if metadata.file_type().is_dir() {
                self.delete_clear_tree(&path, &child_rel, false)?;
                fs::remove_dir(&path).map_err(|_| ())?;
            } else if metadata.file_type().is_file() {
                fs::remove_file(&path).map_err(|_| ())?;
            } else {
                return Err(());
            }
        }
        Ok(())
    }
}

fn parse_generation_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(GEN_DIR_PREFIX)?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn parse_current_text(text: &str) -> Option<u64> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn parse_revision_text(text: &str) -> Option<(u64, u64)> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut parts = text.split(' ');
    let memory = parts.next()?;
    let native = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let parse = |part: &str| -> Option<u64> {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        part.parse::<u64>().ok()
    };
    Some((parse(memory)?, parse(native)?))
}

fn read_revision_file(role_dir: &Path) -> Option<(u64, u64)> {
    let path = role_dir.join(REVISION_FILE);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    parse_revision_text(&text)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
}

fn list_dir(dir: &Path) -> Result<Vec<(String, PathBuf)>, ()> {
    let entries = fs::read_dir(dir).map_err(|_| ())?;
    let mut listed = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        listed.push((name, entry.path()));
    }
    Ok(listed)
}

fn validate_clear_tree(dir: &Path) -> Result<(), ()> {
    let entries = fs::read_dir(dir).map_err(|_| ())?;
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|_| ())?;
        if metadata.file_type().is_symlink() {
            return Err(());
        }
        if metadata.file_type().is_dir() {
            validate_clear_tree(&path)?;
        } else if !metadata.file_type().is_file() {
            return Err(());
        }
    }
    Ok(())
}

fn remove_tree(path: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            remove_tree(&entry.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn remove_temp_files_in(dir: &Path) {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        _ => return,
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.ends_with(TMP_SUFFIX) && is_regular_file(&entry.path()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(super) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ()> {
    let parent = path.parent().ok_or(())?;
    match fs::symlink_metadata(parent) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        _ => return Err(()),
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => return Err(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(()),
        Ok(_) => {}
    }
    let name = path.file_name().and_then(|name| name.to_str()).ok_or(())?;
    let tmp = parent.join(format!("{name}{TMP_SUFFIX}"));
    match fs::symlink_metadata(&tmp) {
        Ok(metadata) if metadata.file_type().is_dir() => return Err(()),
        Ok(_) => {
            if fs::remove_file(&tmp).is_err() {
                return Err(());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(()),
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|_| ())?;
    let mut ok = file.write_all(bytes).is_ok();
    if ok && file.sync_all().is_err() {
        ok = false;
    }
    drop(file);
    if !ok {
        let _ = fs::remove_file(&tmp);
        return Err(());
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(());
    }
    Ok(())
}

pub(super) fn dir_sync(path: &Path) -> bool {
    File::open(path).and_then(|file| file.sync_all()).is_ok()
}

fn sync_path(path: &Path) -> bool {
    File::open(path).and_then(|file| file.sync_all()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::memory::{
        MemoryEntry, MemoryKind, MemoryLinks, MemoryScope, MemorySource, MemorySourceKind,
        MemoryState, SourceRef, UserCorrectionAction, USER_PARTICIPANT,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("mina-memory-store-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn memory_root(dir: &TempDir) -> PathBuf {
        dir.0.join("memory")
    }

    fn store_at(dir: &TempDir) -> (MemoryStore, PathBuf) {
        let root = memory_root(dir);
        (MemoryStore::new(root.clone()), root)
    }

    fn role_dir(root: &Path, role_id: u64) -> PathBuf {
        root.join(format!("role-{role_id}"))
    }

    fn gen_dir(root: &Path, role_id: u64, generation: u64) -> PathBuf {
        role_dir(root, role_id).join(format!("gen-{generation}"))
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn source_organize(turn: u64) -> MemorySource {
        MemorySource {
            label: format!("对话整理（第 {turn} 轮）"),
            kind: MemorySourceKind::Organize,
            refs: vec![
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2 - 1,
                    fingerprint: 7,
                },
                SourceRef {
                    turn_number: turn,
                    message_id: turn * 2,
                    fingerprint: 7,
                },
            ],
            verified: true,
        }
    }

    fn entry(id: &str, state: MemoryState, scope: MemoryScope) -> MemoryEntry {
        MemoryEntry {
            id: id.to_string(),
            version: 1,
            title: "喜欢乌龙茶".to_string(),
            body: "你平时更喜欢喝乌龙茶。".to_string(),
            kind: MemoryKind::UserStatement,
            state,
            time: "现在".to_string(),
            recorded_at: "2026-12-30T10:00:00Z".to_string(),
            participants: vec![USER_PARTICIPANT.to_string()],
            source: source_organize(1),
            tags: vec!["乌龙茶".to_string()],
            links: MemoryLinks::default(),
            scope,
            transferable: true,
        }
    }

    fn past_entry(id: &str, scope: MemoryScope) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Past, scope);
        value.time = "2026-12-30（至 2026-12-31 已结束）".to_string();
        value
    }

    fn retracted_entry(id: &str) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Retracted, MemoryScope::Detail);
        value.time = "现在".to_string();
        value
    }

    fn removed_entry(id: &str) -> MemoryEntry {
        let mut value = entry(id, MemoryState::Removed, MemoryScope::Detail);
        value.title.clear();
        value.body.clear();
        value.tags.clear();
        value.participants.clear();
        value.links = MemoryLinks::default();
        value.time = "已移除（2026-12-31T10:00:00Z）".to_string();
        value.recorded_at = "2026-12-31T10:00:00Z".to_string();
        value.transferable = false;
        value
    }

    fn snapshot(revision: u64, entries: Vec<MemoryEntry>) -> MemorySnapshot {
        let mut snap = MemorySnapshot::empty();
        snap.memory_revision = revision;
        snap.native_revision = revision;
        snap.next_entry_seq = 100;
        snap.entries = entries;
        snap
    }

    fn empty_with_revisions(memory_revision: u64, native_revision: u64) -> MemorySnapshot {
        MemorySnapshot {
            memory_revision,
            native_revision,
            ..MemorySnapshot::empty()
        }
    }

    fn commit_ok(store: &MemoryStore, role_id: u64, snap: &MemorySnapshot) {
        assert_eq!(
            store.commit(role_id, snap),
            MemoryCommit::Committed {
                memory_revision: snap.memory_revision
            }
        );
    }

    fn committed_role0() -> (TempDir, MemoryStore, PathBuf, MemorySnapshot) {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let snap = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &snap);
        (dir, store, root, snap)
    }

    fn commit_before_rename_faults() -> Vec<(&'static str, MemoryStoreFaults)> {
        vec![
            (
                "snapshot_write",
                MemoryStoreFaults {
                    fail_snapshot_write: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "derived_write",
                MemoryStoreFaults {
                    fail_derived_write: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "gen_dir_create",
                MemoryStoreFaults {
                    fail_gen_dir_create: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "gen_dir_sync",
                MemoryStoreFaults {
                    fail_gen_dir_sync: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "current_write",
                MemoryStoreFaults {
                    fail_current_write: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "current_sync",
                MemoryStoreFaults {
                    fail_current_sync: true,
                    ..MemoryStoreFaults::default()
                },
            ),
            (
                "current_rename",
                MemoryStoreFaults {
                    fail_current_rename: true,
                    ..MemoryStoreFaults::default()
                },
            ),
        ]
    }

    #[test]
    fn empty_state_loads_without_creating_directories() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        assert_eq!(store.load(0), MemoryLoad::Ready(MemorySnapshot::empty()));
        assert_eq!(store.load(7), MemoryLoad::Ready(MemorySnapshot::empty()));
        assert!(!root.exists());
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(store.rebuild_derived(0), Ok(()));
        assert_eq!(store.recheck(0), MemoryLoad::Ready(MemorySnapshot::empty()));
        assert!(!root.exists());
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert!(!root.exists());
    }

    #[test]
    fn first_commit_writes_generation_snapshot_and_derived_files() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let mut core = entry("m_0", MemoryState::Current, MemoryScope::Core);
        core.title = "核心事实".to_string();
        core.body = "核心正文".to_string();
        core.tags = vec!["核心标签".to_string()];
        let mut detail = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        detail.title = "明细事实".to_string();
        detail.body = "明细正文".to_string();
        detail.tags = vec!["旅行".to_string()];
        let snap = snapshot(1, vec![core, detail]);
        commit_ok(&store, 0, &snap);

        let role = role_dir(&root, 0);
        assert!(role.is_dir());
        assert!(!root.join("current").exists());
        assert_eq!(fs::read_to_string(role.join("current")).unwrap(), "1\n");
        assert_eq!(
            fs::read_to_string(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap(),
            serde_json::to_string(&snap).unwrap()
        );
        let core_md = fs::read_to_string(gen_dir(&root, 0, 1).join("core.md")).unwrap();
        assert!(core_md.contains("## 核心事实"));
        assert!(core_md.contains("核心正文"));
        assert!(core_md.contains("- 编号：m_0"));
        assert!(!core_md.contains("明细正文"));
        assert!(gen_dir(&root, 0, 1)
            .join("details")
            .join("m_1.md")
            .is_file());
        assert!(!gen_dir(&root, 0, 1).join("details").join("m_0.md").exists());
        assert!(
            fs::read_to_string(gen_dir(&root, 0, 1).join("corrections.md"))
                .unwrap()
                .contains("（无）")
        );
        let index = fs::read_to_string(gen_dir(&root, 0, 1).join("index.md")).unwrap();
        assert!(index.contains("## 旅行（1）"));
        let search: Value =
            serde_json::from_slice(&fs::read(gen_dir(&root, 0, 1).join("search.json")).unwrap())
                .unwrap();
        assert_eq!(search["built_for_native_revision"], 1);
        assert_eq!(search["entries"].as_array().unwrap().len(), 2);
        assert!(!role.join("revision").exists());
        assert_eq!(store.load(0), MemoryLoad::Ready(snap));
        assert_eq!(store.has_role_data(0), Some(true));
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(
            dir_names(&role),
            vec!["current".to_string(), "gen-1".to_string()]
        );
    }

    #[test]
    fn second_commit_advances_generation_updates_derived_and_cleans_old() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let first = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &first);
        let mut changed = entry("m_0", MemoryState::Current, MemoryScope::Core);
        changed.title = "更新后的核心".to_string();
        changed.body = "更新后的正文".to_string();
        changed.version = 2;
        let mut detail = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        detail.title = "新明细".to_string();
        detail.tags = vec!["新主题".to_string()];
        let second = snapshot(2, vec![changed, detail]);
        commit_ok(&store, 0, &second);

        let role = role_dir(&root, 0);
        assert_eq!(fs::read_to_string(role.join("current")).unwrap(), "2\n");
        assert!(gen_dir(&root, 0, 2).is_dir());
        assert!(!gen_dir(&root, 0, 1).exists());
        assert_eq!(store.load(0), MemoryLoad::Ready(second));
        let core_md = fs::read_to_string(gen_dir(&root, 0, 2).join("core.md")).unwrap();
        assert!(core_md.contains("更新后的核心"));
        assert!(!core_md.contains("喜欢乌龙茶"));
        let search: Value =
            serde_json::from_slice(&fs::read(gen_dir(&root, 0, 2).join("search.json")).unwrap())
                .unwrap();
        assert_eq!(search["built_for_native_revision"], 2);
        assert_eq!(search["entries"].as_array().unwrap().len(), 2);
        assert!(gen_dir(&root, 0, 2)
            .join("details")
            .join("m_1.md")
            .is_file());
        assert_eq!(dir_names(&role), vec!["current", "gen-2"]);
    }

    #[test]
    fn commit_rejects_invalid_snapshot_and_wrong_revisions() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let mut invalid = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        invalid.version = 2;
        assert_eq!(store.commit(0, &invalid), MemoryCommit::NotCommitted);
        assert!(!role_dir(&root, 0).exists());
        assert_eq!(
            store.commit(
                0,
                &snapshot(
                    2,
                    vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]
                )
            ),
            MemoryCommit::NotCommitted
        );
        assert!(!role_dir(&root, 0).exists());

        let first = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &first);
        let before = fs::read(gen_dir(&root, 0, 1).join("core.md")).unwrap();
        assert_eq!(store.commit(0, &first), MemoryCommit::NotCommitted);
        let mut wrong_native = snapshot(
            2,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        wrong_native.native_revision = 3;
        assert_eq!(store.commit(0, &wrong_native), MemoryCommit::NotCommitted);
        assert_eq!(
            store.commit(
                0,
                &snapshot(
                    3,
                    vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]
                )
            ),
            MemoryCommit::NotCommitted
        );
        assert_eq!(
            fs::read(gen_dir(&root, 0, 1).join("core.md")).unwrap(),
            before
        );
        assert_eq!(
            fs::read_to_string(role_dir(&root, 0).join("current")).unwrap(),
            "1\n"
        );
        assert_eq!(store.load(0), MemoryLoad::Ready(first));

        // 核心超限（未 normalize）也拒绝。
        let over_dir = TempDir::new();
        let (over_store, over_root) = store_at(&over_dir);
        let mut over_entries = Vec::new();
        for index in 0..4u64 {
            let mut value = entry(
                &format!("m_{index}"),
                MemoryState::Current,
                MemoryScope::Core,
            );
            value.body = "长".repeat(300);
            over_entries.push(value);
        }
        let over = snapshot(1, over_entries);
        assert_eq!(over_store.commit(0, &over), MemoryCommit::NotCommitted);
        assert!(!role_dir(&over_root, 0).exists());
    }

    #[test]
    fn commit_faults_before_replacement_keep_old_snapshot_and_clean_new_generation() {
        for (name, faults) in commit_before_rename_faults() {
            let dir = TempDir::new();
            let (store, root) = store_at(&dir);
            let target = snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            );
            store.set_faults(faults);
            assert_eq!(
                store.commit(0, &target),
                MemoryCommit::NotCommitted,
                "{name}"
            );
            store.clear_faults();
            assert_eq!(
                store.load(0),
                MemoryLoad::Ready(MemorySnapshot::empty()),
                "{name}"
            );
            assert!(!gen_dir(&root, 0, 1).exists(), "{name}");
            assert!(!role_dir(&root, 0).join("current").exists(), "{name}");
            assert!(!role_dir(&root, 0).join("current.tmp").exists(), "{name}");
            assert_eq!(
                store.commit(0, &target),
                MemoryCommit::Committed { memory_revision: 1 },
                "{name}"
            );
            assert_eq!(store.load(0), MemoryLoad::Ready(target), "{name}");
        }
        for (name, faults) in commit_before_rename_faults() {
            let dir = TempDir::new();
            let (store, root) = store_at(&dir);
            let first = snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            );
            commit_ok(&store, 0, &first);
            let mut changed = entry("m_0", MemoryState::Current, MemoryScope::Core);
            changed.title = "更新后".to_string();
            changed.body = "更新后的正文".to_string();
            changed.version = 2;
            let second = snapshot(2, vec![changed]);
            store.set_faults(faults);
            assert_eq!(
                store.commit(0, &second),
                MemoryCommit::NotCommitted,
                "{name}"
            );
            store.clear_faults();
            assert_eq!(store.load(0), MemoryLoad::Ready(first.clone()), "{name}");
            assert_eq!(
                fs::read_to_string(role_dir(&root, 0).join("current")).unwrap(),
                "1\n",
                "{name}"
            );
            assert!(gen_dir(&root, 0, 1).exists(), "{name}");
            assert!(!gen_dir(&root, 0, 2).exists(), "{name}");
            assert!(!role_dir(&root, 0).join("current.tmp").exists(), "{name}");
            assert_eq!(
                store.commit(0, &second),
                MemoryCommit::Committed { memory_revision: 2 },
                "{name}"
            );
            assert_eq!(store.load(0), MemoryLoad::Ready(second), "{name}");
            assert!(!gen_dir(&root, 0, 1).exists(), "{name}");
            assert!(gen_dir(&root, 0, 2).exists(), "{name}");
        }
    }

    #[test]
    fn existing_generation_for_next_number_is_replaced_before_commit() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        fs::create_dir_all(gen_dir(&root, 0, 2)).unwrap();
        fs::write(gen_dir(&root, 0, 2).join("stale.txt"), b"stale").unwrap();
        commit_ok(
            &store,
            0,
            &snapshot(
                2,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        assert!(!gen_dir(&root, 0, 2).join("stale.txt").exists());
        assert!(gen_dir(&root, 0, 2).join("snapshot.json").is_file());
    }

    #[test]
    fn unknown_after_current_replacement_requires_recheck_and_keeps_new_revision() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let first = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &first);
        let mut changed = entry("m_0", MemoryState::Current, MemoryScope::Core);
        changed.title = "更新后的核心".to_string();
        changed.body = "更新后的正文".to_string();
        changed.version = 2;
        let second = snapshot(2, vec![changed]);
        store.set_faults(MemoryStoreFaults {
            fail_role_dir_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.commit(0, &second), MemoryCommit::Unknown);
        store.clear_faults();
        assert_eq!(
            fs::read_to_string(role_dir(&root, 0).join("current")).unwrap(),
            "2\n"
        );
        assert!(gen_dir(&root, 0, 2).exists());
        assert!(gen_dir(&root, 0, 1).exists());
        assert_eq!(store.recheck(0), MemoryLoad::Ready(second.clone()));
        assert!(!gen_dir(&root, 0, 1).exists());
        assert_eq!(store.load(0), MemoryLoad::Ready(second.clone()));
        store.set_faults(MemoryStoreFaults {
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            store.recheck(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        store.clear_faults();
        assert_eq!(store.recheck(0), MemoryLoad::Ready(second.clone()));
        // 旧修订号提交被拒绝；下一修订可继续提交。
        assert_eq!(store.commit(0, &second), MemoryCommit::NotCommitted);
        let third = snapshot(
            3,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &third);
        assert_eq!(
            fs::read_to_string(role_dir(&root, 0).join("current")).unwrap(),
            "3\n"
        );
        assert!(gen_dir(&root, 0, 3).exists());
        assert!(!gen_dir(&root, 0, 2).exists());
        assert_eq!(store.load(0), MemoryLoad::Ready(third));
    }

    #[test]
    fn load_cleans_old_generations_temp_files_and_stale_revision_best_effort() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let snap = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &snap);
        let role = role_dir(&root, 0);
        let gen = gen_dir(&root, 0, 1);
        fs::create_dir_all(role.join("gen-99")).unwrap();
        fs::write(role.join("gen-99").join("stale"), b"x").unwrap();
        fs::write(role.join("current.tmp"), b"tmp").unwrap();
        fs::write(gen.join("core.md.tmp"), b"tmp").unwrap();
        fs::write(gen.join("details").join("m_9.md.tmp"), b"tmp").unwrap();
        fs::write(role.join("revision"), b"9 9\n").unwrap();
        fs::write(role.join("notes.txt"), b"notes").unwrap();

        store.set_faults(MemoryStoreFaults {
            fail_cleanup: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        assert!(role.join("gen-99").exists());
        assert!(role.join("revision").exists());
        store.clear_faults();
        assert_eq!(store.load(0), MemoryLoad::Ready(snap));
        assert!(!role.join("gen-99").exists());
        assert!(!role.join("current.tmp").exists());
        assert!(!gen.join("core.md.tmp").exists());
        assert!(!gen.join("details").join("m_9.md.tmp").exists());
        assert!(!role.join("revision").exists());
        assert_eq!(fs::read(role.join("notes.txt")).unwrap(), b"notes");
        assert!(gen.join("snapshot.json").is_file());
    }

    #[test]
    fn load_reports_corrupt_newer_and_storage_states_without_repair() {
        // 当前缺失但存在 gen-*。
        let (_dir, store, root, _) = committed_role0();
        fs::remove_file(role_dir(&root, 0).join("current")).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        assert!(gen_dir(&root, 0, 1).join("snapshot.json").is_file());
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));

        // 非法 current 文本。
        for text in ["", "abc", "0", "00", "01", "1.0", "1 2", "1\n\n"] {
            let (_dir, store, root, _) = committed_role0();
            fs::write(role_dir(&root, 0).join("current"), text).unwrap();
            assert_eq!(
                store.load(0),
                MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt),
                "{text:?}"
            );
        }
        // 无换行的 current 也接受。
        let (_dir, store, root, snapshot) = committed_role0();
        fs::write(role_dir(&root, 0).join("current"), b"1").unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(snapshot));

        // current 指向不存在的 gen。
        let (_dir, store, root, _) = committed_role0();
        fs::write(role_dir(&root, 0).join("current"), b"9\n").unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );

        // snapshot 缺失/非法/未知字段/校验失败：保留原文件。
        let (_dir, store, root, _) = committed_role0();
        fs::remove_file(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        let (_dir, store, root, _) = committed_role0();
        fs::write(gen_dir(&root, 0, 1).join("snapshot.json"), b"not json").unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        let (_dir, store, root, snapshot) = committed_role0();
        let mut value = serde_json::to_value(&snapshot).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("future".to_string(), Value::Bool(true));
        let extra = serde_json::to_vec(&value).unwrap();
        fs::write(gen_dir(&root, 0, 1).join("snapshot.json"), &extra).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        assert_eq!(
            fs::read(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap(),
            extra
        );
        let (_dir, store, root, snapshot) = committed_role0();
        let mut invalid = snapshot;
        invalid
            .entries
            .push(entry("m_0", MemoryState::Current, MemoryScope::Core));
        fs::write(
            gen_dir(&root, 0, 1).join("snapshot.json"),
            serde_json::to_vec(&invalid).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );

        // 高版本：保留原文件，load 不清理/重建。
        for newer_bytes in [
            br#"{"version":2,"memory_revision":9,"native_revision":9,"entries":[]}"#.to_vec(),
            br#"{"version":2,"future":true}"#.to_vec(),
        ] {
            let (_dir, store, root, _) = committed_role0();
            let path = gen_dir(&root, 0, 1).join("snapshot.json");
            fs::write(&path, &newer_bytes).unwrap();
            assert_eq!(
                store.load(0),
                MemoryLoad::Unavailable(MemoryUnavailableReason::Newer)
            );
            assert_eq!(fs::read(&path).unwrap(), newer_bytes);
            assert_eq!(
                store.role_clear_block(0),
                Some(ClearBlockReason::UnsupportedVersion)
            );
        }

        // 空态 revision 文件：合法读取，非法 Corrupt。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        fs::create_dir_all(&role).unwrap();
        fs::write(role.join("revision"), b"5 7\n").unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(5, 7)));
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        for bad in ["", "5", "5 7 9\n", "05 7\n", "5  7\n", "a b\n", "5 -7\n"] {
            fs::write(role.join("revision"), bad).unwrap();
            assert_eq!(
                store.load(0),
                MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt),
                "{bad:?}"
            );
            assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        }

        // 根目录/角色目录是文件：Storage；load 读取故障 Storage。
        let dir = TempDir::new();
        let root_file = dir.0.join("memory");
        fs::write(&root_file, b"not dir").unwrap();
        let store = MemoryStore::new(root_file);
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        let role_file_dir = TempDir::new();
        let (store, root) = store_at(&role_file_dir);
        fs::create_dir_all(&root).unwrap();
        fs::write(role_dir(&root, 0), b"not dir").unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert_eq!(store.has_role_data(0), None);
        let (_dir, store, root, snapshot) = committed_role0();
        let before = fs::read(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap();
        store.set_faults(MemoryStoreFaults {
            fail_load_read: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        store.clear_faults();
        assert_eq!(store.load(0), MemoryLoad::Ready(snapshot));
        assert_eq!(
            fs::read(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap(),
            before
        );
    }

    #[test]
    fn recheck_syncs_and_reloads_with_faults() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        assert_eq!(store.recheck(0), MemoryLoad::Ready(MemorySnapshot::empty()));
        assert!(!root.exists());
        let snap = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &snap);
        assert_eq!(store.recheck(0), MemoryLoad::Ready(snap.clone()));
        store.set_faults(MemoryStoreFaults {
            fail_recheck_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(
            store.recheck(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        store.clear_faults();
        assert_eq!(store.recheck(0), MemoryLoad::Ready(snap));
        fs::write(role_dir(&root, 0).join("current"), b"bad").unwrap();
        assert_eq!(
            store.recheck(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
    }

    #[test]
    fn derived_files_rebuild_from_snapshot_without_resurrecting_corrected_or_removed() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let mut core = entry("m_0", MemoryState::Current, MemoryScope::Core);
        core.title = "核心事实".to_string();
        core.body = "核心正文".to_string();
        core.tags = vec!["核心".to_string()];
        let mut detail = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        detail.title = "明细事实".to_string();
        detail.body = "明细正文".to_string();
        detail.tags = vec!["旅行".to_string()];
        let mut retracted = retracted_entry("m_2");
        retracted.title = "误记旧说".to_string();
        retracted.body = "误记正文".to_string();
        let removed = removed_entry("m_3");
        let snap = snapshot(1, vec![core, detail, retracted, removed]);
        commit_ok(&store, 0, &snap);
        let gen = gen_dir(&root, 0, 1);

        let check_derived = |gen: &Path| {
            let core_md = fs::read_to_string(gen.join("core.md")).unwrap();
            assert!(core_md.contains("核心事实"));
            assert!(core_md.contains("核心正文"));
            assert!(!core_md.contains("明细正文"));
            assert!(!core_md.contains("误记正文"));
            let corrections = fs::read_to_string(gen.join("corrections.md")).unwrap();
            assert!(corrections.contains("之前记错了，不再作为事实"));
            assert!(corrections.contains("误记旧说"));
            assert!(corrections.contains("误记正文"));
            assert!(corrections.contains("m_3（已移除）"));
            let index = fs::read_to_string(gen.join("index.md")).unwrap();
            assert!(index.contains("## 旅行（1）"));
            assert!(index.contains("明细事实"));
            assert!(!index.contains("误记旧说"));
            let search_text = fs::read_to_string(gen.join("search.json")).unwrap();
            let search: Value = serde_json::from_str(&search_text).unwrap();
            assert_eq!(search["built_for_native_revision"], 1);
            let ids: Vec<String> = search["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["id"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(ids, vec!["m_0".to_string(), "m_1".to_string()]);
            assert!(!search_text.contains("误记"));
            assert_eq!(dir_names(&gen.join("details")), vec!["m_1.md".to_string()]);
        };
        check_derived(&gen);

        // 删除全部派生：load 自动重建，已纠正/已移除内容不复活。
        for name in ["core.md", "corrections.md", "index.md", "search.json"] {
            fs::remove_file(gen.join(name)).unwrap();
        }
        fs::remove_dir_all(gen.join("details")).unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        check_derived(&gen);

        // 删除 search 与明细：load 补齐。
        fs::remove_file(gen.join("search.json")).unwrap();
        fs::remove_file(gen.join("details").join("m_1.md")).unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        check_derived(&gen);

        // search.json built_for 不匹配：load 重建。
        fs::write(
            gen.join("search.json"),
            br#"{"built_for_native_revision":0,"entries":[]}"#,
        )
        .unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        check_derived(&gen);

        // 旧明细残留（含已纠正/已移除 id）由显式 rebuild 清除。
        fs::write(gen.join("details").join("m_99.md"), "旧残留".as_bytes()).unwrap();
        fs::write(gen.join("details").join("m_2.md"), "误记旧说".as_bytes()).unwrap();
        fs::write(gen.join("details").join("m_3.md"), "已移除".as_bytes()).unwrap();
        assert_eq!(store.rebuild_derived(0), Ok(()));
        check_derived(&gen);
        for stale in ["m_99.md", "m_2.md", "m_3.md"] {
            assert!(!gen.join("details").join(stale).exists(), "{stale}");
        }

        // 重建失败不改变 Ready，可重试。
        fs::remove_file(gen.join("core.md")).unwrap();
        store.set_faults(MemoryStoreFaults {
            fail_rebuild_derived: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        assert!(!gen.join("core.md").exists());
        assert_eq!(store.rebuild_derived(0), Err(()));
        store.clear_faults();
        assert_eq!(store.rebuild_derived(0), Ok(()));
        check_derived(&gen);

        // 空记忆无派生可建；已提交的空快照也写固定占位。
        let empty_dir = TempDir::new();
        let (empty_store, empty_root) = store_at(&empty_dir);
        assert_eq!(empty_store.rebuild_derived(5), Ok(()));
        assert!(!role_dir(&empty_root, 5).exists());
        let empty_snap = snapshot(1, vec![]);
        commit_ok(&empty_store, 0, &empty_snap);
        assert_eq!(empty_store.load(0), MemoryLoad::Ready(empty_snap));
        assert_eq!(empty_store.rebuild_derived(0), Ok(()));
        let empty_gen = gen_dir(&empty_root, 0, 1);
        assert!(fs::read_to_string(empty_gen.join("core.md"))
            .unwrap()
            .contains("（无）"));
        assert!(fs::read_to_string(empty_gen.join("corrections.md"))
            .unwrap()
            .contains("（无）"));
        assert!(fs::read_to_string(empty_gen.join("index.md"))
            .unwrap()
            .contains("（无）"));
        let empty_search: Value =
            serde_json::from_slice(&fs::read(empty_gen.join("search.json")).unwrap()).unwrap();
        assert_eq!(empty_search["built_for_native_revision"], 1);
        assert!(empty_search["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn snapshot_roundtrip_preserves_all_states_links_and_sources() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let mut old = past_entry("m_0", MemoryScope::Core);
        old.title = "旧核心".to_string();
        old.body = "旧核心正文".to_string();
        let mut current = entry("m_1", MemoryState::Current, MemoryScope::Core);
        current.title = "新核心".to_string();
        current.body = "新核心正文".to_string();
        current.version = 2;
        old.links.superseded_by = Some("m_1".to_string());
        current.links.supersedes = Some("m_0".to_string());
        let mut retracted = retracted_entry("m_2");
        retracted.title = "误记".to_string();
        retracted.body = "误记正文".to_string();
        retracted.source = source_organize(2);
        let mut corrected = entry("m_3", MemoryState::Current, MemoryScope::Detail);
        corrected.title = "更正事实".to_string();
        corrected.body = "更正正文".to_string();
        corrected.links.corrects = Some("m_2".to_string());
        retracted.links.corrected_by = Some("m_3".to_string());
        let removed = removed_entry("m_4");
        let past_detail = past_entry("m_5", MemoryScope::Detail);
        let snap = snapshot(
            1,
            vec![old, current, retracted, corrected, removed, past_detail],
        );
        commit_ok(&store, 0, &snap);
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        memory::validate_snapshot(&snap).unwrap();
        let role = role_dir(&root, 0);
        let core_md = fs::read_to_string(gen_dir(&root, 0, 1).join("core.md")).unwrap();
        assert!(core_md.contains("旧核心"));
        assert!(core_md.contains("新核心"));
        assert!(!core_md.contains("误记正文"));
        assert_eq!(
            dir_names(&gen_dir(&root, 0, 1).join("details")),
            vec!["m_3.md".to_string(), "m_5.md".to_string()]
        );
        let corrections = fs::read_to_string(gen_dir(&root, 0, 1).join("corrections.md")).unwrap();
        assert!(corrections.contains("误记正文"));
        assert!(corrections.contains("m_4（已移除）"));
        let search: Value =
            serde_json::from_slice(&fs::read(gen_dir(&root, 0, 1).join("search.json")).unwrap())
                .unwrap();
        let ids: Vec<String> = search["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            ids,
            vec![
                "m_0".to_string(),
                "m_1".to_string(),
                "m_3".to_string(),
                "m_5".to_string()
            ]
        );
        // 重启后从磁盘读取一致。
        let restarted = MemoryStore::new(root);
        assert_eq!(restarted.load(0), MemoryLoad::Ready(snap));
        assert!(role.join("current").is_file());
    }

    #[test]
    fn clear_role_removes_all_content_and_advances_revision_once() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let snap = snapshot(
            1,
            vec![
                entry("m_0", MemoryState::Current, MemoryScope::Core),
                entry("m_1", MemoryState::Current, MemoryScope::Detail),
            ],
        );
        commit_ok(&store, 0, &snap);
        commit_ok(
            &store,
            1,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        fs::write(root.join("keep.txt"), b"keep").unwrap();
        let role0 = role_dir(&root, 0);
        fs::write(role0.join("stray.txt"), b"stray").unwrap();
        fs::write(role0.join("current.tmp"), b"tmp").unwrap();

        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(dir_names(&role0), vec!["revision".to_string()]);
        assert_eq!(fs::read_to_string(role0.join("revision")).unwrap(), "2 2\n");
        let expected_empty = empty_with_revisions(2, 2);
        assert_eq!(store.load(0), MemoryLoad::Ready(expected_empty.clone()));
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(
            store.load(1),
            MemoryLoad::Ready(snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)]
            ))
        );
        assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"keep");

        // 再次清除不重复推进。
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role0.join("revision")).unwrap(), "2 2\n");
        assert_eq!(store.load(0), MemoryLoad::Ready(expected_empty));

        assert_eq!(store.clear_role(1), MemoryClearOutcome::Cleared);
        assert_eq!(
            fs::read_to_string(role_dir(&root, 1).join("revision")).unwrap(),
            "2 2\n"
        );
        assert_eq!(store.load(1), MemoryLoad::Ready(empty_with_revisions(2, 2)));

        // 缺失与已空角色目录：不创建、不写 revision、不推进。
        assert_eq!(store.clear_role(9), MemoryClearOutcome::Cleared);
        assert!(!role_dir(&root, 9).exists());
        let empty_dir = role_dir(&root, 8);
        fs::create_dir_all(&empty_dir).unwrap();
        assert_eq!(store.clear_role(8), MemoryClearOutcome::Cleared);
        assert_eq!(dir_names(&empty_dir), Vec::<String>::new());

        // 只有未知文件/临时文件的角色目录也能清除，不产生修订号。
        let stray_dir = role_dir(&root, 7);
        fs::create_dir_all(&stray_dir).unwrap();
        fs::write(stray_dir.join("notes.txt"), b"notes").unwrap();
        fs::write(stray_dir.join("x.tmp"), b"tmp").unwrap();
        assert_eq!(store.clear_role(7), MemoryClearOutcome::Cleared);
        assert_eq!(dir_names(&stray_dir), Vec::<String>::new());
        assert_eq!(store.load(7), MemoryLoad::Ready(MemorySnapshot::empty()));
    }

    #[test]
    fn clear_role_clears_corrupt_or_newer_content_and_best_effort_advances_revision() {
        // 当前快照可读时以快照修订号为准，忽略陈旧/异常 revision 元数据。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        fs::write(role.join("revision"), b"9 9\n").unwrap();
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "2 2\n");
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(2, 2)));

        // 可解析修订号的校验失败快照：按 memory/native+1 推进。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        fs::create_dir_all(role.join("gen-1")).unwrap();
        fs::write(role.join("current"), b"1\n").unwrap();
        let mut invalid = snapshot(
            4,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        invalid
            .entries
            .push(entry("m_0", MemoryState::Current, MemoryScope::Core));
        fs::write(
            role.join("gen-1").join("snapshot.json"),
            serde_json::to_vec(&invalid).unwrap(),
        )
        .unwrap();
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "5 5\n");
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(5, 5)));

        // 高版本快照：清除仍删除内容并尽量推进修订号。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        fs::create_dir_all(role.join("gen-1")).unwrap();
        fs::write(role.join("current"), b"1\n").unwrap();
        let newer = br#"{"version":2,"memory_revision":6,"native_revision":6,"next_entry_seq":0,"organized_turns":[],"entries":[]}"#;
        fs::write(role.join("gen-1").join("snapshot.json"), newer).unwrap();
        assert_eq!(
            store.role_clear_block(0),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Newer)
        );
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "7 7\n");
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(7, 7)));

        // 无法解析的快照：删除全部内容，无修订号可保留。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        fs::create_dir_all(role.join("gen-1")).unwrap();
        fs::write(role.join("current"), b"1\n").unwrap();
        fs::write(role.join("gen-1").join("snapshot.json"), b"not json").unwrap();
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(dir_names(&role), Vec::<String>::new());
        assert_eq!(store.load(0), MemoryLoad::Ready(MemorySnapshot::empty()));
    }

    #[test]
    fn clear_role_faults_are_incomplete_and_retry_idempotently() {
        // revision 写入失败：内容不变。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        let role = role_dir(&root, 0);
        store.set_faults(MemoryStoreFaults {
            fail_clear_revision_write: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert!(gen_dir(&root, 0, 1).exists());
        assert!(role.join("current").exists());
        assert!(!role.join("revision").exists());
        store.clear_faults();
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "2 2\n");

        // 删除失败：重试后不重复推进修订号。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        let role = role_dir(&root, 0);
        store.set_faults(MemoryStoreFaults {
            fail_clear_remove: Some("gen-1/snapshot.json".to_string()),
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "2 2\n");
        store.clear_faults();
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "2 2\n");
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(2, 2)));

        // 已清除状态在目录同步故障下仍按未完成处理；故障解除后完成。
        store.set_faults(MemoryStoreFaults {
            fail_clear_role_dir_sync: true,
            ..MemoryStoreFaults::default()
        });
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert_eq!(fs::read_to_string(role.join("revision")).unwrap(), "2 2\n");
        store.clear_faults();
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);

        // 角色目录同步失败与根目录同步失败：内容已删，重试完成且修订号不变。
        for fault in [
            MemoryStoreFaults {
                fail_clear_role_dir_sync: true,
                ..MemoryStoreFaults::default()
            },
            MemoryStoreFaults {
                fail_clear_root_sync: true,
                ..MemoryStoreFaults::default()
            },
        ] {
            let dir = TempDir::new();
            let (store, root) = store_at(&dir);
            commit_ok(
                &store,
                0,
                &snapshot(
                    1,
                    vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
                ),
            );
            store.set_faults(fault);
            assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
            assert_eq!(
                fs::read_to_string(role_dir(&root, 0).join("revision")).unwrap(),
                "2 2\n"
            );
            assert!(!gen_dir(&root, 0, 1).exists());
            store.clear_faults();
            assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
            assert_eq!(
                fs::read_to_string(role_dir(&root, 0).join("revision")).unwrap(),
                "2 2\n"
            );
        }
    }

    #[test]
    fn commit_after_clear_uses_revision_metadata_and_restarts_generation() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Cleared);
        let next = snapshot(
            3,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &next);
        let role = role_dir(&root, 0);
        assert_eq!(fs::read_to_string(role.join("current")).unwrap(), "1\n");
        assert!(gen_dir(&root, 0, 1).join("snapshot.json").is_file());
        assert!(!gen_dir(&root, 0, 2).exists());
        assert!(!role.join("revision").exists());
        assert_eq!(store.load(0), MemoryLoad::Ready(next));
        let next2 = snapshot(
            4,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &next2);
        assert_eq!(fs::read_to_string(role.join("current")).unwrap(), "2\n");
        assert!(gen_dir(&root, 0, 2).exists());
        assert!(!gen_dir(&root, 0, 1).exists());
    }

    #[test]
    fn has_role_data_and_role_clear_block_classify_states() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        fs::create_dir_all(&role).unwrap();
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        fs::write(role.join("current.tmp"), b"tmp").unwrap();
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        fs::write(role.join("revision"), b"5 7\n").unwrap();
        assert_eq!(store.has_role_data(0), Some(false));
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(store.load(0), MemoryLoad::Ready(empty_with_revisions(5, 7)));
        fs::remove_file(role.join("revision")).unwrap();
        // 有效 load 已尽力清理临时文件。
        assert!(!role.join("current.tmp").exists());
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        assert_eq!(store.has_role_data(0), Some(true));
        assert_eq!(store.role_clear_block(0), None);

        // 高版本：阻止 UnsupportedVersion，has 仍 true。
        let newer = br#"{"version":2,"memory_revision":6,"native_revision":6,"entries":[]}"#;
        fs::write(gen_dir(&root, 0, 1).join("snapshot.json"), newer).unwrap();
        assert_eq!(store.has_role_data(0), Some(true));
        assert_eq!(
            store.role_clear_block(0),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        // 损坏：阻止 Storage。
        fs::write(gen_dir(&root, 0, 1).join("snapshot.json"), b"bad").unwrap();
        assert_eq!(store.has_role_data(0), Some(true));
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));

        // 未知残留与无效 revision 视为异常；角色 1 不影响角色 0。
        let role_one = role_dir(&root, 1);
        fs::create_dir_all(&role_one).unwrap();
        fs::write(role_one.join("notes.txt"), b"x").unwrap();
        assert_eq!(store.has_role_data(1), None);
        fs::remove_file(role_one.join("notes.txt")).unwrap();
        fs::write(role_one.join("revision"), b"bad").unwrap();
        assert_eq!(store.has_role_data(1), None);
        assert_eq!(store.role_clear_block(1), Some(ClearBlockReason::Storage));
        assert_eq!(store.has_role_data(0), Some(true));
    }

    #[test]
    fn roles_use_separate_directories_and_do_not_touch_other_roles() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role0_snap = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        let role1_snap = snapshot(
            1,
            vec![entry("m_1", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &role0_snap);
        commit_ok(&store, 1, &role1_snap);
        assert!(role_dir(&root, 0).join("current").is_file());
        assert!(role_dir(&root, 1).join("current").is_file());
        assert!(!root.join("current").exists());
        assert!(!root.join("gen-1").exists());
        fs::write(root.join("other.txt"), b"other").unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(role0_snap.clone()));
        assert_eq!(store.load(1), MemoryLoad::Ready(role1_snap));
        assert_eq!(store.load(2), MemoryLoad::Ready(MemorySnapshot::empty()));
        assert_eq!(store.has_role_data(2), Some(false));
        let role1_next = snapshot(
            2,
            vec![entry("m_1", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 1, &role1_next);
        assert_eq!(store.load(0), MemoryLoad::Ready(role0_snap.clone()));
        assert_eq!(store.clear_role(1), MemoryClearOutcome::Cleared);
        assert_eq!(store.load(0), MemoryLoad::Ready(role0_snap));
        assert_eq!(fs::read(root.join("other.txt")).unwrap(), b"other");
        assert_eq!(store.load(1), MemoryLoad::Ready(empty_with_revisions(3, 3)));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_followed_and_clear_is_incomplete() {
        use std::os::unix::fs::symlink;

        // 角色目录是符号链接。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let outside = dir.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("victim.txt"), b"victim").unwrap();
        fs::create_dir_all(&root).unwrap();
        symlink(&outside, role_dir(&root, 0)).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        assert_eq!(store.has_role_data(0), None);
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert!(fs::symlink_metadata(role_dir(&root, 0))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(outside.join("victim.txt")).unwrap(), b"victim");
        assert!(!outside.join("current").exists());

        // current 符号链接。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        let role = role_dir(&root, 0);
        let victim = dir.0.join("victim");
        fs::write(&victim, b"9\n").unwrap();
        fs::remove_file(role.join("current")).unwrap();
        symlink(&victim, role.join("current")).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        assert_eq!(store.has_role_data(0), None);
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert!(fs::symlink_metadata(role.join("current"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&victim).unwrap(), b"9\n");
        assert!(gen_dir(&root, 0, 1).join("snapshot.json").is_file());
        assert!(!role.join("revision").exists());

        // snapshot 符号链接。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        let snapshot_path = gen_dir(&root, 0, 1).join("snapshot.json");
        let victim = dir.0.join("snapshot-victim.json");
        fs::write(&victim, b"{}").unwrap();
        fs::remove_file(&snapshot_path).unwrap();
        symlink(&victim, &snapshot_path).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert!(fs::symlink_metadata(&snapshot_path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&victim).unwrap(), b"{}");

        // 无 current 时 revision 是符号链接。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let role = role_dir(&root, 0);
        fs::create_dir_all(&role).unwrap();
        let victim = dir.0.join("revision-victim");
        fs::write(&victim, b"3 3\n").unwrap();
        symlink(&victim, role.join("revision")).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Storage)
        );
        assert_eq!(store.has_role_data(0), None);
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert_eq!(fs::read(&victim).unwrap(), b"3 3\n");

        // 派生 details 是符号链接：load 仍 Ready、rebuild Err、clear Incomplete，不触碰外部。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Detail)],
            ),
        );
        let gen = gen_dir(&root, 0, 1);
        let outside = dir.0.join("outside-details");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("victim.txt"), b"victim").unwrap();
        fs::remove_dir_all(gen.join("details")).unwrap();
        symlink(&outside, gen.join("details")).unwrap();
        let snap = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Detail)],
        );
        assert_eq!(store.load(0), MemoryLoad::Ready(snap));
        assert_eq!(store.rebuild_derived(0), Err(()));
        assert_eq!(store.clear_role(0), MemoryClearOutcome::Incomplete);
        assert!(fs::symlink_metadata(gen.join("details"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(outside.join("victim.txt")).unwrap(), b"victim");

        // current.tmp 是符号链接：提交不跟随，替换链接本身。
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        commit_ok(
            &store,
            0,
            &snapshot(
                1,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        let victim = dir.0.join("tmp-victim");
        fs::write(&victim, b"victim").unwrap();
        symlink(&victim, role_dir(&root, 0).join("current.tmp")).unwrap();
        commit_ok(
            &store,
            0,
            &snapshot(
                2,
                vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
            ),
        );
        assert_eq!(fs::read(&victim).unwrap(), b"victim");
        assert_eq!(
            fs::read_to_string(role_dir(&root, 0).join("current")).unwrap(),
            "2\n"
        );
    }

    #[test]
    fn transferable_persists_across_restart_and_missing_or_invalid_fields_are_rejected() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);

        // 存储值是权威：内容与判定不一致的值也原样持久化、视图原样返回。
        let stored_true = entry("m_0", MemoryState::Current, MemoryScope::Core);
        let mut stored_false = entry("m_1", MemoryState::Current, MemoryScope::Detail);
        stored_false.transferable = false;
        let mut stored_odd = entry("m_2", MemoryState::Current, MemoryScope::Detail);
        stored_odd.title = "关于那件事".to_string();
        stored_odd.body = "她说的那件事。".to_string();
        stored_odd.tags.clear();
        stored_odd.transferable = true;
        let snap = snapshot(1, vec![stored_true, stored_false, stored_odd]);
        commit_ok(&store, 0, &snap);
        let snapshot_json: Value =
            serde_json::from_slice(&fs::read(gen_dir(&root, 0, 1).join("snapshot.json")).unwrap())
                .unwrap();
        assert_eq!(snapshot_json["entries"][0]["transferable"], true);
        assert_eq!(snapshot_json["entries"][1]["transferable"], false);
        assert_eq!(snapshot_json["entries"][2]["transferable"], true);
        assert_eq!(store.load(0), MemoryLoad::Ready(snap.clone()));
        let restarted = MemoryStore::new(root.clone());
        assert_eq!(restarted.load(0), MemoryLoad::Ready(snap.clone()));
        let loaded = match restarted.load(0) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("unexpected load: {other:?}"),
        };
        assert!(loaded.entries[0].view().transferable);
        assert!(!loaded.entries[1].view().transferable);
        assert!(loaded.entries[2].view().transferable);

        // 缺失 transferable 或非布尔：反序列化失败 → Corrupt，不猜测、不放行。
        let snapshot_path = gen_dir(&root, 0, 1).join("snapshot.json");
        let mut missing = snapshot_json.clone();
        missing["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("transferable");
        fs::write(&snapshot_path, serde_json::to_vec(&missing).unwrap()).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        let mut wrong_type = snapshot_json.clone();
        wrong_type["entries"][0]["transferable"] = Value::String("true".to_string());
        fs::write(&snapshot_path, serde_json::to_vec(&wrong_type).unwrap()).unwrap();
        assert_eq!(
            store.load(0),
            MemoryLoad::Unavailable(MemoryUnavailableReason::Corrupt)
        );
        fs::write(&snapshot_path, serde_json::to_vec(&snapshot_json).unwrap()).unwrap();
        assert_eq!(store.load(0), MemoryLoad::Ready(snap));
    }

    #[test]
    fn correction_and_removal_transferable_values_roundtrip_through_commit() {
        let dir = TempDir::new();
        let (store, root) = store_at(&dir);
        let first = snapshot(
            1,
            vec![entry("m_0", MemoryState::Current, MemoryScope::Core)],
        );
        commit_ok(&store, 0, &first);

        // 「之前记错了」新条目按纯函数判定为 true。
        let second = memory::apply_user_correction(
            &first,
            "m_0",
            UserCorrectionAction::Mistaken,
            Some("你实际上喜欢咖啡"),
            None,
            "2026-12-31T10:00:00Z",
        )
        .unwrap();
        assert!(second.entries[0].transferable);
        assert!(second.entries[1].transferable);
        commit_ok(&store, 0, &second);

        // 「现在变了」新条目含上下文指代：保守 false；旧条内容不变保持 true。
        let corrected_id = second.entries[1].id.clone();
        let third = memory::apply_user_correction(
            &second,
            &corrected_id,
            UserCorrectionAction::Changed,
            Some("她说的那件事"),
            Some("2026-12-31"),
            "2026-12-31T11:00:00Z",
        )
        .unwrap();
        assert!(third.entries[1].transferable);
        assert!(!third.entries[2].transferable);
        commit_ok(&store, 0, &third);

        // 移除过去条目：清空内容后 false；指向它的关系被清除但内容不变、资格保持 true。
        let removed_id = third.entries[1].id.clone();
        let fourth = memory::apply_user_correction(
            &third,
            &removed_id,
            UserCorrectionAction::Remove,
            None,
            None,
            "2026-12-31T12:00:00Z",
        )
        .unwrap();
        assert_eq!(fourth.entries[1].state, MemoryState::Removed);
        assert!(fourth.entries[0].transferable);
        assert!(!fourth.entries[1].transferable);
        assert!(!fourth.entries[2].transferable);
        commit_ok(&store, 0, &fourth);

        let restarted = MemoryStore::new(root);
        assert_eq!(restarted.load(0), MemoryLoad::Ready(fourth.clone()));
        let loaded = match restarted.load(0) {
            MemoryLoad::Ready(snapshot) => snapshot,
            other => panic!("unexpected load: {other:?}"),
        };
        let values: Vec<bool> = loaded
            .entries
            .iter()
            .map(|entry| entry.view().transferable)
            .collect();
        assert_eq!(values, vec![true, false, false]);
    }
}

//! 按角色目录的对话存档：原子读写、损坏隔离、清除标记范围与存档阻止。
//! 只读写调用方给出的 `chat` 根目录及其规范角色目录，不触碰其他存档或诊断文件。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::clear::{ClearBlockReason, ClearScope, ClearScopeKind};
use super::conversation::{Conversation, CONVERSATION_VERSION};

#[cfg(test)]
use std::cell::RefCell;

pub const CONVERSATION_FILE_NAME: &str = "conversation.v1.json";
const TMP_FILE_NAME: &str = "conversation.v1.json.tmp";
pub const CLEAR_MARKER_FILE_NAME: &str = "conversation.v1.json.clear";
const CLEAR_MARKER_TMP_FILE_NAME: &str = "conversation.v1.json.clear.tmp";
const CORRUPT_PREFIX: &str = "conversation.v1.json.corrupt-";
const ROLE_DIR_PREFIX: &str = "role-";
const CLEAR_MARKER_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearMarkerState {
    /// 对话根目录不存在，或标记确认不存在且根目录同步成功。
    Absent,
    /// 标记存在，已确认可读、格式合法且文件与根目录同步成功。
    /// 旧格式空文件按仅清除默认角色（ID 0）处理。
    Present(ClearScope),
    /// 读取、解析或同步失败，或标记不是普通文件；无法确认状态，保留原文件。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerWriteOutcome {
    /// 标记已写入、同步并同步所在根目录。
    Written,
    /// 已确认标记不存在且清除未开始。
    NotWritten,
    /// 无法确定标记是否落盘或持久（含旧标记仍可能存在）。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearFilesOutcome {
    /// 该角色已知对话存档文件均不存在且变更已同步确认。
    Cleared,
    /// 删除失败、角色目录或已知文件为符号链接/非目录、或同步失败；需保留标记并重试。
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerRemovalOutcome {
    /// 标记已移除且所在目录同步成功。
    RemovedSynced,
    /// 标记已不可见但目录同步失败，需待核实。
    RemovedUnsynced,
    /// 标记仍存在（移除失败）。
    StillPresent,
    /// 无法确认标记是否仍存在。
    Unknown,
}

/// 目录同步点；仅用于区分测试失败注入，不影响生产行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncPoint {
    MarkerAbsent,
    MarkerPresent,
    MarkerWrite,
    MarkerRemove,
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct StoreFaults {
    pub fail_marker_create: bool,
    pub fail_marker_read: bool,
    pub fail_marker_file_sync: bool,
    pub fail_marker_present_dir_sync: bool,
    pub fail_marker_absent_dir_sync: bool,
    pub fail_marker_write_file_sync: bool,
    pub fail_marker_write_rename: bool,
    pub fail_marker_write_dir_sync: bool,
    pub fail_marker_remove: bool,
    pub fail_marker_remove_dir_sync: bool,
    pub fail_clear_remove: Option<String>,
    pub fail_clear_remove_in_role: Option<(u64, String)>,
    pub fail_clear_remove_role_dir: Option<u64>,
    pub fail_clear_role_dir_sync: Option<u64>,
    pub fail_clear_dir_sync: bool,
    pub fail_clear_dir_sync_in_role: Option<u64>,
    pub fail_list_files: bool,
    pub fail_list_files_in_role: Option<u64>,
    pub fail_list_role_dirs: bool,
    pub fail_clear_block_read: Option<u64>,
}

#[cfg(test)]
impl StoreFaults {
    fn fails_sync(&self, point: SyncPoint) -> bool {
        match point {
            SyncPoint::MarkerAbsent => self.fail_marker_absent_dir_sync,
            SyncPoint::MarkerPresent => self.fail_marker_present_dir_sync,
            SyncPoint::MarkerWrite => self.fail_marker_write_dir_sync,
            SyncPoint::MarkerRemove => self.fail_marker_remove_dir_sync,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded {
        conversation: Conversation,
        /// 旧文件因损坏已重命名保留，当前是新的空对话。
        corrupted: bool,
    },
    Unavailable(UnavailableReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    /// 文件版本高于当前支持；保留文件并禁用对话。
    UnsupportedVersion,
    /// 对话损坏且无法保留原文件；禁用对话，不覆盖文件。
    CorruptNotPreserved,
    /// 读取失败或角色目录不是普通目录；保留文件并禁用对话。
    Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoleDirState {
    Missing,
    Directory,
    Invalid,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearMarkerDocument {
    version: u32,
    kind: MarkerKind,
    targets: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MarkerKind {
    Current,
    All,
}

fn valid_clear_scope(scope: &ClearScope) -> bool {
    if scope.targets.is_empty() {
        return false;
    }
    if scope.targets.windows(2).any(|pair| pair[0] >= pair[1]) {
        return false;
    }
    match scope.kind {
        ClearScopeKind::Current => scope.targets.len() == 1,
        ClearScopeKind::All => true,
    }
}

fn marker_document(scope: &ClearScope) -> ClearMarkerDocument {
    ClearMarkerDocument {
        version: CLEAR_MARKER_VERSION,
        kind: match scope.kind {
            ClearScopeKind::Current => MarkerKind::Current,
            ClearScopeKind::All => MarkerKind::All,
        },
        targets: scope.targets.clone(),
    }
}

fn parse_clear_scope(bytes: &[u8]) -> Option<ClearScope> {
    let document: ClearMarkerDocument = serde_json::from_slice(bytes).ok()?;
    if document.version != CLEAR_MARKER_VERSION {
        return None;
    }
    let scope = ClearScope {
        kind: match document.kind {
            MarkerKind::Current => ClearScopeKind::Current,
            MarkerKind::All => ClearScopeKind::All,
        },
        targets: document.targets,
    };
    if !valid_clear_scope(&scope) {
        return None;
    }
    Some(scope)
}

fn role_dir_name(role_id: u64) -> String {
    format!("{ROLE_DIR_PREFIX}{role_id}")
}

/// 解析根目录下的角色目录名；只接受 `role-<N>`（N > 0、十进制无前导零）。
fn parse_role_dir_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(ROLE_DIR_PREFIX)?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    digits.parse::<u64>().ok()
}

pub struct Store {
    dir: PathBuf,
    #[cfg(test)]
    faults: RefCell<StoreFaults>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            #[cfg(test)]
            faults: RefCell::new(StoreFaults::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_faults(&self, faults: StoreFaults) {
        *self.faults.borrow_mut() = faults;
    }

    #[cfg(test)]
    pub(crate) fn clear_faults(&self) {
        *self.faults.borrow_mut() = StoreFaults::default();
    }

    #[cfg(test)]
    fn faults<T>(&self, read: impl FnOnce(&StoreFaults) -> T) -> T {
        read(&self.faults.borrow())
    }

    /// 默认角色（ID 0）使用根目录；其他角色使用 `role-<N>/`（N > 0）。
    fn role_dir(&self, role_id: u64) -> PathBuf {
        if role_id == 0 {
            self.dir.clone()
        } else {
            self.dir.join(role_dir_name(role_id))
        }
    }

    fn role_dir_state(&self, role_id: u64) -> RoleDirState {
        if role_id == 0 {
            match fs::metadata(&self.dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => RoleDirState::Missing,
                Ok(metadata) if metadata.is_dir() => RoleDirState::Directory,
                _ => RoleDirState::Invalid,
            }
        } else {
            // 角色目录必须是根目录内的真实目录，拒绝符号链接指向根目录之外。
            match fs::symlink_metadata(self.role_dir(role_id)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => RoleDirState::Missing,
                Ok(metadata) if metadata.file_type().is_dir() => RoleDirState::Directory,
                _ => RoleDirState::Invalid,
            }
        }
    }

    /// 读取、隔离、恢复或写入对话前检查清除标记及其持久性。
    pub fn check_clear_marker(&self) -> ClearMarkerState {
        match fs::metadata(&self.dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ClearMarkerState::Absent;
            }
            Err(_) => return ClearMarkerState::Unknown,
            Ok(metadata) if !metadata.is_dir() => return ClearMarkerState::Unknown,
            Ok(_) => {}
        }
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        match fs::symlink_metadata(&marker) {
            Ok(metadata) if metadata.file_type().is_file() => {
                #[cfg(test)]
                if self.faults(|faults| faults.fail_marker_file_sync) {
                    return ClearMarkerState::Unknown;
                }
                let mut file = match File::open(&marker) {
                    Ok(file) => file,
                    Err(_) => return ClearMarkerState::Unknown,
                };
                if file.sync_all().is_err() {
                    return ClearMarkerState::Unknown;
                }
                let mut bytes = Vec::new();
                #[cfg(test)]
                if self.faults(|faults| faults.fail_marker_read) {
                    return ClearMarkerState::Unknown;
                }
                if file.read_to_end(&mut bytes).is_err() {
                    return ClearMarkerState::Unknown;
                }
                // 旧版清除标记为空文件，只指向默认角色；畸形或不可读不是旧标记。
                let scope = if bytes.is_empty() {
                    ClearScope::current(0)
                } else {
                    match parse_clear_scope(&bytes) {
                        Some(scope) => scope,
                        None => return ClearMarkerState::Unknown,
                    }
                };
                if self.sync_dir(SyncPoint::MarkerPresent) {
                    ClearMarkerState::Present(scope)
                } else {
                    ClearMarkerState::Unknown
                }
            }
            Ok(_) => ClearMarkerState::Unknown,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if self.sync_dir(SyncPoint::MarkerAbsent) {
                    ClearMarkerState::Absent
                } else {
                    ClearMarkerState::Unknown
                }
            }
            Err(_) => ClearMarkerState::Unknown,
        }
    }

    /// 原子写入带范围与目标的清除标记：临时文件完整写入、同步后替换标记并同步根目录。
    /// 已存在任何标记项（合法、旧格式、畸形或非普通文件）时拒绝覆盖并返回 `Unknown`。
    pub fn write_clear_marker(&self, scope: &ClearScope) -> MarkerWriteOutcome {
        if !valid_clear_scope(scope) {
            return MarkerWriteOutcome::Unknown;
        }
        let bytes = match serde_json::to_vec(&marker_document(scope)) {
            Ok(bytes) => bytes,
            Err(_) => return MarkerWriteOutcome::Unknown,
        };
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        // 已存在的标记（含旧格式、畸形或非普通文件）是恢复依据，绝不覆盖。
        match fs::symlink_metadata(&marker) {
            Ok(_) => return MarkerWriteOutcome::Unknown,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return MarkerWriteOutcome::Unknown,
        }
        #[cfg(test)]
        if self.faults(|faults| faults.fail_marker_create) {
            return self.marker_pre_commit_failure();
        }
        if fs::create_dir_all(&self.dir).is_err() {
            return self.marker_pre_commit_failure();
        }
        let tmp = self.dir.join(CLEAR_MARKER_TMP_FILE_NAME);
        // 先移除遗留临时项（含符号链接），再用 create_new 写入，避免跟随链接写到根目录之外。
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return self.marker_pre_commit_failure(),
        }
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => file,
            Err(_) => return self.marker_pre_commit_failure(),
        };
        let mut written = file.write_all(&bytes).is_ok();
        #[cfg(test)]
        if written && self.faults(|faults| faults.fail_marker_write_file_sync) {
            written = false;
        }
        if written {
            written = file.sync_all().is_ok();
        }
        drop(file);
        if !written {
            let _ = fs::remove_file(&tmp);
            return self.marker_pre_commit_failure();
        }
        #[cfg(test)]
        if self.faults(|faults| faults.fail_marker_write_rename) {
            let _ = fs::remove_file(&tmp);
            return self.marker_pre_commit_failure();
        }
        if fs::rename(&tmp, &marker).is_err() {
            let _ = fs::remove_file(&tmp);
            return self.marker_pre_commit_failure();
        }
        if self.sync_dir(SyncPoint::MarkerWrite) {
            MarkerWriteOutcome::Written
        } else {
            MarkerWriteOutcome::Unknown
        }
    }

    /// 提交前失败：只有确认标记不存在才算未写入；旧标记仍可能存在时一律不明。
    fn marker_pre_commit_failure(&self) -> MarkerWriteOutcome {
        if self.confirm_marker_absent() {
            MarkerWriteOutcome::NotWritten
        } else {
            MarkerWriteOutcome::Unknown
        }
    }

    /// 最后移除标记并同步所在目录；标记缺失时也同步目录确认缺失持久。
    pub fn remove_clear_marker(&self) -> MarkerRemovalOutcome {
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        #[cfg(test)]
        if self.faults(|faults| faults.fail_marker_remove) {
            return match fs::symlink_metadata(&marker) {
                Ok(_) => MarkerRemovalOutcome::StillPresent,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.confirm_marker_absent_outcome()
                }
                Err(_) => MarkerRemovalOutcome::Unknown,
            };
        }
        match fs::remove_file(&marker) {
            Ok(()) => self.confirm_marker_absent_outcome(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.confirm_marker_absent_outcome()
            }
            Err(_) => match fs::symlink_metadata(&marker) {
                Ok(_) => MarkerRemovalOutcome::StillPresent,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.confirm_marker_absent_outcome()
                }
                Err(_) => MarkerRemovalOutcome::Unknown,
            },
        }
    }

    /// 删除该角色的已知对话存档并确认持久；只处理已知名称，不递归、不删其他文件。
    /// 默认角色只删根目录已知文件。其他角色删完已知文件后移除空目录并同步根目录；
    /// 目录仍有未知文件时保留目录与未知文件，同步该角色目录自身后返回 `Cleared`。
    /// 角色目录或已知文件为符号链接/非目录、删除失败或无法确认目录内容时返回 `Incomplete`。
    pub fn clear_role_files(&self, role_id: u64) -> ClearFilesOutcome {
        if role_id == 0 {
            self.clear_root_conversation_files()
        } else {
            self.clear_role_subdir_conversation_files(role_id)
        }
    }

    fn clear_root_conversation_files(&self) -> ClearFilesOutcome {
        match self.role_dir_state(0) {
            RoleDirState::Missing => return ClearFilesOutcome::Cleared,
            RoleDirState::Invalid => return ClearFilesOutcome::Incomplete,
            RoleDirState::Directory => {}
        }
        let dir = self.role_dir(0);
        let paths = match self.known_paths_for(0, &dir) {
            Ok(paths) => paths,
            Err(()) => return ClearFilesOutcome::Incomplete,
        };
        if !self.remove_known_files(0, &paths) {
            return ClearFilesOutcome::Incomplete;
        }
        match self.known_paths_for(0, &dir) {
            Ok(paths) if paths.is_empty() => {}
            _ => return ClearFilesOutcome::Incomplete,
        }
        if self.sync_clear_root(0) {
            ClearFilesOutcome::Cleared
        } else {
            ClearFilesOutcome::Incomplete
        }
    }

    fn clear_role_subdir_conversation_files(&self, role_id: u64) -> ClearFilesOutcome {
        let dir = self.role_dir(role_id);
        match self.role_dir_state(role_id) {
            RoleDirState::Missing => return ClearFilesOutcome::Cleared,
            RoleDirState::Invalid => return ClearFilesOutcome::Incomplete,
            RoleDirState::Directory => {}
        }
        let paths = match self.known_paths_for(role_id, &dir) {
            Ok(paths) => paths,
            Err(()) => return ClearFilesOutcome::Incomplete,
        };
        if !self.remove_known_files(role_id, &paths) {
            return ClearFilesOutcome::Incomplete;
        }
        match dir_is_empty(&dir) {
            Some(true) => {
                #[cfg(test)]
                if self.faults(|faults| faults.fail_clear_remove_role_dir == Some(role_id)) {
                    return ClearFilesOutcome::Incomplete;
                }
                match fs::remove_dir(&dir) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return ClearFilesOutcome::Incomplete,
                }
                if self.sync_clear_root(role_id) {
                    ClearFilesOutcome::Cleared
                } else {
                    ClearFilesOutcome::Incomplete
                }
            }
            // 目录内还有未知文件：保留目录与未知文件，只同步该角色目录自身确认
            // 已知文件的删除持久（根目录项未变化，无需同步根目录）。
            Some(false) => {
                if self.sync_clear_role_dir(&dir, role_id) {
                    ClearFilesOutcome::Cleared
                } else {
                    ClearFilesOutcome::Incomplete
                }
            }
            None => return ClearFilesOutcome::Incomplete,
        }
    }

    fn remove_known_files(&self, role_id: u64, paths: &[PathBuf]) -> bool {
        let _ = role_id;
        for path in paths {
            #[cfg(test)]
            {
                let name = path.file_name().and_then(|name| name.to_str());
                let fails = self.faults(|faults| {
                    faults.fail_clear_remove.as_deref() == name
                        || faults.fail_clear_remove_in_role.as_ref().is_some_and(
                            |(fault_role, fault_name)| {
                                *fault_role == role_id && Some(fault_name.as_str()) == name
                            },
                        )
                });
                if fails {
                    return false;
                }
            }
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return false,
            };
            // 已知文件位置是符号链接、目录或其他非普通文件：不删除，按未完成处理。
            if !metadata.file_type().is_file() {
                return false;
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// 该角色主存档是否阻止清除：高版本→UnsupportedVersion；读失败→Storage；
    /// 缺失、损坏或低版本均可清除（None）。不修改任何文件。
    pub fn role_clear_block(&self, role_id: u64) -> Option<ClearBlockReason> {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_clear_block_read == Some(role_id)) {
            return Some(ClearBlockReason::Storage);
        }
        match self.role_dir_state(role_id) {
            RoleDirState::Missing => return None,
            RoleDirState::Invalid => return Some(ClearBlockReason::Storage),
            RoleDirState::Directory => {}
        }
        let path = self.role_dir(role_id).join(CONVERSATION_FILE_NAME);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return Some(ClearBlockReason::Storage),
        };
        if !metadata.file_type().is_file() {
            return Some(ClearBlockReason::Storage);
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return Some(ClearBlockReason::Storage),
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return None,
        };
        match value.get("version").and_then(Value::as_u64) {
            Some(version) if version > u64::from(CONVERSATION_VERSION) => {
                Some(ClearBlockReason::UnsupportedVersion)
            }
            _ => None,
        }
    }

    /// 只读核对该角色是否还有已知对话文件（主文件、临时文件、损坏隔离副本）。
    /// 角色目录缺失或没有已知项→`Some(false)`；根/角色目录异常（含符号链接）、已知项
    /// 为符号链接/非普通文件或列目录失败→`None`；默认角色根目录中的设置、清除标记、
    /// 未知文件与子目录不计入。不跟随符号链接，不隔离、写回、删除或创建任何文件。
    pub fn has_role_conversation_files(&self, role_id: u64) -> Option<bool> {
        let dir = self.role_dir(role_id);
        if role_id == 0 {
            match fs::symlink_metadata(&self.dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
                Ok(metadata) if metadata.file_type().is_dir() => {}
                _ => return None,
            }
        } else {
            match self.role_dir_state(role_id) {
                RoleDirState::Missing => return Some(false),
                RoleDirState::Directory => {}
                RoleDirState::Invalid => return None,
            }
        }
        let paths = self.known_paths_for(role_id, &dir).ok()?;
        let mut found = false;
        for path in paths {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            if !metadata.file_type().is_file() {
                return None;
            }
            found = true;
        }
        Some(found)
    }

    /// 列出根目录下的合法角色目录 ID（升序）。根目录不存在视为无角色目录；
    /// 根目录常规文件（含未知散落文件）忽略；任何目录不匹配规范 `role-<N>`（N>0、
    /// 十进制无前导零）、名为 `role-*` 或 `role-0` 的非目录/符号链接、或 IO 失败均报错，
    /// 不删除任何项。ID 是否属于设置由调用方比对。
    pub fn list_role_dirs(&self) -> Result<Vec<u64>, ()> {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_list_role_dirs) {
            return Err(());
        }
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| ())?;
            let file_type = entry.file_type().map_err(|_| ())?;
            let name_os = entry.file_name();
            let name = name_os.to_str();
            if file_type.is_dir() {
                let Some(id) = name.and_then(parse_role_dir_name) else {
                    return Err(());
                };
                ids.push(id);
            } else if name_os
                .as_encoded_bytes()
                .starts_with(ROLE_DIR_PREFIX.as_bytes())
            {
                return Err(());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// 读取指定角色的对话：缺失视为空；待处理轮次转为失败 + interrupted 并尽量写回；
    /// 损坏文件隔离到该角色目录内。
    pub fn load_role(&self, role_id: u64) -> LoadOutcome {
        self.load_role_with_stamp(role_id, now_millis())
    }

    fn load_role_with_stamp(&self, role_id: u64, stamp: u128) -> LoadOutcome {
        let dir = self.role_dir(role_id);
        match self.role_dir_state(role_id) {
            RoleDirState::Missing => {
                return LoadOutcome::Loaded {
                    conversation: Conversation::new(),
                    corrupted: false,
                };
            }
            RoleDirState::Invalid => return LoadOutcome::Unavailable(UnavailableReason::Storage),
            RoleDirState::Directory => {}
        }
        let path = dir.join(CONVERSATION_FILE_NAME);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return LoadOutcome::Unavailable(UnavailableReason::Storage),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return LoadOutcome::Loaded {
                    conversation: Conversation::new(),
                    corrupted: false,
                };
            }
            Err(_) => return LoadOutcome::Unavailable(UnavailableReason::Storage),
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return LoadOutcome::Loaded {
                    conversation: Conversation::new(),
                    corrupted: false,
                };
            }
            Err(_) => return LoadOutcome::Unavailable(UnavailableReason::Storage),
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return self.quarantine(&dir, &path, stamp),
        };
        let version = value.get("version").and_then(Value::as_u64);
        match version {
            Some(version) if version > u64::from(CONVERSATION_VERSION) => {
                LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
            }
            Some(version) if version == u64::from(CONVERSATION_VERSION) => {
                let mut conversation = match serde_json::from_value::<Conversation>(value) {
                    Ok(conversation) => conversation,
                    Err(_) => return self.quarantine(&dir, &path, stamp),
                };
                if conversation.validate().is_err() {
                    return self.quarantine(&dir, &path, stamp);
                }
                if conversation.interrupt_pending() {
                    // 写回失败也按失败显示；下次读取会再次纠正。
                    let _ = self.save_role(role_id, &conversation);
                }
                LoadOutcome::Loaded {
                    conversation,
                    corrupted: false,
                }
            }
            _ => self.quarantine(&dir, &path, stamp),
        }
    }

    fn quarantine(&self, dir: &Path, path: &Path, stamp: u128) -> LoadOutcome {
        let preserved = dir.join(format!("{CORRUPT_PREFIX}{stamp}"));
        // 不覆盖已有保留文件；重命名失败则禁用对话，不能继续写入。
        if fs::symlink_metadata(&preserved).is_ok() {
            return LoadOutcome::Unavailable(UnavailableReason::CorruptNotPreserved);
        }
        match fs::rename(path, &preserved) {
            Ok(()) => LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: true,
            },
            Err(_) => LoadOutcome::Unavailable(UnavailableReason::CorruptNotPreserved),
        }
    }

    /// 原子写入该角色的对话：同目录临时文件完整写入并落盘后重命名替换主文件。
    pub fn save_role(&self, role_id: u64, conversation: &Conversation) -> Result<(), StoreError> {
        if conversation.validate().is_err() {
            return Err(StoreError);
        }
        let bytes = serde_json::to_vec(conversation).map_err(|_| StoreError)?;
        let dir = self.role_dir(role_id);
        match self.role_dir_state(role_id) {
            RoleDirState::Invalid => return Err(StoreError),
            RoleDirState::Missing => fs::create_dir_all(&dir).map_err(|_| StoreError)?,
            RoleDirState::Directory => {}
        }
        let tmp = dir.join(TMP_FILE_NAME);
        let path = dir.join(CONVERSATION_FILE_NAME);
        // 临时文件用 create_new 写入，先移除遗留项，避免跟随符号链接写到目标文件。
        match fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(StoreError),
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|_| StoreError)?;
        file.write_all(&bytes).map_err(|_| StoreError)?;
        file.sync_all().map_err(|_| StoreError)?;
        drop(file);
        fs::rename(&tmp, &path).map_err(|_| StoreError)?;
        if let Ok(dir) = File::open(&dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn confirm_marker_absent_outcome(&self) -> MarkerRemovalOutcome {
        if !self.chat_dir_exists() || self.sync_dir_if_exists(SyncPoint::MarkerRemove) {
            MarkerRemovalOutcome::RemovedSynced
        } else {
            MarkerRemovalOutcome::RemovedUnsynced
        }
    }

    fn confirm_marker_absent(&self) -> bool {
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        match fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.sync_dir_if_exists(SyncPoint::MarkerAbsent)
            }
            _ => false,
        }
    }

    fn chat_dir_exists(&self) -> bool {
        match fs::metadata(&self.dir) {
            Ok(metadata) => metadata.is_dir(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        }
    }

    fn known_paths_for(&self, role_id: u64, dir: &Path) -> Result<Vec<PathBuf>, ()> {
        #[cfg(test)]
        if self.faults(|faults| {
            faults.fail_list_files || faults.fail_list_files_in_role == Some(role_id)
        }) {
            return Err(());
        }
        let _ = role_id;
        known_conversation_paths(dir)
    }

    fn sync_dir(&self, point: SyncPoint) -> bool {
        #[cfg(test)]
        if self.faults(|faults| faults.fails_sync(point)) {
            return false;
        }
        let _ = point;
        dir_sync(&self.dir)
    }

    fn sync_dir_if_exists(&self, point: SyncPoint) -> bool {
        match fs::metadata(&self.dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Ok(metadata) if metadata.is_dir() => self.sync_dir(point),
            _ => false,
        }
    }

    fn sync_clear_root(&self, role_id: u64) -> bool {
        #[cfg(test)]
        if self.faults(|faults| {
            faults.fail_clear_dir_sync || faults.fail_clear_dir_sync_in_role == Some(role_id)
        }) {
            return false;
        }
        let _ = role_id;
        dir_sync(&self.dir)
    }

    fn sync_clear_role_dir(&self, dir: &Path, role_id: u64) -> bool {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_clear_role_dir_sync == Some(role_id)) {
            return false;
        }
        let _ = role_id;
        dir_sync(dir)
    }
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn known_conversation_paths(dir: &Path) -> Result<Vec<PathBuf>, ()> {
    let entries = fs::read_dir(dir).map_err(|_| ())?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| ())?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == CONVERSATION_FILE_NAME
            || name == TMP_FILE_NAME
            || name.starts_with(CORRUPT_PREFIX)
        {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

fn dir_is_empty(dir: &Path) -> Option<bool> {
    let mut entries = fs::read_dir(dir).ok()?;
    match entries.next() {
        None => Some(true),
        Some(Ok(_)) => Some(false),
        Some(Err(_)) => None,
    }
}

fn dir_sync(dir: &Path) -> bool {
    File::open(dir).and_then(|file| file.sync_all()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::clear::{ClearScope, ClearScopeKind};
    use crate::chat::conversation::{ErrorCode, Role, TurnState};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("mina-chat-store-{}-{n}", std::process::id()));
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

    fn chat_path(dir: &TempDir) -> PathBuf {
        dir.0.join("chat")
    }

    fn marker_path(chat: &Path) -> PathBuf {
        chat.join(CLEAR_MARKER_FILE_NAME)
    }

    fn marker_tmp_path(chat: &Path) -> PathBuf {
        chat.join(CLEAR_MARKER_TMP_FILE_NAME)
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn completed_conversation() -> Conversation {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("hi").unwrap();
        conversation.complete_turn(1, "hello".to_string()).unwrap();
        conversation
    }

    fn pending_conversation() -> Conversation {
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("pending").unwrap();
        conversation
    }

    fn corrupt_preserved_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("conversation.v1.json.corrupt-"))
            })
            .collect()
    }

    #[test]
    fn missing_file_is_empty_conversation_and_not_created() {
        let dir = TempDir::new();
        let store = Store::new(chat_path(&dir));
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: false,
            }
        );
        assert!(!dir.0.join("chat").join(CONVERSATION_FILE_NAME).exists());
        assert!(!dir.0.join("chat").exists());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = TempDir::new();
        let store = Store::new(chat_path(&dir));
        let conversation = completed_conversation();
        store.save_role(0, &conversation).unwrap();
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            }
        );
    }

    #[test]
    fn temporary_file_is_ignored() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join(TMP_FILE_NAME), b"garbage").unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: false,
            }
        );

        let conversation = completed_conversation();
        store.save_role(0, &conversation).unwrap();
        fs::write(chat.join(TMP_FILE_NAME), b"garbage").unwrap();
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            }
        );
    }

    #[test]
    fn corrupt_file_is_renamed_preserved_and_new_conversation_starts() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let path = chat.join(CONVERSATION_FILE_NAME);
        fs::write(&path, b"{ not valid json !!!").unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: true,
            }
        );
        assert!(!path.exists());
        let preserved = corrupt_preserved_files(&chat);
        assert_eq!(preserved.len(), 1);
        assert_eq!(fs::read(&preserved[0]).unwrap(), b"{ not valid json !!!");

        // 新对话首次写入不会删除损坏保留文件。
        store.save_role(0, &completed_conversation()).unwrap();
        assert!(preserved[0].exists());
        assert!(path.exists());
    }

    #[test]
    fn invalid_version_one_shape_is_quarantined() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        fs::write(
            chat.join(CONVERSATION_FILE_NAME),
            r#"{"version":1,"last_attempt_id":0,"messages":[{"id":1,"role":"assistant","text":"orphan"}],"turn":null}"#,
        )
        .unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load_role_with_stamp(0, 100),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: true,
            }
        );
        assert_eq!(corrupt_preserved_files(&chat).len(), 1);

        // 未知字段属于版本 1 的畸形形状，按损坏隔离。
        fs::write(
            chat.join(CONVERSATION_FILE_NAME),
            r#"{"version":1,"last_attempt_id":0,"messages":[],"turn":null,"extra":true}"#,
        )
        .unwrap();
        assert!(matches!(
            store.load_role_with_stamp(0, 101),
            LoadOutcome::Loaded {
                corrupted: true,
                ..
            }
        ));
        assert_eq!(corrupt_preserved_files(&chat).len(), 2);
    }

    #[test]
    fn quarantine_failure_disables_conversation_and_keeps_original() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let original = b"broken".to_vec();
        fs::write(chat.join(CONVERSATION_FILE_NAME), &original).unwrap();
        // 预先占用带该时间戳的保留名，使保留失败。
        let occupied = chat.join(format!("{CONVERSATION_FILE_NAME}.corrupt-123"));
        fs::create_dir_all(occupied.join("inner")).unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load_role_with_stamp(0, 123),
            LoadOutcome::Unavailable(UnavailableReason::CorruptNotPreserved)
        );
        assert_eq!(
            fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap(),
            original
        );
        assert!(occupied.is_dir());
    }

    #[test]
    fn higher_version_is_preserved_and_disables_conversation() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let original = br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#.to_vec();
        fs::write(chat.join(CONVERSATION_FILE_NAME), &original).unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load_role(0),
            LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(
            fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap(),
            original
        );
        assert!(corrupt_preserved_files(&chat).is_empty());
    }

    #[test]
    fn read_failure_disables_conversation() {
        let dir = TempDir::new();
        let blocker = dir.0.join("chat");
        fs::write(&blocker, b"not a directory").unwrap();
        let store = Store::new(blocker);
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Unavailable(UnavailableReason::Storage)
        );
        assert!(store.save_role(0, &completed_conversation()).is_err());
    }

    #[test]
    fn write_failure_leaves_existing_file_untouched() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let original = completed_conversation();
        store.save_role(0, &original).unwrap();

        // 临时文件位置被目录占用时写入失败，主文件必须保持原样。
        fs::create_dir_all(chat.join(TMP_FILE_NAME)).unwrap();
        let mut changed = original.clone();
        changed.begin_new_turn("new").unwrap();
        assert!(store.save_role(0, &changed).is_err());
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: original,
                corrupted: false,
            }
        );
    }

    #[test]
    fn pending_turn_becomes_failed_interrupted_on_load() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let pending = pending_conversation();
        store.save_role(0, &pending).unwrap();

        let loaded = match store.load_role(0) {
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            } => conversation,
            other => panic!("unexpected load outcome: {other:?}"),
        };
        let turn = loaded.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));
        assert_eq!(turn.attempt_id, 1);
        assert_eq!(loaded.last_attempt_id, 1);
        assert_eq!(loaded.messages, pending.messages);

        // 写回成功：磁盘上已是失败状态。
        let raw: Value =
            serde_json::from_slice(&fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(raw["turn"]["state"], "failed");
        assert_eq!(raw["turn"]["error"], "interrupted");
    }

    #[test]
    fn pending_writeback_failure_still_reports_interrupted() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        store.save_role(0, &pending_conversation()).unwrap();
        // 让写回失败。
        fs::create_dir_all(chat.join(TMP_FILE_NAME)).unwrap();

        let loaded = match store.load_role(0) {
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            } => conversation,
            other => panic!("unexpected load outcome: {other:?}"),
        };
        let turn = loaded.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));

        // 文件仍是 pending，下次读取再纠正。
        let raw: Value =
            serde_json::from_slice(&fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(raw["turn"]["state"], "pending");
    }

    #[test]
    fn store_only_touches_chat_directory_and_leaves_legacy_save_untouched() {
        let dir = TempDir::new();
        let legacy = dir.0.join("mina_save_v1.json");
        let legacy_bytes = br#"{"version":1,"board":[2,4],"score":7,"best_score":9}"#.to_vec();
        fs::write(&legacy, &legacy_bytes).unwrap();
        let store = Store::new(dir.0.join("chat"));
        store.save_role(0, &completed_conversation()).unwrap();
        let _ = store.load_role(0);
        assert_eq!(fs::read(&legacy).unwrap(), legacy_bytes);
        assert!(dir.0.join("chat").join(CONVERSATION_FILE_NAME).exists());
        let entries: Vec<String> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.contains(&"mina_save_v1.json".to_string()));
        assert!(entries.contains(&"chat".to_string()));
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn last_attempt_id_survives_roundtrip() {
        let dir = TempDir::new();
        let store = Store::new(chat_path(&dir));
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("hi").unwrap();
        conversation.fail_turn(1, ErrorCode::Auth).unwrap();
        conversation.begin_retry().unwrap();
        conversation.complete_turn(2, "ok".to_string()).unwrap();
        store.save_role(0, &conversation).unwrap();
        let loaded = match store.load_role(0) {
            LoadOutcome::Loaded { conversation, .. } => conversation,
            other => panic!("unexpected load outcome: {other:?}"),
        };
        assert_eq!(loaded.last_attempt_id, 2);
        assert_eq!(loaded.messages[0].role, Role::User);
        assert_eq!(loaded.messages[1].role, Role::Assistant);
        assert_eq!(loaded.turn, None);
    }

    #[test]
    fn roles_save_and_load_in_isolated_directories() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let mut role0 = Conversation::new();
        role0.begin_new_turn("root").unwrap();
        role0.complete_turn(1, "root-reply".to_string()).unwrap();
        let mut role1 = Conversation::new();
        role1.begin_new_turn("one").unwrap();
        role1.complete_turn(1, "one-reply".to_string()).unwrap();
        let mut role2 = Conversation::new();
        role2.begin_new_turn("two").unwrap();
        role2.complete_turn(1, "two-reply".to_string()).unwrap();

        store.save_role(0, &role0).unwrap();
        store.save_role(1, &role1).unwrap();
        store.save_role(2, &role2).unwrap();

        // 默认角色在根目录，其他角色在各自 role-<N>/；互不覆盖。
        assert!(chat.join(CONVERSATION_FILE_NAME).is_file());
        assert!(chat.join("role-1").join(CONVERSATION_FILE_NAME).is_file());
        assert!(chat.join("role-2").join(CONVERSATION_FILE_NAME).is_file());
        for (role_id, expected) in [(0, &role0), (1, &role1), (2, &role2)] {
            assert_eq!(
                store.load_role(role_id),
                LoadOutcome::Loaded {
                    conversation: expected.clone(),
                    corrupted: false,
                }
            );
        }

        // 更新角色 1 不影响根目录与其他角色。
        let mut changed = role1.clone();
        changed.begin_new_turn("more").unwrap();
        changed.complete_turn(2, "more-reply".to_string()).unwrap();
        store.save_role(1, &changed).unwrap();
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Loaded {
                conversation: changed,
                corrupted: false,
            }
        );
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: role0,
                corrupted: false,
            }
        );
        assert_eq!(
            store.load_role(2),
            LoadOutcome::Loaded {
                conversation: role2,
                corrupted: false,
            }
        );
    }

    #[test]
    fn missing_role_directory_is_empty_and_not_created_until_save() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load_role(3),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: false,
            }
        );
        assert!(!chat.join("role-3").exists());
        assert!(!chat.exists());

        store.save_role(3, &completed_conversation()).unwrap();
        assert!(chat.join("role-3").is_dir());
        assert_eq!(store.list_role_dirs(), Ok(vec![3]));
    }

    #[test]
    fn corruption_and_unsupported_version_isolated_per_role() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let role0 = completed_conversation();
        store.save_role(0, &role0).unwrap();
        store.save_role(1, &completed_conversation()).unwrap();

        // 角色 1 损坏只在角色 1 目录隔离，默认角色不受影响。
        fs::write(
            chat.join("role-1").join(CONVERSATION_FILE_NAME),
            b"{ broken",
        )
        .unwrap();
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: true,
            }
        );
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: role0.clone(),
                corrupted: false,
            }
        );
        assert_eq!(corrupt_preserved_files(&chat.join("role-1")).len(), 1);
        assert!(corrupt_preserved_files(&chat).is_empty());

        // 高版本只禁用所属角色；保留原文件，不隔离。
        let future = br#"{"version":2,"last_attempt_id":1,"messages":[],"future":true}"#.to_vec();
        fs::write(chat.join("role-1").join(CONVERSATION_FILE_NAME), &future).unwrap();
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: role0,
                corrupted: false,
            }
        );
        assert_eq!(
            fs::read(chat.join("role-1").join(CONVERSATION_FILE_NAME)).unwrap(),
            future
        );
        assert_eq!(corrupt_preserved_files(&chat.join("role-1")).len(), 1);

        // 默认角色损坏不影响其他角色。
        fs::write(chat.join(CONVERSATION_FILE_NAME), b"broken-root").unwrap();
        assert!(matches!(
            store.load_role(0),
            LoadOutcome::Loaded {
                corrupted: true,
                ..
            }
        ));
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(corrupt_preserved_files(&chat).len(), 1);
        assert_eq!(corrupt_preserved_files(&chat.join("role-1")).len(), 1);
    }

    #[test]
    fn pending_turn_writeback_writes_only_own_role() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let role0 = completed_conversation();
        store.save_role(0, &role0).unwrap();
        store.save_role(2, &pending_conversation()).unwrap();

        let loaded = match store.load_role(2) {
            LoadOutcome::Loaded { conversation, .. } => conversation,
            other => panic!("unexpected load outcome: {other:?}"),
        };
        let turn = loaded.turn.as_ref().unwrap();
        assert_eq!(turn.state, TurnState::Failed);
        assert_eq!(turn.error, Some(ErrorCode::Interrupted));

        let raw: Value = serde_json::from_slice(
            &fs::read(chat.join("role-2").join(CONVERSATION_FILE_NAME)).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["turn"]["state"], "failed");
        assert_eq!(
            store.load_role(0),
            LoadOutcome::Loaded {
                conversation: role0,
                corrupted: false,
            }
        );
    }

    #[test]
    fn role_directory_names_are_strict() {
        assert_eq!(parse_role_dir_name("role-1"), Some(1));
        assert_eq!(parse_role_dir_name("role-10"), Some(10));
        assert_eq!(
            parse_role_dir_name("role-18446744073709551615"),
            Some(u64::MAX)
        );
        for bad in [
            "role-0",
            "role-00",
            "role-01",
            "role-",
            "role-+1",
            "role- 1",
            "role-1 ",
            "role-a",
            "role-1a",
            "role-0x1",
            "role-1/2",
            "role-1\n",
            "../role-1",
            "role-1/..",
            "role-../x",
            "Role-1",
            "role-18446744073709551616",
            "other",
            "role",
        ] {
            assert_eq!(parse_role_dir_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn extreme_role_id_roundtrips_and_clears_own_directory() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let conversation = completed_conversation();
        store.save_role(u64::MAX, &conversation).unwrap();
        let role_dir = chat.join("role-18446744073709551615");
        assert!(role_dir.join(CONVERSATION_FILE_NAME).is_file());
        assert_eq!(
            store.load_role(u64::MAX),
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            }
        );
        assert_eq!(store.list_role_dirs(), Ok(vec![u64::MAX]));
        assert_eq!(store.role_clear_block(u64::MAX), None);
        assert_eq!(store.clear_role_files(u64::MAX), ClearFilesOutcome::Cleared);
        assert!(!role_dir.exists());
        assert!(chat.is_dir());
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
    }

    #[test]
    fn list_role_dirs_returns_sorted_legal_roles_and_ignores_known_root_files() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(chat.join("role-2")).unwrap();
        fs::create_dir_all(chat.join("role-1")).unwrap();
        fs::create_dir_all(chat.join("role-10")).unwrap();
        for name in [
            CONVERSATION_FILE_NAME,
            TMP_FILE_NAME,
            "conversation.v1.json.corrupt-1",
            "settings.bin",
            "settings.bin.tmp",
            CLEAR_MARKER_FILE_NAME,
            CLEAR_MARKER_TMP_FILE_NAME,
            "notes.txt",
        ] {
            fs::write(chat.join(name), b"x").unwrap();
        }
        let store = Store::new(chat);
        assert_eq!(store.list_role_dirs(), Ok(vec![1, 2, 10]));
    }

    #[test]
    fn list_role_dirs_missing_or_empty_root_is_empty() {
        let dir = TempDir::new();
        let store = Store::new(chat_path(&dir));
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
        fs::create_dir_all(chat_path(&dir)).unwrap();
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
    }

    #[test]
    fn root_settings_tmp_and_unknown_files_are_ignored_and_never_deleted() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join("settings.bin"), b"settings").unwrap();
        fs::write(chat.join("settings.bin.tmp"), b"settings-tmp").unwrap();
        fs::write(chat.join("notes.txt"), b"notes").unwrap();
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert_eq!(fs::read(chat.join("settings.bin")).unwrap(), b"settings");
        assert_eq!(
            fs::read(chat.join("settings.bin.tmp")).unwrap(),
            b"settings-tmp"
        );
        assert_eq!(fs::read(chat.join("notes.txt")).unwrap(), b"notes");
        assert!(chat.is_dir());
    }

    #[test]
    fn list_role_dirs_rejects_noncanonical_and_unknown_directories() {
        for name in [
            "other",
            "role-0",
            "role-00",
            "role-01",
            "role-",
            "role-x",
            "role-1x",
            "role-1.backup",
            "role-18446744073709551616",
        ] {
            let dir = TempDir::new();
            let chat = chat_path(&dir);
            fs::create_dir_all(chat.join("role-2")).unwrap();
            fs::create_dir_all(chat.join(name)).unwrap();
            let store = Store::new(chat.clone());
            assert_eq!(store.list_role_dirs(), Err(()), "{name}");
            assert!(chat.join(name).is_dir(), "{name}");
            assert!(chat.join("role-2").is_dir());
        }
    }

    #[test]
    fn list_role_dirs_rejects_role_named_files() {
        for name in [
            "role-1",
            "role-0",
            "role-01",
            "role-x",
            "role-",
            "role-1.backup",
        ] {
            let dir = TempDir::new();
            let chat = chat_path(&dir);
            fs::create_dir_all(chat.join("role-2")).unwrap();
            fs::write(chat.join(name), b"not a directory").unwrap();
            let store = Store::new(chat.clone());
            assert_eq!(store.list_role_dirs(), Err(()), "{name}");
            assert!(chat.join(name).is_file());
        }
    }

    #[test]
    fn list_role_dirs_reports_root_file_and_listing_failures() {
        let dir = TempDir::new();
        let root_file = dir.0.join("chat");
        fs::write(&root_file, b"not a dir").unwrap();
        let store = Store::new(root_file);
        assert_eq!(store.list_role_dirs(), Err(()));

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(chat.join("role-1")).unwrap();
        let store = Store::new(chat);
        store.set_faults(StoreFaults {
            fail_list_role_dirs: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.list_role_dirs(), Err(()));
        store.clear_faults();
        assert_eq!(store.list_role_dirs(), Ok(vec![1]));
    }

    #[cfg(unix)]
    #[test]
    fn list_role_dirs_rejects_symlinks_and_non_utf8_directories() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let outside = dir.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&chat).unwrap();
        symlink(&outside, chat.join("role-1")).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(store.list_role_dirs(), Err(()));
        assert!(fs::symlink_metadata(chat.join("role-1"))
            .unwrap()
            .file_type()
            .is_symlink());

        // 非 role-* 名称的符号链接与未知散落文件一样忽略且保留。
        fs::remove_file(chat.join("role-1")).unwrap();
        symlink(&outside, chat.join("link")).unwrap();
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
        assert!(fs::symlink_metadata(chat.join("link")).is_ok());
        fs::remove_file(chat.join("link")).unwrap();

        // 非 UTF-8 目录名只能是异常归属，不能静默跳过。
        fs::create_dir(chat.join(OsStr::from_bytes(b"role-\xff"))).unwrap();
        assert_eq!(store.list_role_dirs(), Err(()));
        fs::remove_dir(chat.join(OsStr::from_bytes(b"role-\xff"))).unwrap();

        // 非 UTF-8 普通文件忽略；但以 role- 开头的非目录仍是归属异常。
        fs::write(chat.join(OsStr::from_bytes(b"note-\xff")), b"x").unwrap();
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
        fs::write(chat.join(OsStr::from_bytes(b"role-\xff")), b"x").unwrap();
        assert_eq!(store.list_role_dirs(), Err(()));
    }

    #[test]
    fn clear_root_removes_only_known_conversation_files() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        fs::create_dir_all(&chat).unwrap();
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"main");
        fs::write(chat.join(TMP_FILE_NAME), b"tmp").unwrap();
        fs::write(chat.join("conversation.v1.json.corrupt-1"), b"c1").unwrap();
        fs::write(chat.join("conversation.v1.json.corrupt-2"), b"c2").unwrap();
        fs::write(chat.join("settings.bin"), b"settings").unwrap();
        fs::write(chat.join("settings.bin.tmp"), b"settings-tmp").unwrap();
        fs::write(marker_path(&chat), b"").unwrap();
        fs::write(marker_tmp_path(&chat), b"marker-tmp").unwrap();
        fs::write(chat.join("notes.txt"), b"private").unwrap();
        let nested = chat.join("nested");
        write_file(&nested.join(CONVERSATION_FILE_NAME), b"nested");
        let role_one = chat.join("role-1");
        write_file(&role_one.join(CONVERSATION_FILE_NAME), b"role-one");

        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert!(!chat.join(CONVERSATION_FILE_NAME).exists());
        assert!(!chat.join(TMP_FILE_NAME).exists());
        assert!(!chat.join("conversation.v1.json.corrupt-1").exists());
        assert!(!chat.join("conversation.v1.json.corrupt-2").exists());
        assert!(chat.is_dir());
        assert_eq!(fs::read(chat.join("settings.bin")).unwrap(), b"settings");
        assert_eq!(
            fs::read(chat.join("settings.bin.tmp")).unwrap(),
            b"settings-tmp"
        );
        assert_eq!(fs::read(marker_path(&chat)).unwrap(), b"");
        assert_eq!(fs::read(marker_tmp_path(&chat)).unwrap(), b"marker-tmp");
        assert_eq!(fs::read(chat.join("notes.txt")).unwrap(), b"private");
        assert_eq!(
            fs::read(nested.join(CONVERSATION_FILE_NAME)).unwrap(),
            b"nested"
        );
        assert_eq!(
            fs::read(role_one.join(CONVERSATION_FILE_NAME)).unwrap(),
            b"role-one"
        );
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );
    }

    #[test]
    fn clear_root_failure_paths() {
        // 根目录缺失：无需删除。
        let dir = TempDir::new();
        let store = Store::new(chat_path(&dir));
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);

        // 根目录是文件：不删除，需重试。
        let dir = TempDir::new();
        let root_file = dir.0.join("chat");
        fs::write(&root_file, b"not a dir").unwrap();
        let store = Store::new(root_file.clone());
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert_eq!(fs::read(&root_file).unwrap(), b"not a dir");

        // 目录同步失败：文件已删但未确认持久。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"main");
        store.set_faults(StoreFaults {
            fail_clear_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert!(!chat.join(CONVERSATION_FILE_NAME).exists());
        store.clear_faults();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);

        // 个别文件删除失败：保留未删项并可重试。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"main");
        write_file(&chat.join("conversation.v1.json.corrupt-1"), b"c1");
        store.set_faults(StoreFaults {
            fail_clear_remove: Some("conversation.v1.json.corrupt-1".to_string()),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert!(chat.join("conversation.v1.json.corrupt-1").exists());
        store.clear_faults();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert!(!chat.join("conversation.v1.json.corrupt-1").exists());

        // 列目录失败：无法确认，按未完成处理。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"main");
        store.set_faults(StoreFaults {
            fail_list_files: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert!(chat.join(CONVERSATION_FILE_NAME).exists());
        store.clear_faults();
        store.set_faults(StoreFaults {
            fail_list_files_in_role: Some(0),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        store.clear_faults();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
    }

    #[test]
    fn role_specific_faults_only_fail_target_role() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"root");
        write_file(&chat.join("role-1").join(CONVERSATION_FILE_NAME), b"one");
        write_file(&chat.join("role-2").join(CONVERSATION_FILE_NAME), b"two");

        // 角色 1 删除失败：角色 0/2 范围内不受影响。
        store.set_faults(StoreFaults {
            fail_clear_remove_in_role: Some((1, CONVERSATION_FILE_NAME.to_string())),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert!(chat.join("role-1").join(CONVERSATION_FILE_NAME).exists());
        store.clear_faults();

        // 角色 1 目录同步失败不影响角色 2 与默认角色。
        write_file(&chat.join("role-1").join(CONVERSATION_FILE_NAME), b"one");
        write_file(&chat.join("role-2").join(CONVERSATION_FILE_NAME), b"two");
        fs::write(chat.join(CONVERSATION_FILE_NAME), b"root").unwrap();
        store.set_faults(StoreFaults {
            fail_clear_dir_sync_in_role: Some(1),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert!(!chat.join("role-1").exists());
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        store.clear_faults();
        // 目录已移除；重试按成功处理，目录同步由后续标记移除确认。
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);

        // 角色 1 列目录失败不影响其他角色。
        write_file(&chat.join("role-1").join(CONVERSATION_FILE_NAME), b"one");
        write_file(&chat.join("role-2").join(CONVERSATION_FILE_NAME), b"two");
        store.set_faults(StoreFaults {
            fail_list_files_in_role: Some(1),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert!(chat.join("role-1").join(CONVERSATION_FILE_NAME).exists());
        store.clear_faults();
    }

    #[test]
    fn clear_role_removes_known_files_and_empty_directory_without_touching_others() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"root");
        let role_one = chat.join("role-1");
        write_file(&role_one.join(CONVERSATION_FILE_NAME), b"main");
        write_file(&role_one.join(TMP_FILE_NAME), b"tmp");
        write_file(&role_one.join("conversation.v1.json.corrupt-1"), b"c1");
        write_file(&chat.join("role-2").join(CONVERSATION_FILE_NAME), b"two");
        fs::write(chat.join("settings.bin"), b"settings").unwrap();
        fs::write(marker_path(&chat), b"").unwrap();

        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(!role_one.exists());
        assert_eq!(
            fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap(),
            b"root"
        );
        assert_eq!(
            fs::read(chat.join("role-2").join(CONVERSATION_FILE_NAME)).unwrap(),
            b"two"
        );
        assert_eq!(fs::read(chat.join("settings.bin")).unwrap(), b"settings");
        assert!(marker_path(&chat).exists());
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );

        // 清默认角色只删根目录已知文件，保留其他角色目录与设置。
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert!(!chat.join(CONVERSATION_FILE_NAME).exists());
        assert_eq!(
            fs::read(chat.join("role-2").join(CONVERSATION_FILE_NAME)).unwrap(),
            b"two"
        );
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert!(!chat.join("role-2").exists());
        assert_eq!(store.list_role_dirs(), Ok(vec![]));
    }

    #[test]
    fn clear_role_with_unknown_residual_preserves_it_and_reports_cleared() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let role_one = chat.join("role-1");
        write_file(&role_one.join(CONVERSATION_FILE_NAME), b"main");
        fs::write(role_one.join("notes.txt"), b"private").unwrap();

        // 只删已知对话文件；未知文件与目录保留，同步根目录后按完成处理。
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(!role_one.join(CONVERSATION_FILE_NAME).exists());
        assert_eq!(fs::read(role_one.join("notes.txt")).unwrap(), b"private");
        assert!(role_one.is_dir());
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert_eq!(fs::read(role_one.join("notes.txt")).unwrap(), b"private");

        // 没有已知文件、只有未知子目录：同样保留并返回完成。
        let role_two = chat.join("role-2");
        fs::create_dir_all(role_two.join("nested")).unwrap();
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert!(role_two.join("nested").is_dir());

        // 目录仍有未知文件时只依赖角色目录自身同步；根目录同步故障不影响完成。
        store.set_faults(StoreFaults {
            fail_clear_dir_sync_in_role: Some(1),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(role_one.join("notes.txt").exists());
        store.clear_faults();

        // 角色目录自身同步失败同样未完成；未知文件与目录保留。
        store.set_faults(StoreFaults {
            fail_clear_role_dir_sync: Some(1),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert!(role_one.join("notes.txt").exists());
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        store.clear_faults();
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
    }

    #[test]
    fn clear_known_entry_that_is_not_a_regular_file_is_incomplete() {
        // 角色目录内已知名称是目录：不递归删除，返回未完成。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let role_one = chat.join("role-1");
        fs::create_dir_all(role_one.join("conversation.v1.json.corrupt-1")).unwrap();
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert!(role_one.join("conversation.v1.json.corrupt-1").is_dir());
        fs::remove_dir(role_one.join("conversation.v1.json.corrupt-1")).unwrap();
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(!role_one.exists());

        // 根目录内已知名称是目录：同样不删目录，返回未完成。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        fs::create_dir_all(chat.join("conversation.v1.json.corrupt-2")).unwrap();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert!(chat.join("conversation.v1.json.corrupt-2").is_dir());
        fs::remove_dir(chat.join("conversation.v1.json.corrupt-2")).unwrap();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
    }

    #[test]
    fn clear_role_handles_missing_and_invalid_role_directories() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"root");
        write_file(&chat.join("settings.bin"), b"settings");

        // 角色目录不存在：不触碰根目录，直接完成。
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert_eq!(
            fs::read(chat.join(CONVERSATION_FILE_NAME)).unwrap(),
            b"root"
        );
        assert_eq!(fs::read(chat.join("settings.bin")).unwrap(), b"settings");

        // 角色目录位置是普通文件：不能递归删除或覆盖。
        fs::write(chat.join("role-3"), b"not a dir").unwrap();
        assert_eq!(store.clear_role_files(3), ClearFilesOutcome::Incomplete);
        assert_eq!(fs::read(chat.join("role-3")).unwrap(), b"not a dir");

        // 空角色目录移除失败：保留空目录，重试后完成。
        fs::create_dir_all(chat.join("role-4")).unwrap();
        store.set_faults(StoreFaults {
            fail_clear_remove_role_dir: Some(4),
            ..StoreFaults::default()
        });
        assert_eq!(store.clear_role_files(4), ClearFilesOutcome::Incomplete);
        assert!(chat.join("role-4").is_dir());
        store.clear_faults();
        assert_eq!(store.clear_role_files(4), ClearFilesOutcome::Cleared);
        assert!(!chat.join("role-4").exists());
    }

    #[cfg(unix)]
    #[test]
    fn role_paths_reject_symlinks_without_following_or_deleting_targets() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let outside = dir.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join(CONVERSATION_FILE_NAME);
        let outside_bytes = serde_json::to_vec(&completed_conversation()).unwrap();
        fs::write(&outside_file, &outside_bytes).unwrap();

        // 角色目录是符号链接：读写、阻止与清除都拒绝，不触碰外部目录。
        symlink(&outside, chat.join("role-1")).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Unavailable(UnavailableReason::Storage)
        );
        assert_eq!(store.role_clear_block(1), Some(ClearBlockReason::Storage));
        assert!(store.save_role(1, &Conversation::new()).is_err());
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert_eq!(store.list_role_dirs(), Err(()));
        assert!(fs::symlink_metadata(chat.join("role-1"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&outside_file).unwrap(), outside_bytes);
        fs::remove_file(chat.join("role-1")).unwrap();

        // 正常角色目录内的主文件是符号链接：读取与阻止不跟随外部文件。
        store.save_role(1, &completed_conversation()).unwrap();
        let role_one = chat.join("role-1");
        let primary = role_one.join(CONVERSATION_FILE_NAME);
        fs::remove_file(&primary).unwrap();
        symlink(&outside_file, &primary).unwrap();
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Unavailable(UnavailableReason::Storage)
        );
        assert_eq!(store.role_clear_block(1), Some(ClearBlockReason::Storage));

        // 保存替换符号链接本身，不写到外部目标。
        let replacement = Conversation::new();
        store.save_role(1, &replacement).unwrap();
        assert_eq!(fs::read(&outside_file).unwrap(), outside_bytes);
        assert!(!fs::symlink_metadata(&primary)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Loaded {
                conversation: replacement.clone(),
                corrupted: false,
            }
        );

        // 已知主文件是符号链接：不删除链接或外部目标，按未完成处理。
        fs::remove_file(&primary).unwrap();
        symlink(&outside_file, &primary).unwrap();
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Incomplete);
        assert!(fs::symlink_metadata(&primary).is_ok());
        assert_eq!(fs::read(&outside_file).unwrap(), outside_bytes);
        // 移除符号链接后，角色目录可正常清除。
        fs::remove_file(&primary).unwrap();
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(!role_one.exists());
        assert_eq!(fs::read(&outside_file).unwrap(), outside_bytes);

        // 临时文件是符号链接：保存不跟随它覆盖外部目标。
        store.save_role(2, &completed_conversation()).unwrap();
        let tmp = chat.join("role-2").join(TMP_FILE_NAME);
        let victim = dir.0.join("victim.txt");
        fs::write(&victim, b"victim").unwrap();
        symlink(&victim, &tmp).unwrap();
        store.save_role(2, &replacement).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"victim");
        assert!(!fs::symlink_metadata(&tmp)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false));
        assert_eq!(
            store.load_role(2),
            LoadOutcome::Loaded {
                conversation: replacement,
                corrupted: false,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn clear_root_known_symlink_is_incomplete_and_preserved() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let target = dir.0.join("target.json");
        let target_bytes = serde_json::to_vec(&completed_conversation()).unwrap();
        fs::write(&target, &target_bytes).unwrap();
        symlink(&target, chat.join(CONVERSATION_FILE_NAME)).unwrap();
        symlink(&target, chat.join("unknown-link")).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Incomplete);
        assert!(fs::symlink_metadata(chat.join(CONVERSATION_FILE_NAME)).is_ok());
        assert_eq!(fs::read(&target).unwrap(), target_bytes);
        fs::remove_file(chat.join(CONVERSATION_FILE_NAME)).unwrap();
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert_eq!(fs::read(&target).unwrap(), target_bytes);
        // 未知名称的符号链接忽略且永不删除。
        assert!(fs::symlink_metadata(chat.join("unknown-link")).is_ok());
    }

    #[test]
    fn legacy_empty_marker_is_current_default_role_and_preserved() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let marker = marker_path(&chat);
        fs::write(&marker, b"").unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );
        assert_eq!(fs::read(&marker).unwrap(), b"");
        assert!(marker.is_file());

        // 重启后仍按旧标记解释，不删除文件。
        let restarted = Store::new(chat.clone());
        assert_eq!(
            restarted.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );
        assert_eq!(fs::read(&marker).unwrap(), b"");
        assert_eq!(
            restarted.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert!(!marker.exists());
        assert_eq!(restarted.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn marker_roundtrips_scope_and_targets_atomically_across_restart() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);

        assert_eq!(
            store.write_clear_marker(&ClearScope::current(2)),
            MarkerWriteOutcome::Written
        );
        assert!(chat.is_dir());
        assert_eq!(
            fs::read_to_string(marker_path(&chat)).unwrap(),
            r#"{"version":1,"kind":"current","targets":[2]}"#
        );
        assert!(!marker_tmp_path(&chat).exists());
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(2))
        );

        let restarted = Store::new(chat.clone());
        assert_eq!(
            restarted.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(2))
        );
        // 已存在合法标记时拒绝覆盖。
        assert_eq!(
            restarted.write_clear_marker(&ClearScope::all([2, 0, 1, 2])),
            MarkerWriteOutcome::Unknown
        );
        assert_eq!(
            fs::read_to_string(marker_path(&chat)).unwrap(),
            r#"{"version":1,"kind":"current","targets":[2]}"#
        );
        assert_eq!(
            restarted.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert!(!marker_path(&chat).exists());
        assert_eq!(restarted.check_clear_marker(), ClearMarkerState::Absent);

        assert_eq!(
            restarted.write_clear_marker(&ClearScope::all([2, 0, 1, 2])),
            MarkerWriteOutcome::Written
        );
        assert_eq!(
            fs::read_to_string(marker_path(&chat)).unwrap(),
            r#"{"version":1,"kind":"all","targets":[0,1,2]}"#
        );
        assert!(!marker_tmp_path(&chat).exists());
        assert_eq!(
            restarted.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::all([0, 1, 2]))
        );

        assert_eq!(
            restarted.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert!(!marker_path(&chat).exists());
        assert_eq!(restarted.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn marker_scopes_are_not_compared_with_settings_and_unknown_targets_follow_directory_rules() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        write_file(&chat.join("role-7").join(CONVERSATION_FILE_NAME), b"seven");
        assert_eq!(
            store.write_clear_marker(&ClearScope::all([7, 42, u64::MAX])),
            MarkerWriteOutcome::Written
        );
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::all([7, 42, u64::MAX]))
        );
        assert_eq!(store.clear_role_files(7), ClearFilesOutcome::Cleared);
        assert!(!chat.join("role-7").exists());
        assert_eq!(store.clear_role_files(42), ClearFilesOutcome::Cleared);
        assert_eq!(store.clear_role_files(u64::MAX), ClearFilesOutcome::Cleared);
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::all([7, 42, u64::MAX]))
        );
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn invalid_scopes_are_not_written_and_keep_existing_marker() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        let invalid = [
            ClearScope {
                kind: ClearScopeKind::Current,
                targets: vec![],
            },
            ClearScope {
                kind: ClearScopeKind::Current,
                targets: vec![0, 1],
            },
            ClearScope {
                kind: ClearScopeKind::All,
                targets: vec![],
            },
            ClearScope {
                kind: ClearScopeKind::All,
                targets: vec![2, 1],
            },
            ClearScope {
                kind: ClearScopeKind::All,
                targets: vec![1, 1],
            },
        ];
        for scope in &invalid {
            assert_eq!(store.write_clear_marker(scope), MarkerWriteOutcome::Unknown);
            assert!(!marker_path(&chat).exists());
        }
        assert_eq!(
            store.write_clear_marker(&ClearScope::current(0)),
            MarkerWriteOutcome::Written
        );
        let before = fs::read(marker_path(&chat)).unwrap();
        for scope in &invalid {
            assert_eq!(store.write_clear_marker(scope), MarkerWriteOutcome::Unknown);
            assert_eq!(fs::read(marker_path(&chat)).unwrap(), before);
        }
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );
    }

    #[test]
    fn malformed_markers_are_unknown_and_preserved() {
        let cases: &[&[u8]] = &[
            b" ",
            b"not json",
            b"{",
            b"null",
            b"[]",
            br#"{"version":1,"kind":"current"}"#,
            br#"{"version":1,"scope":"current","targets":[0]}"#,
            br#"{"version":2,"kind":"current","targets":[0]}"#,
            br#"{"version":1,"kind":"other","targets":[0]}"#,
            br#"{"version":1,"kind":"current","targets":[]}"#,
            br#"{"version":1,"kind":"all","targets":[]}"#,
            br#"{"version":1,"kind":"all","targets":[2,1]}"#,
            br#"{"version":1,"kind":"all","targets":[1,1]}"#,
            br#"{"version":1,"kind":"current","targets":[0,1]}"#,
            br#"{"version":1,"kind":"current","targets":[-1]}"#,
            br#"{"version":1,"kind":"current","targets":["0"]}"#,
            br#"{"version":1,"kind":"current","targets":[0.0]}"#,
            br#"{"version":1,"kind":"current","targets":[18446744073709551616]}"#,
            br#"{"version":1,"kind":"current","targets":[0],"extra":true}"#,
            br#"{"version":1,"kind":"current","targets":[0],"kind":"all"}"#,
        ];
        for (index, bytes) in cases.iter().enumerate() {
            let dir = TempDir::new();
            let chat = chat_path(&dir);
            fs::create_dir_all(&chat).unwrap();
            let marker = marker_path(&chat);
            fs::write(&marker, bytes).unwrap();
            let store = Store::new(chat.clone());
            assert_eq!(
                store.check_clear_marker(),
                ClearMarkerState::Unknown,
                "case {index}: {:?}",
                String::from_utf8_lossy(bytes)
            );
            assert!(marker.is_file(), "case {index}");
            assert_eq!(fs::read(&marker).unwrap(), *bytes, "case {index}");
            // 畸形标记同样拒绝覆盖，保留原文件。
            assert_eq!(
                store.write_clear_marker(&ClearScope::current(0)),
                MarkerWriteOutcome::Unknown,
                "case {index}"
            );
            assert!(marker.is_file(), "case {index}");
            assert_eq!(fs::read(&marker).unwrap(), *bytes, "case {index}");
        }
    }

    #[test]
    fn marker_read_and_sync_failures_are_unknown_and_preserved() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let marker = marker_path(&chat);
        fs::write(&marker, b"").unwrap();
        let store = Store::new(chat.clone());

        store.set_faults(StoreFaults {
            fail_marker_file_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        assert!(marker.exists());
        store.clear_faults();
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(0))
        );

        store.set_faults(StoreFaults {
            fail_marker_read: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        assert!(marker.exists());
        store.clear_faults();

        store.set_faults(StoreFaults {
            fail_marker_present_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        assert!(marker.exists());
        store.clear_faults();

        // 标记位置是目录：不可读为文件，不删除。
        fs::remove_file(&marker).unwrap();
        fs::create_dir_all(&marker).unwrap();
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        assert!(marker.is_dir());
        fs::remove_dir(&marker).unwrap();

        // 根目录缺失或为文件。
        let missing = Store::new(chat_path(&dir).join("missing"));
        assert_eq!(missing.check_clear_marker(), ClearMarkerState::Absent);
        let root_file = dir.0.join("root-file");
        fs::write(&root_file, b"x").unwrap();
        let file_store = Store::new(root_file);
        assert_eq!(file_store.check_clear_marker(), ClearMarkerState::Unknown);
    }

    #[test]
    fn marker_absence_requires_directory_sync() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let store = Store::new(chat.clone());
        store.set_faults(StoreFaults {
            fail_marker_absent_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        store.clear_faults();
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn marker_write_faults_classify_not_written_unknown_and_preserve_old_marker() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let store = Store::new(chat.clone());
        let marker = marker_path(&chat);
        let tmp = marker_tmp_path(&chat);
        let scope = ClearScope::current(0);

        // 无旧标记的提交前失败：确认未写入，不留下临时文件。
        for faults in [
            StoreFaults {
                fail_marker_create: true,
                ..StoreFaults::default()
            },
            StoreFaults {
                fail_marker_write_file_sync: true,
                ..StoreFaults::default()
            },
            StoreFaults {
                fail_marker_write_rename: true,
                ..StoreFaults::default()
            },
        ] {
            store.set_faults(faults);
            assert_eq!(
                store.write_clear_marker(&scope),
                MarkerWriteOutcome::NotWritten
            );
            assert!(!marker.exists());
            assert!(!tmp.exists());
            store.clear_faults();
        }

        // 替换成功后根目录同步失败：结果不明，标记已可读。
        store.set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            store.write_clear_marker(&ClearScope::current(3)),
            MarkerWriteOutcome::Unknown
        );
        assert!(marker.is_file());
        assert!(!tmp.exists());
        store.clear_faults();
        assert_eq!(
            store.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::current(3))
        );
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );

        // 旧标记已存在时拒绝覆盖：即使注入任何写故障也保持 Unknown，旧标记不变。
        assert_eq!(
            store.write_clear_marker(&ClearScope::all([0, 1])),
            MarkerWriteOutcome::Written
        );
        let old = fs::read(&marker).unwrap();
        for faults in [
            StoreFaults::default(),
            StoreFaults {
                fail_marker_create: true,
                ..StoreFaults::default()
            },
            StoreFaults {
                fail_marker_write_file_sync: true,
                ..StoreFaults::default()
            },
            StoreFaults {
                fail_marker_write_rename: true,
                ..StoreFaults::default()
            },
            StoreFaults {
                fail_marker_write_dir_sync: true,
                ..StoreFaults::default()
            },
        ] {
            store.set_faults(faults);
            assert_eq!(
                store.write_clear_marker(&ClearScope::current(2)),
                MarkerWriteOutcome::Unknown
            );
            assert_eq!(fs::read(&marker).unwrap(), old);
            assert!(!tmp.exists());
            assert_eq!(
                store.check_clear_marker(),
                ClearMarkerState::Present(ClearScope::all([0, 1]))
            );
            store.clear_faults();
        }
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );

        // 临时文件位置被目录占用：未提交且不清理未知目录。
        fs::create_dir_all(&tmp).unwrap();
        assert_eq!(
            store.write_clear_marker(&scope),
            MarkerWriteOutcome::NotWritten
        );
        assert!(tmp.is_dir());
        assert!(!marker.exists());
        fs::remove_dir(&tmp).unwrap();

        // 标记位置是目录：拒绝覆盖并保留目录。
        fs::create_dir_all(&marker).unwrap();
        assert_eq!(
            store.write_clear_marker(&scope),
            MarkerWriteOutcome::Unknown
        );
        assert!(marker.is_dir());
        assert!(!tmp.exists());
        fs::remove_dir(&marker).unwrap();
    }

    #[test]
    fn marker_removal_faults_and_missing_marker() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let store = Store::new(chat.clone());
        let marker = marker_path(&chat);

        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        let missing = Store::new(dir.0.join("missing"));
        assert_eq!(
            missing.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );

        assert_eq!(
            store.write_clear_marker(&ClearScope::all([0, 1])),
            MarkerWriteOutcome::Written
        );
        store.set_faults(StoreFaults {
            fail_marker_remove: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::StillPresent
        );
        assert!(marker.exists());
        store.clear_faults();

        store.set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedUnsynced
        );
        assert!(!marker.exists());
        store.clear_faults();
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn marker_clear_flow_recovers_scope_across_restart() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());
        store.save_role(0, &completed_conversation()).unwrap();
        store.save_role(1, &completed_conversation()).unwrap();
        store.save_role(2, &completed_conversation()).unwrap();

        let scope = ClearScope::all([0, 1]);
        assert_eq!(
            store.write_clear_marker(&scope),
            MarkerWriteOutcome::Written
        );

        // 模拟确认后中断：标记保留，目标文件先被清理。
        assert_eq!(store.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert!(marker_path(&chat).exists());
        assert!(!chat.join("role-1").exists());
        assert!(chat.join("role-2").join(CONVERSATION_FILE_NAME).is_file());

        // 重启后按标记冻结的范围恢复。
        let restarted = Store::new(chat.clone());
        assert_eq!(
            restarted.check_clear_marker(),
            ClearMarkerState::Present(ClearScope::all([0, 1]))
        );
        assert_eq!(restarted.clear_role_files(0), ClearFilesOutcome::Cleared);
        assert_eq!(restarted.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert_eq!(
            restarted.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert_eq!(restarted.check_clear_marker(), ClearMarkerState::Absent);
        assert!(chat.join("role-2").join(CONVERSATION_FILE_NAME).is_file());
    }

    #[test]
    fn role_clear_block_blocks_high_version_or_unreadable_primary() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());

        // 目录或主文件缺失、正常、损坏、低版本都不阻止。
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(store.role_clear_block(1), None);
        assert!(!chat.exists());
        store.save_role(1, &completed_conversation()).unwrap();
        assert_eq!(store.role_clear_block(1), None);
        let role_one = chat.join("role-1");
        let primary = role_one.join(CONVERSATION_FILE_NAME);
        fs::write(&primary, b"broken").unwrap();
        assert_eq!(store.role_clear_block(1), None);
        fs::write(
            &primary,
            r#"{"version":0,"last_attempt_id":0,"messages":[],"turn":null}"#,
        )
        .unwrap();
        assert_eq!(store.role_clear_block(1), None);

        // 高版本只阻止所属角色，且不隔离、不改写原文件。
        let future = br#"{"version":2,"last_attempt_id":1,"messages":[],"future":true}"#.to_vec();
        fs::write(&primary, &future).unwrap();
        assert_eq!(
            store.role_clear_block(1),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        assert_eq!(
            store.role_clear_block(1),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        assert_eq!(store.role_clear_block(0), None);
        assert_eq!(store.role_clear_block(2), None);
        assert_eq!(fs::read(&primary).unwrap(), future);
        assert!(corrupt_preserved_files(&role_one).is_empty());
        assert_eq!(
            store.load_role(1),
            LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
        );
        assert_eq!(fs::read(&primary).unwrap(), future);

        // 默认角色高版本只阻止默认角色。
        fs::write(
            chat.join(CONVERSATION_FILE_NAME),
            br#"{"version":2,"last_attempt_id":1,"messages":[],"future":true}"#,
        )
        .unwrap();
        assert_eq!(
            store.role_clear_block(0),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        store.save_role(3, &completed_conversation()).unwrap();
        assert_eq!(store.role_clear_block(3), None);

        // 主文件是目录/符号链接、角色目录不是普通目录、读取故障都为 Storage。
        store.save_role(4, &completed_conversation()).unwrap();
        let primary4 = chat.join("role-4").join(CONVERSATION_FILE_NAME);
        fs::remove_file(&primary4).unwrap();
        fs::create_dir_all(&primary4).unwrap();
        assert_eq!(store.role_clear_block(4), Some(ClearBlockReason::Storage));

        fs::write(chat.join("role-5"), b"not a dir").unwrap();
        assert_eq!(store.role_clear_block(5), Some(ClearBlockReason::Storage));

        store.set_faults(StoreFaults {
            fail_clear_block_read: Some(3),
            ..StoreFaults::default()
        });
        assert_eq!(store.role_clear_block(3), Some(ClearBlockReason::Storage));
        assert_eq!(
            store.role_clear_block(0),
            Some(ClearBlockReason::UnsupportedVersion)
        );
        store.clear_faults();

        let dir = TempDir::new();
        let root_file = dir.0.join("chat");
        fs::write(&root_file, b"not a dir").unwrap();
        let store = Store::new(root_file);
        assert_eq!(store.role_clear_block(0), Some(ClearBlockReason::Storage));
    }

    #[test]
    fn has_role_conversation_files_is_read_only_and_classifies_roots_and_entries() {
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        let store = Store::new(chat.clone());

        // 目录缺失：没有已知文件且不创建目录。
        assert_eq!(store.has_role_conversation_files(0), Some(false));
        assert_eq!(store.has_role_conversation_files(3), Some(false));
        assert!(!chat.exists());

        // 根目录非目录：无法核对。
        let dir = TempDir::new();
        let root_file = dir.0.join("chat");
        fs::write(&root_file, b"not a dir").unwrap();
        let root_file_store = Store::new(root_file);
        assert_eq!(root_file_store.has_role_conversation_files(0), None);

        // 仅设置、标记、未知文件、未知目录与角色目录：不计入已知对话文件。
        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join("settings.bin"), b"settings").unwrap();
        fs::write(chat.join("settings.bin.tmp"), b"settings-tmp").unwrap();
        fs::write(chat.join(CLEAR_MARKER_FILE_NAME), b"").unwrap();
        fs::write(chat.join("notes.txt"), b"notes").unwrap();
        fs::create_dir_all(chat.join("nested")).unwrap();
        fs::create_dir_all(chat.join("role-1")).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(store.has_role_conversation_files(0), Some(false));
        assert_eq!(store.has_role_conversation_files(1), Some(false));
        fs::remove_dir(chat.join("nested")).unwrap();

        // 主文件/临时文件/损坏副本任一存在都算有已知对话文件。
        write_file(&chat.join(CONVERSATION_FILE_NAME), b"main");
        assert_eq!(store.has_role_conversation_files(0), Some(true));
        fs::remove_file(chat.join(CONVERSATION_FILE_NAME)).unwrap();
        write_file(&chat.join(TMP_FILE_NAME), b"tmp");
        assert_eq!(store.has_role_conversation_files(0), Some(true));
        fs::remove_file(chat.join(TMP_FILE_NAME)).unwrap();
        write_file(&chat.join("conversation.v1.json.corrupt-1"), b"c1");
        assert_eq!(store.has_role_conversation_files(0), Some(true));

        // 已知路径不是普通文件：无法核对。
        fs::remove_file(chat.join("conversation.v1.json.corrupt-1")).unwrap();
        fs::create_dir_all(chat.join("conversation.v1.json.corrupt-2")).unwrap();
        assert_eq!(store.has_role_conversation_files(0), None);
        fs::remove_dir(chat.join("conversation.v1.json.corrupt-2")).unwrap();
        assert_eq!(store.has_role_conversation_files(0), Some(false));

        // 角色目录位置不是目录：无法核对。
        fs::write(chat.join("role-4"), b"not a dir").unwrap();
        assert_eq!(store.has_role_conversation_files(4), None);

        // 只读：待处理轮次不被改写成 interrupted，损坏文件不被隔离。
        store.save_role(1, &pending_conversation()).unwrap();
        let role_one = chat.join("role-1");
        let pending_before = fs::read(role_one.join(CONVERSATION_FILE_NAME)).unwrap();
        assert_eq!(store.has_role_conversation_files(1), Some(true));
        assert_eq!(
            fs::read(role_one.join(CONVERSATION_FILE_NAME)).unwrap(),
            pending_before
        );
        write_file(
            &chat.join("role-2").join(CONVERSATION_FILE_NAME),
            b"not json",
        );
        assert_eq!(store.has_role_conversation_files(2), Some(true));
        assert_eq!(
            fs::read(chat.join("role-2").join(CONVERSATION_FILE_NAME)).unwrap(),
            b"not json"
        );
        assert!(corrupt_preserved_files(&chat.join("role-2")).is_empty());
        assert_eq!(store.has_role_conversation_files(9), Some(false));
        assert!(!chat.join("role-9").exists());

        // 清除已知文件后为 false；未知文件残留不计入。
        write_file(&role_one.join("notes.txt"), b"private");
        assert_eq!(store.has_role_conversation_files(1), Some(true));
        assert_eq!(store.clear_role_files(1), ClearFilesOutcome::Cleared);
        assert_eq!(store.has_role_conversation_files(1), Some(false));
        assert!(role_one.join("notes.txt").exists());

        // 列目录故障：None；按角色故障不影响其他角色。
        store.set_faults(StoreFaults {
            fail_list_files: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.has_role_conversation_files(0), None);
        assert_eq!(store.has_role_conversation_files(1), None);
        store.clear_faults();
        store.set_faults(StoreFaults {
            fail_list_files_in_role: Some(1),
            ..StoreFaults::default()
        });
        assert_eq!(store.has_role_conversation_files(1), None);
        assert_eq!(store.has_role_conversation_files(0), Some(false));
        assert_eq!(store.has_role_conversation_files(2), Some(true));
        store.clear_faults();
    }

    #[cfg(unix)]
    #[test]
    fn has_role_conversation_files_rejects_symlink_roots_and_known_entries() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let target_dir = dir.0.join("target-dir");
        fs::create_dir_all(&target_dir).unwrap();
        let target_file = target_dir.join(CONVERSATION_FILE_NAME);
        let target_bytes = serde_json::to_vec(&completed_conversation()).unwrap();
        fs::write(&target_file, &target_bytes).unwrap();

        // 角色目录符号链接：None，不跟随。
        symlink(&target_dir, chat.join("role-1")).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(store.has_role_conversation_files(1), None);
        assert_eq!(fs::read(&target_file).unwrap(), target_bytes);
        fs::remove_file(chat.join("role-1")).unwrap();

        // 已知主文件符号链接：None，不跟随、不改写目标。
        fs::create_dir_all(chat.join("role-2")).unwrap();
        symlink(
            &target_file,
            chat.join("role-2").join(CONVERSATION_FILE_NAME),
        )
        .unwrap();
        assert_eq!(store.has_role_conversation_files(2), None);
        assert_eq!(fs::read(&target_file).unwrap(), target_bytes);
        fs::remove_file(chat.join("role-2").join(CONVERSATION_FILE_NAME)).unwrap();

        // 根目录本身是符号链接：None，不跟随。
        let dir = TempDir::new();
        symlink(&target_dir, chat_path(&dir)).unwrap();
        let store = Store::new(chat_path(&dir));
        assert_eq!(store.has_role_conversation_files(0), None);
        assert_eq!(fs::read(&target_file).unwrap(), target_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn marker_and_primary_symlinks_are_unknown_and_never_followed() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let chat = chat_path(&dir);
        fs::create_dir_all(&chat).unwrap();
        let target = dir.0.join("target.bin");
        fs::write(&target, b"target").unwrap();

        // 标记是符号链接：不可确认，保留链接与目标内容。
        symlink(&target, marker_path(&chat)).unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        assert_eq!(
            store.write_clear_marker(&ClearScope::current(0)),
            MarkerWriteOutcome::Unknown
        );
        assert!(fs::symlink_metadata(marker_path(&chat))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"target");

        // 清理角色时主文件是符号链接：不删除链接或目标，按未完成处理。
        store.save_role(2, &completed_conversation()).unwrap();
        let primary = chat.join("role-2").join(CONVERSATION_FILE_NAME);
        fs::remove_file(&primary).unwrap();
        symlink(&target, &primary).unwrap();
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Incomplete);
        assert!(fs::symlink_metadata(&primary).is_ok());
        assert_eq!(fs::read(&target).unwrap(), b"target");
        fs::remove_file(&primary).unwrap();
        assert_eq!(store.clear_role_files(2), ClearFilesOutcome::Cleared);
        assert_eq!(fs::read(&target).unwrap(), b"target");
    }
}

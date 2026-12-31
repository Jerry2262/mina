//! 对话文件的原子读写、损坏隔离与版本处理。
//! 只读写调用方给出的 `chat` 目录内的对话文件，不触碰其他存档或诊断文件。

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::conversation::{Conversation, CONVERSATION_VERSION};

#[cfg(test)]
use std::cell::RefCell;

pub const CONVERSATION_FILE_NAME: &str = "conversation.v1.json";
const TMP_FILE_NAME: &str = "conversation.v1.json.tmp";
pub const CLEAR_MARKER_FILE_NAME: &str = "conversation.v1.json.clear";
const CORRUPT_PREFIX: &str = "conversation.v1.json.corrupt-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearMarkerState {
    /// 对话目录不存在，或标记确认不存在且目录同步成功。
    Absent,
    /// 标记存在，已确认可读且文件与所在目录同步成功。
    Present,
    /// 读取或同步失败，无法确认标记状态。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerWriteOutcome {
    /// 空标记已写入、同步并同步所在目录。
    Written,
    /// 已确认标记不存在；清除未开始。
    NotWritten,
    /// 无法确定标记是否落盘或持久。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearFilesOutcome {
    /// 已知对话存档文件均不存在，且目录同步成功。
    Cleared,
    /// 删除或目录同步失败；需保留标记并重试。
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
    ClearFiles,
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct StoreFaults {
    pub fail_marker_create: bool,
    pub fail_marker_file_sync: bool,
    pub fail_marker_present_dir_sync: bool,
    pub fail_marker_absent_dir_sync: bool,
    pub fail_marker_write_dir_sync: bool,
    pub fail_marker_remove: bool,
    pub fail_marker_remove_dir_sync: bool,
    pub fail_clear_remove: Option<String>,
    pub fail_clear_dir_sync: bool,
    pub fail_list_files: bool,
}

#[cfg(test)]
impl StoreFaults {
    fn fails_sync(&self, point: SyncPoint) -> bool {
        match point {
            SyncPoint::MarkerAbsent => self.fail_marker_absent_dir_sync,
            SyncPoint::MarkerPresent => self.fail_marker_present_dir_sync,
            SyncPoint::MarkerWrite => self.fail_marker_write_dir_sync,
            SyncPoint::MarkerRemove => self.fail_marker_remove_dir_sync,
            SyncPoint::ClearFiles => self.fail_clear_dir_sync,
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
    /// 读取失败；保留文件并禁用对话。
    Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreError;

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
        match fs::metadata(&marker) {
            Ok(metadata) if metadata.is_file() => {
                #[cfg(test)]
                if self.faults(|faults| faults.fail_marker_file_sync) {
                    return ClearMarkerState::Unknown;
                }
                if File::open(&marker)
                    .and_then(|file| file.sync_all())
                    .is_err()
                {
                    return ClearMarkerState::Unknown;
                }
                if self.sync_dir(SyncPoint::MarkerPresent) {
                    ClearMarkerState::Present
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

    /// 写入空清除标记并确认文件与目录持久；无法确知时返回 `Unknown`。
    pub fn write_clear_marker(&self) -> MarkerWriteOutcome {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_marker_create) {
            return if self.confirm_marker_absent() {
                MarkerWriteOutcome::NotWritten
            } else {
                MarkerWriteOutcome::Unknown
            };
        }
        if fs::create_dir_all(&self.dir).is_err() {
            return if self.confirm_marker_absent() {
                MarkerWriteOutcome::NotWritten
            } else {
                MarkerWriteOutcome::Unknown
            };
        }
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        let file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return MarkerWriteOutcome::Unknown;
            }
            Err(_) => {
                return if self.confirm_marker_absent() {
                    MarkerWriteOutcome::NotWritten
                } else {
                    MarkerWriteOutcome::Unknown
                };
            }
        };
        if file.sync_all().is_err() {
            drop(file);
            let _ = fs::remove_file(&marker);
            return if self.confirm_marker_absent() {
                MarkerWriteOutcome::NotWritten
            } else {
                MarkerWriteOutcome::Unknown
            };
        }
        drop(file);
        if self.sync_dir(SyncPoint::MarkerWrite) {
            MarkerWriteOutcome::Written
        } else {
            MarkerWriteOutcome::Unknown
        }
    }

    /// 删除已知对话存档（主文件、写入临时文件、历次隔离副本）并确认删除持久。
    /// 只处理已知名称；设置、标记和其他文件不在此处删除。
    pub fn clear_conversation_files(&self) -> ClearFilesOutcome {
        if !self.chat_dir_exists() {
            return ClearFilesOutcome::Cleared;
        }
        let paths = match self.known_conversation_paths() {
            Ok(paths) => paths,
            Err(()) => return ClearFilesOutcome::Incomplete,
        };
        for path in paths {
            #[cfg(test)]
            {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string);
                if self.faults(|faults| faults.fail_clear_remove.as_deref() == name.as_deref()) {
                    return ClearFilesOutcome::Incomplete;
                }
            }
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return ClearFilesOutcome::Incomplete,
            }
        }
        match self.known_conversation_paths() {
            Ok(paths) if paths.is_empty() => {}
            _ => return ClearFilesOutcome::Incomplete,
        }
        if self.sync_dir(SyncPoint::ClearFiles) {
            ClearFilesOutcome::Cleared
        } else {
            ClearFilesOutcome::Incomplete
        }
    }

    /// 最后移除标记并同步所在目录；标记缺失时也同步目录确认缺失持久。
    pub fn remove_clear_marker(&self) -> MarkerRemovalOutcome {
        let marker = self.dir.join(CLEAR_MARKER_FILE_NAME);
        #[cfg(test)]
        if self.faults(|faults| faults.fail_marker_remove) {
            return match fs::metadata(&marker) {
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
            Err(_) => match fs::metadata(&marker) {
                Ok(_) => MarkerRemovalOutcome::StillPresent,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.confirm_marker_absent_outcome()
                }
                Err(_) => MarkerRemovalOutcome::Unknown,
            },
        }
    }

    /// 已知对话存档是否存在；用于标记缺失时判断是否按现状加载，绝不据此删除。
    pub fn has_conversation_files(&self) -> Option<bool> {
        #[cfg(test)]
        if self.faults(|faults| faults.fail_list_files) {
            return None;
        }
        if !self.chat_dir_exists() {
            return Some(false);
        }
        self.known_conversation_paths()
            .ok()
            .map(|paths| !paths.is_empty())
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
        match fs::metadata(&marker) {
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

    fn known_conversation_paths(&self) -> Result<Vec<PathBuf>, ()> {
        let entries = fs::read_dir(&self.dir).map_err(|_| ())?;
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

    /// 读取对话：缺失视为空；待处理轮次转为失败 + interrupted 并尽量写回。
    pub fn load(&self) -> LoadOutcome {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        self.load_with_stamp(stamp)
    }

    fn load_with_stamp(&self, stamp: u128) -> LoadOutcome {
        let path = self.dir.join(CONVERSATION_FILE_NAME);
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
            Err(_) => return self.quarantine(&path, stamp),
        };
        let version = value.get("version").and_then(Value::as_u64);
        match version {
            Some(version) if version > u64::from(CONVERSATION_VERSION) => {
                LoadOutcome::Unavailable(UnavailableReason::UnsupportedVersion)
            }
            Some(version) if version == u64::from(CONVERSATION_VERSION) => {
                let mut conversation = match serde_json::from_value::<Conversation>(value) {
                    Ok(conversation) => conversation,
                    Err(_) => return self.quarantine(&path, stamp),
                };
                if conversation.validate().is_err() {
                    return self.quarantine(&path, stamp);
                }
                if conversation.interrupt_pending() {
                    // 写回失败也按失败显示；下次读取会再次纠正。
                    let _ = self.save(&conversation);
                }
                LoadOutcome::Loaded {
                    conversation,
                    corrupted: false,
                }
            }
            _ => self.quarantine(&path, stamp),
        }
    }

    fn quarantine(&self, path: &Path, stamp: u128) -> LoadOutcome {
        let preserved = self.dir.join(format!("{CORRUPT_PREFIX}{stamp}"));
        // 不覆盖已有保留文件；重命名失败则禁用对话，不能继续写入。
        if preserved.exists() {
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

    /// 原子写入：同目录临时文件完整写入并落盘后重命名替换主文件。
    pub fn save(&self, conversation: &Conversation) -> Result<(), StoreError> {
        if conversation.validate().is_err() {
            return Err(StoreError);
        }
        let bytes = serde_json::to_vec(conversation).map_err(|_| StoreError)?;
        fs::create_dir_all(&self.dir).map_err(|_| StoreError)?;
        let tmp = self.dir.join(TMP_FILE_NAME);
        let path = self.dir.join(CONVERSATION_FILE_NAME);
        let mut file = File::create(&tmp).map_err(|_| StoreError)?;
        file.write_all(&bytes).map_err(|_| StoreError)?;
        file.sync_all().map_err(|_| StoreError)?;
        drop(file);
        fs::rename(&tmp, &path).map_err(|_| StoreError)?;
        if let Ok(dir) = File::open(&self.dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

fn dir_sync(dir: &Path) -> bool {
    File::open(dir).and_then(|file| file.sync_all()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let store = Store::new(dir.0.join("chat"));
        assert_eq!(
            store.load(),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: false,
            }
        );
        assert!(!dir.0.join("chat").join(CONVERSATION_FILE_NAME).exists());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = TempDir::new();
        let store = Store::new(dir.0.join("chat"));
        let conversation = completed_conversation();
        store.save(&conversation).unwrap();
        assert_eq!(
            store.load(),
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            }
        );
    }

    #[test]
    fn temporary_file_is_ignored() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join(TMP_FILE_NAME), b"garbage").unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load(),
            LoadOutcome::Loaded {
                conversation: Conversation::new(),
                corrupted: false,
            }
        );

        let conversation = completed_conversation();
        store.save(&conversation).unwrap();
        fs::write(chat.join(TMP_FILE_NAME), b"garbage").unwrap();
        assert_eq!(
            store.load(),
            LoadOutcome::Loaded {
                conversation,
                corrupted: false,
            }
        );
    }

    #[test]
    fn corrupt_file_is_renamed_preserved_and_new_conversation_starts() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        let path = chat.join(CONVERSATION_FILE_NAME);
        fs::write(&path, b"{ not valid json !!!").unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load(),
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
        store.save(&completed_conversation()).unwrap();
        assert!(preserved[0].exists());
        assert!(path.exists());
    }

    #[test]
    fn invalid_version_one_shape_is_quarantined() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        fs::write(
            chat.join(CONVERSATION_FILE_NAME),
            r#"{"version":1,"last_attempt_id":0,"messages":[{"id":1,"role":"assistant","text":"orphan"}],"turn":null}"#,
        )
        .unwrap();
        let store = Store::new(chat.clone());
        assert_eq!(
            store.load_with_stamp(100),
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
            store.load_with_stamp(101),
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
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        let original = b"broken".to_vec();
        fs::write(chat.join(CONVERSATION_FILE_NAME), &original).unwrap();
        // 预先占用带该时间戳的保留名，使保留失败。
        let occupied = chat.join(format!("{CONVERSATION_FILE_NAME}.corrupt-123"));
        fs::create_dir_all(occupied.join("inner")).unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load_with_stamp(123),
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
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        let original = br#"{"version":2,"last_attempt_id":9,"messages":[],"future":true}"#.to_vec();
        fs::write(chat.join(CONVERSATION_FILE_NAME), &original).unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(
            store.load(),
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
            store.load(),
            LoadOutcome::Unavailable(UnavailableReason::Storage)
        );
        assert!(store.save(&completed_conversation()).is_err());
    }

    #[test]
    fn write_failure_leaves_existing_file_untouched() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        let store = Store::new(chat.clone());
        let original = completed_conversation();
        store.save(&original).unwrap();

        // 临时文件位置被目录占用时写入失败，主文件必须保持原样。
        fs::create_dir_all(chat.join(TMP_FILE_NAME)).unwrap();
        let mut changed = original.clone();
        changed.begin_new_turn("new").unwrap();
        assert!(store.save(&changed).is_err());
        assert_eq!(
            store.load(),
            LoadOutcome::Loaded {
                conversation: original,
                corrupted: false,
            }
        );
    }

    #[test]
    fn pending_turn_becomes_failed_interrupted_on_load() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        let store = Store::new(chat.clone());
        let pending = pending_conversation();
        store.save(&pending).unwrap();

        let loaded = match store.load() {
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
        let chat = dir.0.join("chat");
        let store = Store::new(chat.clone());
        store.save(&pending_conversation()).unwrap();
        // 让写回失败。
        fs::create_dir_all(chat.join(TMP_FILE_NAME)).unwrap();

        let loaded = match store.load() {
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
        store.save(&completed_conversation()).unwrap();
        let _ = store.load();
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
        let store = Store::new(dir.0.join("chat"));
        let mut conversation = Conversation::new();
        conversation.begin_new_turn("hi").unwrap();
        conversation.fail_turn(1, ErrorCode::Auth).unwrap();
        conversation.begin_retry().unwrap();
        conversation.complete_turn(2, "ok".to_string()).unwrap();
        store.save(&conversation).unwrap();
        let loaded = match store.load() {
            LoadOutcome::Loaded { conversation, .. } => conversation,
            other => panic!("unexpected load outcome: {other:?}"),
        };
        assert_eq!(loaded.last_attempt_id, 2);
        assert_eq!(loaded.messages[0].role, Role::User);
        assert_eq!(loaded.messages[1].role, Role::Assistant);
        assert_eq!(loaded.turn, None);
    }

    #[test]
    fn clear_marker_roundtrip_and_known_files_only() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join(CONVERSATION_FILE_NAME), b"main").unwrap();
        fs::write(chat.join(TMP_FILE_NAME), b"tmp").unwrap();
        fs::write(chat.join("conversation.v1.json.corrupt-1"), b"c1").unwrap();
        fs::write(chat.join("conversation.v1.json.corrupt-2"), b"c2").unwrap();
        fs::write(chat.join("settings.bin"), b"settings").unwrap();
        fs::write(chat.join("notes.txt"), b"private").unwrap();
        let store = Store::new(chat.clone());

        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
        assert_eq!(store.write_clear_marker(), MarkerWriteOutcome::Written);
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Present);
        assert!(chat.join(CLEAR_MARKER_FILE_NAME).is_file());
        assert_eq!(store.clear_conversation_files(), ClearFilesOutcome::Cleared);
        assert!(!chat.join(CONVERSATION_FILE_NAME).exists());
        assert!(!chat.join(TMP_FILE_NAME).exists());
        assert!(!chat.join("conversation.v1.json.corrupt-1").exists());
        assert!(!chat.join("conversation.v1.json.corrupt-2").exists());
        assert!(chat.join(CLEAR_MARKER_FILE_NAME).exists());
        assert_eq!(fs::read(chat.join("settings.bin")).unwrap(), b"settings");
        assert_eq!(fs::read(chat.join("notes.txt")).unwrap(), b"private");
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
    }

    #[test]
    fn marker_faults_classify_not_written_unknown_and_removal() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        let store = Store::new(chat.clone());

        store.set_faults(StoreFaults {
            fail_marker_create: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.write_clear_marker(), MarkerWriteOutcome::NotWritten);
        assert!(!chat.join(CLEAR_MARKER_FILE_NAME).exists());
        store.clear_faults();

        store.set_faults(StoreFaults {
            fail_marker_write_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.write_clear_marker(), MarkerWriteOutcome::Unknown);
        assert!(chat.join(CLEAR_MARKER_FILE_NAME).exists());
        store.clear_faults();
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Present);

        store.set_faults(StoreFaults {
            fail_marker_file_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        store.clear_faults();

        store.set_faults(StoreFaults {
            fail_marker_remove: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::StillPresent
        );
        store.clear_faults();
        assert!(chat.join(CLEAR_MARKER_FILE_NAME).exists());

        store.set_faults(StoreFaults {
            fail_marker_remove_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(
            store.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedUnsynced
        );
        assert!(!chat.join(CLEAR_MARKER_FILE_NAME).exists());
        store.clear_faults();
    }

    #[test]
    fn marker_absence_requires_directory_sync_and_clear_files_retry() {
        let dir = TempDir::new();
        let chat = dir.0.join("chat");
        fs::create_dir_all(&chat).unwrap();
        fs::write(chat.join(CONVERSATION_FILE_NAME), b"main").unwrap();
        fs::write(chat.join("conversation.v1.json.corrupt-1"), b"c1").unwrap();
        let store = Store::new(chat.clone());

        store.set_faults(StoreFaults {
            fail_marker_absent_dir_sync: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Unknown);
        store.clear_faults();
        assert_eq!(store.check_clear_marker(), ClearMarkerState::Absent);
        assert_eq!(store.has_conversation_files(), Some(true));

        store.set_faults(StoreFaults {
            fail_clear_remove: Some("conversation.v1.json.corrupt-1".to_string()),
            ..StoreFaults::default()
        });
        assert_eq!(
            store.clear_conversation_files(),
            ClearFilesOutcome::Incomplete
        );
        assert!(chat.join("conversation.v1.json.corrupt-1").exists());
        store.clear_faults();
        assert_eq!(store.clear_conversation_files(), ClearFilesOutcome::Cleared);
        assert_eq!(store.has_conversation_files(), Some(false));

        store.set_faults(StoreFaults {
            fail_list_files: true,
            ..StoreFaults::default()
        });
        assert_eq!(store.has_conversation_files(), None);
        store.clear_faults();

        let missing = Store::new(dir.0.join("missing"));
        assert_eq!(missing.check_clear_marker(), ClearMarkerState::Absent);
        assert_eq!(missing.has_conversation_files(), Some(false));
        assert_eq!(missing.write_clear_marker(), MarkerWriteOutcome::Written);
        assert_eq!(
            missing.clear_conversation_files(),
            ClearFilesOutcome::Cleared
        );
        assert_eq!(
            missing.remove_clear_marker(),
            MarkerRemovalOutcome::RemovedSynced
        );
    }
}

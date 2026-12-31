//! 个人档案页（#30）的纯校验与状态决定：不依赖界面、平台或异步运行时。
//! 真实组件 `ui::profile::ProfilePage` 与主机单测共用同一套判定；
//! 档案读取、保存与权威校验由控制器、协议与原生层负责。
//! 档案文本只用于页面与保存请求，不写入日志或诊断。

use super::protocol::{normalize_profile, ProfileError};
use super::{ProfileReadOutcome, ProfileSaveOutcome, ProfileSaveRejection};

/// 保存校验失败文案（字段内/页面错误，与设计一致）。
pub const PROFILE_TOO_LONG_TEXT: &str = "个人档案最多 1000 字";
pub const PROFILE_INVALID_TEXT: &str = "个人档案包含不支持的字符";
/// 已知保存失败（含 Busy/ClearInProgress/Storage）的固定文案。
pub const PROFILE_SAVE_FAILED_TEXT: &str = "保存失败，请稍后重试";
/// 读取失败（Busy/ClearInProgress/Unavailable）的固定文案；不显示旧档案。
pub const PROFILE_READ_FAILED_TEXT: &str = "无法读取个人档案，请稍后重试";

/// 读取状态：读取中禁用字段与保存；失败可返回/重试；异常态由 app 接管。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Loaded,
    Failed(&'static str),
    Takeover,
}

/// 读取响应到页面状态的判定；旧页面 epoch 的迟到响应一律丢弃。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadEffect {
    Ignore,
    /// 完整回填档案正文（不截断、不遮蔽）。
    Fill(String),
    /// 显示读取失败，保持可返回/重试，不显示旧档案。
    Fail(&'static str),
    /// Unverifiable/Newer：由 app 异常页接管，不显示成功或本地错误。
    Takeover,
}

/// 保存结果到页面动作：只有已保存才清空输入并回对话；结果不明/新版本由 app 接管；
/// 已知失败保留输入并显示对应文案；旧页面 epoch 的迟到结果不产生任何动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveEffect {
    pub stale: bool,
    pub close: bool,
    pub clear_input: bool,
    pub blur_input: bool,
    pub takeover: bool,
    pub error: Option<&'static str>,
}

impl SaveEffect {
    fn stale() -> Self {
        Self {
            stale: true,
            close: false,
            clear_input: false,
            blur_input: false,
            takeover: false,
            error: None,
        }
    }

    fn known_failure(error: &'static str) -> Self {
        Self {
            stale: false,
            close: false,
            clear_input: false,
            blur_input: false,
            takeover: false,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackAction {
    Ignore,
    Leave,
}

/// 本地校验直接复用协议规范化（不平行实现）：裁剪首尾空白、1000 标量上限、
/// 控制符规则；返回可提交的规范化文本，或按首个错误给出固定文案。
pub fn validate_profile(text: &str) -> Result<String, &'static str> {
    match normalize_profile(text) {
        Ok(normalized) => Ok(normalized),
        Err(ProfileError::TooLong) => Err(PROFILE_TOO_LONG_TEXT),
        Err(ProfileError::Invalid) => Err(PROFILE_INVALID_TEXT),
    }
}

pub fn is_dirty(saved_text: &str, draft: &str) -> bool {
    saved_text != draft
}

/// 保存中忽略返回；其余情况直接返回对话并舍弃未保存编辑，不弹确认。
pub fn back_action(saving: bool, unsaved_edits: bool) -> BackAction {
    let _ = unsaved_edits;
    if saving {
        BackAction::Ignore
    } else {
        BackAction::Leave
    }
}

/// 页面 epoch：重试读取或离开页面时递增，用于丢弃旧响应。
pub fn next_page_epoch(current: u64) -> u64 {
    current.wrapping_add(1)
}

pub fn response_is_current(response_epoch: u64, page_epoch: u64) -> bool {
    response_epoch == page_epoch
}

/// 读取中/读取失败/异常接管时禁用字段；保存中也锁定字段。
pub fn form_locked(state: &LoadState, saving: bool) -> bool {
    !matches!(state, LoadState::Loaded) || saving
}

/// 仅在已读取且非保存中时允许保存（留空保存清空也需已读取完成）。
pub fn can_save(state: &LoadState, saving: bool) -> bool {
    matches!(state, LoadState::Loaded) && !saving
}

pub fn rejection_text(reason: ProfileSaveRejection) -> &'static str {
    match reason {
        ProfileSaveRejection::TooLong => PROFILE_TOO_LONG_TEXT,
        ProfileSaveRejection::Invalid => PROFILE_INVALID_TEXT,
        ProfileSaveRejection::Storage => PROFILE_SAVE_FAILED_TEXT,
    }
}

pub fn read_effect(
    response_epoch: u64,
    page_epoch: u64,
    outcome: ProfileReadOutcome,
) -> ReadEffect {
    if !response_is_current(response_epoch, page_epoch) {
        return ReadEffect::Ignore;
    }
    match outcome {
        ProfileReadOutcome::Loaded { text } => ReadEffect::Fill(text),
        ProfileReadOutcome::Busy
        | ProfileReadOutcome::ClearInProgress
        | ProfileReadOutcome::Unavailable => ReadEffect::Fail(PROFILE_READ_FAILED_TEXT),
        ProfileReadOutcome::Unverifiable | ProfileReadOutcome::Newer => ReadEffect::Takeover,
    }
}

pub fn save_effect(
    response_epoch: u64,
    page_epoch: u64,
    outcome: ProfileSaveOutcome,
) -> SaveEffect {
    if !response_is_current(response_epoch, page_epoch) {
        return SaveEffect::stale();
    }
    match outcome {
        ProfileSaveOutcome::Saved => SaveEffect {
            stale: false,
            close: true,
            clear_input: true,
            blur_input: true,
            takeover: false,
            error: None,
        },
        ProfileSaveOutcome::Rejected(reason) => SaveEffect::known_failure(rejection_text(reason)),
        ProfileSaveOutcome::Busy | ProfileSaveOutcome::ClearInProgress => {
            SaveEffect::known_failure(PROFILE_SAVE_FAILED_TEXT)
        }
        ProfileSaveOutcome::Unverifiable | ProfileSaveOutcome::Newer => SaveEffect {
            stale: false,
            close: false,
            clear_input: false,
            blur_input: true,
            takeover: true,
            error: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_profile_uses_protocol_normalization_rules() {
        assert_eq!(
            validate_profile("  小林\n不吃辣  "),
            Ok("小林\n不吃辣".to_string())
        );
        assert_eq!(validate_profile("   "), Ok(String::new()));
        assert_eq!(validate_profile(&"字".repeat(1000)), Ok("字".repeat(1000)));
        assert_eq!(
            validate_profile(&"字".repeat(1001)),
            Err(PROFILE_TOO_LONG_TEXT)
        );
        assert_eq!(validate_profile("a\u{0000}b"), Err(PROFILE_INVALID_TEXT));
        // 允许换行、回车、制表符与 U+2028/U+2029（不属于控制符）。
        assert_eq!(
            validate_profile("第一行\r\n\t第二行\u{2028}第三行\u{2029}第四行"),
            Ok("第一行\r\n\t第二行\u{2028}第三行\u{2029}第四行".to_string())
        );
    }

    #[test]
    fn read_effects_cover_loaded_errors_takeover_and_stale_epoch() {
        assert_eq!(next_page_epoch(1), 2);
        assert!(response_is_current(2, 2));
        assert!(!response_is_current(1, 2));

        assert_eq!(
            read_effect(
                1,
                1,
                ProfileReadOutcome::Loaded {
                    text: "完整档案".to_string()
                }
            ),
            ReadEffect::Fill("完整档案".to_string())
        );
        // 离开/重试后返回的旧读取结果必须丢弃，不显示旧档案。
        assert_eq!(
            read_effect(
                1,
                2,
                ProfileReadOutcome::Loaded {
                    text: "旧页面档案".to_string()
                }
            ),
            ReadEffect::Ignore
        );
        for outcome in [
            ProfileReadOutcome::Busy,
            ProfileReadOutcome::ClearInProgress,
            ProfileReadOutcome::Unavailable,
        ] {
            assert_eq!(
                read_effect(1, 1, outcome),
                ReadEffect::Fail(PROFILE_READ_FAILED_TEXT)
            );
        }
        for outcome in [ProfileReadOutcome::Unverifiable, ProfileReadOutcome::Newer] {
            assert_eq!(read_effect(1, 1, outcome.clone()), ReadEffect::Takeover);
            assert_eq!(read_effect(1, 2, outcome), ReadEffect::Ignore);
        }
    }

    #[test]
    fn save_effects_cover_saved_rejected_busy_unknown_newer_and_stale_epoch() {
        let saved = save_effect(1, 1, ProfileSaveOutcome::Saved);
        assert!(!saved.stale);
        assert!(saved.close);
        assert!(saved.clear_input);
        assert!(saved.blur_input);
        assert!(!saved.takeover);
        assert!(saved.error.is_none());

        let cases = [
            (ProfileSaveRejection::TooLong, PROFILE_TOO_LONG_TEXT),
            (ProfileSaveRejection::Invalid, PROFILE_INVALID_TEXT),
            (ProfileSaveRejection::Storage, PROFILE_SAVE_FAILED_TEXT),
        ];
        for (reason, text) in cases {
            let effect = save_effect(1, 1, ProfileSaveOutcome::Rejected(reason));
            assert!(!effect.close, "{reason:?}");
            assert!(!effect.clear_input, "{reason:?}");
            assert!(!effect.blur_input, "{reason:?}");
            assert!(!effect.takeover, "{reason:?}");
            assert_eq!(effect.error, Some(text), "{reason:?}");
        }
        for outcome in [
            ProfileSaveOutcome::Busy,
            ProfileSaveOutcome::ClearInProgress,
        ] {
            let effect = save_effect(1, 1, outcome);
            assert!(!effect.close);
            assert!(!effect.clear_input);
            assert!(!effect.blur_input);
            assert!(!effect.takeover);
            assert_eq!(effect.error, Some(PROFILE_SAVE_FAILED_TEXT));
        }
        for outcome in [ProfileSaveOutcome::Unverifiable, ProfileSaveOutcome::Newer] {
            let effect = save_effect(1, 1, outcome);
            assert!(!effect.close);
            assert!(!effect.clear_input);
            assert!(effect.blur_input);
            assert!(effect.takeover);
            assert!(effect.error.is_none());
        }
        // 离开/重试后的迟到保存结果不产生任何动作（即使结果是 Saved）。
        let stale = save_effect(1, 2, ProfileSaveOutcome::Saved);
        assert!(stale.stale);
        assert!(!stale.close);
        assert!(!stale.clear_input);
        assert!(!stale.blur_input);
        assert!(!stale.takeover);
        assert!(stale.error.is_none());
    }

    #[test]
    fn back_and_unsaved_edits_and_save_enablement() {
        assert!(!is_dirty("已保存", "已保存"));
        assert!(is_dirty("已保存", "已保存 + 编辑"));
        // 未保存修改不阻止返回、不弹确认；保存中忽略返回。
        assert_eq!(back_action(true, true), BackAction::Ignore);
        assert_eq!(back_action(true, false), BackAction::Ignore);
        assert_eq!(back_action(false, true), BackAction::Leave);
        assert_eq!(back_action(false, false), BackAction::Leave);

        assert!(can_save(&LoadState::Loaded, false));
        assert!(!can_save(&LoadState::Loaded, true));
        for state in [
            LoadState::Loading,
            LoadState::Failed(PROFILE_READ_FAILED_TEXT),
            LoadState::Takeover,
        ] {
            assert!(!can_save(&state, false), "{state:?}");
            assert!(!can_save(&state, true), "{state:?}");
            assert!(form_locked(&state, false), "{state:?}");
        }
        assert!(!form_locked(&LoadState::Loaded, false));
        assert!(form_locked(&LoadState::Loaded, true));
    }
}

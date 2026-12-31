//! 清除过程中的草稿、旧页面状态与发送/重试可用性归约。
//! 纯判定，不依赖界面或 Android；真实 UI 与主机测试共用。

use super::clear::{ClearResult, ClearState};

/// 已提交的清除（Cleared/Incomplete）才丢弃草稿、notice 与旧页面状态。
pub fn reset_chat_view_for_outcome(result: ClearResult) -> bool {
    matches!(result, ClearResult::Cleared | ClearResult::Incomplete)
}

/// 快照进入/处于 Incomplete 表示清除已提交，需丢弃旧页面状态；其余状态保留（隐藏或未提交）。
pub fn reset_chat_view_for_state(state: ClearState) -> bool {
    matches!(state, ClearState::Incomplete)
}

/// 状态型 Incomplete 每个清除代次只重置一次；由 UI 记录上次已重置代次去重。
pub fn should_reset_incomplete_state(
    state: ClearState,
    generation: u64,
    last_reset_generation: Option<u64>,
) -> bool {
    reset_chat_view_for_state(state) && last_reset_generation != Some(generation)
}

/// 发送是否可用：仅 Ready、有草稿、非发送中且无等待回复时可发送。
pub fn send_allowed(
    clear_state: ClearState,
    has_draft: bool,
    sending: bool,
    pending: bool,
) -> bool {
    clear_state == ClearState::Ready && has_draft && !sending && !pending
}

/// 重试是否可用：仅 Ready 且非发送中、无等待回复时可重试；清除锁定（含待核实）一律禁止。
pub fn retry_allowed(clear_state: ClearState, sending: bool, pending: bool) -> bool {
    clear_state == ClearState::Ready && !sending && !pending
}

/// 发送/重试从 0→1 开始时收起成功或未开始提示；已在进行中不重复触发。
pub fn clear_notices_on_send_start(previous_sending: bool, current_sending: bool) -> bool {
    !previous_sending && current_sending
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::clear::{ClearResult, ClearState};

    /// 按真实 UI 的调用顺序模拟草稿/清除状态；只调用上面的生产判定函数。
    struct UiState {
        draft: String,
        clear_state: ClearState,
        generation: u64,
        sending: bool,
        pending: bool,
        success_notice: bool,
        unstarted_notice: bool,
        reset_epoch: u64,
        last_incomplete_generation: Option<u64>,
    }

    impl UiState {
        fn new() -> Self {
            Self {
                draft: String::new(),
                clear_state: ClearState::Ready,
                generation: 1,
                sending: false,
                pending: false,
                success_notice: false,
                unstarted_notice: false,
                reset_epoch: 0,
                last_incomplete_generation: None,
            }
        }

        fn type_draft(&mut self, text: &str) {
            self.draft = text.to_string();
        }

        fn apply_outcome(&mut self, result: ClearResult) {
            if reset_chat_view_for_outcome(result) {
                self.draft.clear();
                self.sending = false;
                self.reset_epoch += 1;
            }
            match result {
                ClearResult::Cleared => {
                    self.clear_state = ClearState::Ready;
                    self.success_notice = true;
                    self.unstarted_notice = false;
                }
                ClearResult::NotStarted => {
                    self.clear_state = ClearState::Ready;
                    self.success_notice = false;
                    self.unstarted_notice = true;
                }
                ClearResult::Restored => {
                    self.clear_state = ClearState::Ready;
                    self.success_notice = false;
                    self.unstarted_notice = false;
                }
                ClearResult::Incomplete => {
                    self.clear_state = ClearState::Incomplete;
                    self.success_notice = false;
                    self.unstarted_notice = false;
                    self.last_incomplete_generation = Some(self.generation);
                }
                ClearResult::PendingVerification => {
                    self.clear_state = ClearState::PendingVerification;
                    self.success_notice = false;
                    self.unstarted_notice = false;
                }
                ClearResult::Stale | ClearResult::Blocked => {}
            }
        }

        fn apply_snapshot_state(&mut self, state: ClearState, generation: u64) {
            self.clear_state = state;
            self.generation = generation;
            if should_reset_incomplete_state(state, generation, self.last_incomplete_generation) {
                self.last_incomplete_generation = Some(generation);
                self.draft.clear();
                self.sending = false;
                self.reset_epoch += 1;
            }
        }

        fn start_send(&mut self) {
            let previous = self.sending;
            self.sending = true;
            if clear_notices_on_send_start(previous, self.sending) {
                self.success_notice = false;
                self.unstarted_notice = false;
            }
        }

        fn finish_send(&mut self) {
            self.sending = false;
        }

        fn can_send(&self) -> bool {
            send_allowed(
                self.clear_state,
                !self.draft.trim().is_empty(),
                self.sending,
                self.pending,
            )
        }

        fn can_retry(&self) -> bool {
            retry_allowed(self.clear_state, self.sending, self.pending)
        }
    }

    #[test]
    fn reset_flags_cover_every_result_and_state() {
        assert!(reset_chat_view_for_outcome(ClearResult::Cleared));
        assert!(reset_chat_view_for_outcome(ClearResult::Incomplete));
        assert!(!reset_chat_view_for_outcome(ClearResult::NotStarted));
        assert!(!reset_chat_view_for_outcome(ClearResult::Restored));
        assert!(!reset_chat_view_for_outcome(
            ClearResult::PendingVerification
        ));
        assert!(!reset_chat_view_for_outcome(ClearResult::Stale));
        assert!(!reset_chat_view_for_outcome(ClearResult::Blocked));

        assert!(reset_chat_view_for_state(ClearState::Incomplete));
        assert!(!reset_chat_view_for_state(ClearState::Ready));
        assert!(!reset_chat_view_for_state(ClearState::Clearing));
        assert!(!reset_chat_view_for_state(ClearState::PendingVerification));
    }

    #[test]
    fn not_started_keeps_draft_then_cleared_discards_and_disables_send() {
        // 对应设备失败序列：NotStarted 保留草稿，随后 Cleared 必须清空并禁止发送。
        let mut state = UiState::new();
        state.type_draft("mina-test-user-2");
        state.apply_outcome(ClearResult::NotStarted);
        assert_eq!(state.draft, "mina-test-user-2");
        assert_eq!(state.reset_epoch, 0);
        assert!(state.unstarted_notice);
        assert!(state.can_send());

        state.apply_outcome(ClearResult::Cleared);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(state.success_notice);
        assert!(!state.can_send());
    }

    #[test]
    fn incomplete_discards_draft_and_locks_send_and_retry_once() {
        let mut state = UiState::new();
        state.type_draft("draft");
        state.generation = 2;
        state.apply_outcome(ClearResult::Incomplete);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert_eq!(state.clear_state, ClearState::Incomplete);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // 同一代次的 Incomplete 快照不重复重置。
        state.apply_snapshot_state(ClearState::Incomplete, 2);
        assert_eq!(state.reset_epoch, 1);

        // 状态型 Incomplete（如重启恢复）每代次重置一次，草稿不保留。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::Incomplete, 2);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());
        assert!(!state.can_retry());
        state.apply_snapshot_state(ClearState::Incomplete, 2);
        assert_eq!(state.reset_epoch, 1);
    }

    #[test]
    fn not_started_and_restored_keep_draft_and_allow_send_and_retry() {
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_outcome(ClearResult::NotStarted);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());

        state.apply_outcome(ClearResult::Restored);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());
    }

    #[test]
    fn pending_verification_locks_but_keeps_hidden_draft_until_recheck_result() {
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::PendingVerification, 2);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // Recheck 未提交：恢复原对话并保留草稿。
        state.apply_outcome(ClearResult::Restored);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());

        // Recheck NotStarted：同样保留。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::PendingVerification, 2);
        state.apply_outcome(ClearResult::NotStarted);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());

        // Recheck 已提交：Cleared 丢弃草稿并停止发送。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::PendingVerification, 2);
        state.apply_outcome(ClearResult::Cleared);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());

        // Recheck Incomplete：丢弃草稿并锁定发送/重试。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::PendingVerification, 2);
        state.apply_outcome(ClearResult::Incomplete);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // Recheck 仍待核实：继续锁定且不丢草稿。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::PendingVerification, 2);
        state.apply_outcome(ClearResult::PendingVerification);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());
    }

    #[test]
    fn clearing_locks_send_and_retry_but_keeps_hidden_draft() {
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::Clearing, 2);
        assert_eq!(state.draft, "draft");
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // NotStarted 恢复后草稿仍可用。
        state.apply_snapshot_state(ClearState::Ready, 2);
        state.apply_outcome(ClearResult::NotStarted);
        assert_eq!(state.draft, "draft");
        assert!(state.can_send());
        assert!(state.can_retry());

        // Clearing 后 Cleared：丢弃草稿。
        let mut state = UiState::new();
        state.type_draft("draft");
        state.apply_snapshot_state(ClearState::Clearing, 2);
        state.apply_outcome(ClearResult::Cleared);
        assert!(state.draft.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());
    }

    #[test]
    fn send_start_clears_success_or_unstarted_notice_only_on_false_to_true() {
        assert!(clear_notices_on_send_start(false, true));
        assert!(!clear_notices_on_send_start(false, false));
        assert!(!clear_notices_on_send_start(true, true));
        assert!(!clear_notices_on_send_start(true, false));

        let mut state = UiState::new();
        state.success_notice = true;
        state.type_draft("draft");
        state.start_send();
        assert!(!state.success_notice);
        assert!(!state.unstarted_notice);
        assert!(!state.can_send());

        state.finish_send();
        assert!(state.can_send());

        let mut state = UiState::new();
        state.unstarted_notice = true;
        state.type_draft("draft");
        state.start_send();
        assert!(!state.unstarted_notice);
    }

    #[test]
    fn send_and_retry_allowed_boundaries() {
        assert!(send_allowed(ClearState::Ready, true, false, false));
        assert!(!send_allowed(ClearState::Ready, false, false, false));
        assert!(!send_allowed(ClearState::Ready, true, true, false));
        assert!(!send_allowed(ClearState::Ready, true, false, true));
        for state in [
            ClearState::Clearing,
            ClearState::Incomplete,
            ClearState::PendingVerification,
        ] {
            assert!(!send_allowed(state, true, false, false), "{state:?}");
            assert!(!retry_allowed(state, false, false), "{state:?}");
        }

        assert!(retry_allowed(ClearState::Ready, false, false));
        assert!(!retry_allowed(ClearState::Ready, true, false));
        assert!(!retry_allowed(ClearState::Ready, false, true));
    }

    #[test]
    fn incomplete_state_reset_is_once_per_generation() {
        assert!(should_reset_incomplete_state(
            ClearState::Incomplete,
            2,
            None
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::Incomplete,
            2,
            Some(2)
        ));
        assert!(should_reset_incomplete_state(
            ClearState::Incomplete,
            3,
            Some(2)
        ));
        assert!(!should_reset_incomplete_state(ClearState::Ready, 2, None));
        assert!(!should_reset_incomplete_state(
            ClearState::Clearing,
            2,
            None
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::PendingVerification,
            2,
            None
        ));
    }
}

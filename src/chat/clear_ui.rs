//! 清除过程中的草稿/旧页面状态与发送/重试可用性归约。
//! 纯判定，不依赖界面或 Android；真实 UI 与主机测试共用。

use super::clear::{ClearResult, ClearScope, ClearScopeKind, ClearState};

/// 清除结果中需要丢弃草稿/旧页面状态的目标角色；仅已提交的 Cleared/Incomplete 且带已知范围时生效。
pub fn reset_targets_for_outcome(result: ClearResult, scope: Option<&ClearScope>) -> Vec<u64> {
    match result {
        ClearResult::Cleared | ClearResult::Incomplete => {
            scope.map(|scope| scope.targets.clone()).unwrap_or_default()
        }
        ClearResult::NotStarted
        | ClearResult::Restored
        | ClearResult::PendingVerification
        | ClearResult::Stale
        | ClearResult::Blocked => Vec::new(),
    }
}

/// 该角色是否需要因本次清除结果丢弃草稿与旧页面状态。
pub fn reset_chat_view_for_outcome(
    result: ClearResult,
    scope: Option<&ClearScope>,
    role_id: u64,
) -> bool {
    reset_targets_for_outcome(result, scope).contains(&role_id)
}

/// 快照状态为 Incomplete 且范围包含该角色时，表示已提交清除；其余保留（隐藏或未提交）。
pub fn reset_chat_view_for_state(
    state: ClearState,
    scope: Option<&ClearScope>,
    role_id: u64,
) -> bool {
    state == ClearState::Incomplete && scope.is_some_and(|scope| scope.contains(role_id))
}

/// 状态型 Incomplete 每个清除代次、每个目标只重置一次。
pub fn should_reset_incomplete_state(
    state: ClearState,
    generation: u64,
    last_reset_generation: Option<u64>,
    scope: Option<&ClearScope>,
    role_id: u64,
) -> bool {
    reset_chat_view_for_state(state, scope, role_id) && last_reset_generation != Some(generation)
}

/// 发送/重试可用性的输入：全局单在途、角色加载、设置异常、清除锁定与当前角色配置共同裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionGate {
    pub clear_state: ClearState,
    pub has_draft: bool,
    pub sending: bool,
    pub pending: bool,
    pub role_loading: bool,
    pub in_flight: bool,
    pub settings_ok: bool,
    pub configured: bool,
}

fn base_action_allowed(gate: ActionGate) -> bool {
    gate.clear_state == ClearState::Ready
        && !gate.sending
        && !gate.pending
        && !gate.role_loading
        && !gate.in_flight
        && gate.settings_ok
        && gate.configured
}

/// 发送是否可用：仅 Ready、有草稿、无全局在途/等待/加载/异常且当前角色已配置时可发送。
pub fn send_allowed(gate: ActionGate) -> bool {
    base_action_allowed(gate) && gate.has_draft
}

/// 重试是否可用：仅 Ready、无全局在途/等待/加载/异常且当前角色已配置时可重试。
pub fn retry_allowed(gate: ActionGate) -> bool {
    base_action_allowed(gate)
}

/// 发送/重试从 0→1 开始时收起成功或未开始提示；已在进行中不重复触发。
pub fn clear_notices_on_send_start(previous_sending: bool, current_sending: bool) -> bool {
    !previous_sending && current_sending
}

/// 清除成功提示按确认范围：仅当前角色点名，全部角色固定文案。
pub fn clear_success_text(scope: Option<&ClearScope>, role_name: Option<&str>) -> String {
    match scope {
        Some(scope) if scope.kind == ClearScopeKind::All => "已清除全部角色的本机历史".to_string(),
        Some(_) => format!(
            "已清除{}的本机历史",
            role_name
                .filter(|name| !name.is_empty())
                .unwrap_or("当前角色")
        ),
        None => "本机历史已清除".to_string(),
    }
}

/// 清除确认框的标题、正文段落与确认按钮文案；只含角色名和固定边界说明，不含聊天/记忆正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearConfirmText {
    pub title: String,
    pub paragraphs: Vec<String>,
    pub confirm_label: String,
}

/// 清除确认文案：仅当前角色说明收到的转交副本随角色清除、已发出的副本保留在目标角色；
/// 全部角色说明所有角色及角色间转交副本一并清除。角色名缺失时回退为「当前角色」。
pub fn clear_confirm_text(kind: ClearScopeKind, role_name: &str) -> ClearConfirmText {
    let name = if role_name.trim().is_empty() {
        "当前角色"
    } else {
        role_name
    };
    match kind {
        ClearScopeKind::All => ClearConfirmText {
            title: "清除全部角色的本机历史？".to_string(),
            paragraphs: vec![
                "将清除所有角色的聊天、草稿、失败和未完成轮次、最近请求、角色记忆，以及角色间转交的副本（包括全部已收到的副本）；无法恢复。".to_string(),
                "保留角色、设定、个人档案、模型配置与密钥。".to_string(),
                "已发送给外部服务的数据无法撤回。".to_string(),
            ],
            confirm_label: "清除全部角色的历史".to_string(),
        },
        ClearScopeKind::Current => ClearConfirmText {
            title: format!("清除{name}的本机历史？"),
            paragraphs: vec![
                format!(
                    "将清除{name}的聊天、草稿、失败和未完成轮次、最近请求、角色记忆，以及它从其他角色收到的转交副本；无法恢复。"
                ),
                format!(
                    "其他角色已收到的、来自{name}的记忆副本不会随这次清除消失；需要时请到对应角色清除。"
                ),
                "保留角色、设定、个人档案、模型配置与密钥；其他角色的历史与记忆不变。".to_string(),
                "已发送给外部服务的数据无法撤回。".to_string(),
            ],
            confirm_label: format!("清除{name}的历史"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::clear::{ClearResult, ClearScope, ClearState};
    use std::collections::HashMap;

    fn current_scope(role: u64) -> ClearScope {
        ClearScope::current(role)
    }

    fn all_scope(roles: &[u64]) -> ClearScope {
        ClearScope::all(roles.iter().copied())
    }

    /// 按真实 UI 的调用顺序模拟多角色草稿/页面状态；只调用上面的生产判定函数。
    struct UiState {
        drafts: HashMap<u64, String>,
        current: u64,
        clear_state: ClearState,
        generation: u64,
        sending: bool,
        pending: bool,
        role_loading: bool,
        in_flight: bool,
        settings_ok: bool,
        configured: bool,
        success_notice: bool,
        unstarted_notice: bool,
        reset_epoch: u64,
        last_incomplete_generation: Option<u64>,
    }

    impl UiState {
        fn new(current: u64) -> Self {
            Self {
                drafts: HashMap::new(),
                current,
                clear_state: ClearState::Ready,
                generation: 1,
                sending: false,
                pending: false,
                role_loading: false,
                in_flight: false,
                settings_ok: true,
                configured: true,
                success_notice: false,
                unstarted_notice: false,
                reset_epoch: 0,
                last_incomplete_generation: None,
            }
        }

        fn type_draft(&mut self, role: u64, text: &str) {
            self.drafts.insert(role, text.to_string());
        }

        fn draft(&self, role: u64) -> Option<&str> {
            self.drafts.get(&role).map(String::as_str)
        }

        fn apply_outcome(&mut self, result: ClearResult, scope: Option<&ClearScope>) {
            let targets = reset_targets_for_outcome(result, scope);
            for role in &targets {
                self.drafts.remove(role);
            }
            if targets.contains(&self.current) {
                self.reset_epoch += 1;
                self.sending = false;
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

        fn apply_snapshot_state(
            &mut self,
            state: ClearState,
            generation: u64,
            scope: Option<&ClearScope>,
        ) {
            self.clear_state = state;
            self.generation = generation;
            if should_reset_incomplete_state(
                state,
                generation,
                self.last_incomplete_generation,
                scope,
                self.current,
            ) {
                for role in reset_targets_for_outcome(ClearResult::Incomplete, scope) {
                    self.drafts.remove(&role);
                }
                self.last_incomplete_generation = Some(generation);
                self.sending = false;
                self.reset_epoch += 1;
            }
        }

        fn gate(&self) -> ActionGate {
            ActionGate {
                clear_state: self.clear_state,
                has_draft: self
                    .drafts
                    .get(&self.current)
                    .is_some_and(|draft| !draft.trim().is_empty()),
                sending: self.sending,
                pending: self.pending,
                role_loading: self.role_loading,
                in_flight: self.in_flight,
                settings_ok: self.settings_ok,
                configured: self.configured,
            }
        }

        fn can_send(&self) -> bool {
            send_allowed(self.gate())
        }

        fn can_retry(&self) -> bool {
            retry_allowed(self.gate())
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
    }

    #[test]
    fn reset_targets_are_scoped_to_known_committed_outcomes() {
        let current = current_scope(2);
        let all = all_scope(&[0, 1, 2]);
        assert_eq!(
            reset_targets_for_outcome(ClearResult::Cleared, Some(&current)),
            vec![2]
        );
        assert_eq!(
            reset_targets_for_outcome(ClearResult::Incomplete, Some(&current)),
            vec![2]
        );
        assert_eq!(
            reset_targets_for_outcome(ClearResult::Cleared, Some(&all)),
            vec![0, 1, 2]
        );
        for result in [
            ClearResult::NotStarted,
            ClearResult::Restored,
            ClearResult::PendingVerification,
            ClearResult::Stale,
            ClearResult::Blocked,
        ] {
            assert!(reset_targets_for_outcome(result, Some(&all)).is_empty());
        }
        assert!(reset_targets_for_outcome(ClearResult::Cleared, None).is_empty());

        assert!(reset_chat_view_for_outcome(
            ClearResult::Cleared,
            Some(&current),
            2
        ));
        assert!(!reset_chat_view_for_outcome(
            ClearResult::Cleared,
            Some(&current),
            1
        ));
        assert!(reset_chat_view_for_outcome(
            ClearResult::Incomplete,
            Some(&all),
            1
        ));
        assert!(!reset_chat_view_for_outcome(
            ClearResult::NotStarted,
            Some(&all),
            1
        ));

        assert!(reset_chat_view_for_state(
            ClearState::Incomplete,
            Some(&current),
            2
        ));
        assert!(!reset_chat_view_for_state(
            ClearState::Incomplete,
            Some(&current),
            1
        ));
        for state in [
            ClearState::Ready,
            ClearState::Clearing,
            ClearState::PendingVerification,
        ] {
            assert!(!reset_chat_view_for_state(state, Some(&all), 1));
        }
    }

    #[test]
    fn success_text_names_current_role_and_uses_all_copy_for_all_scope() {
        let current = current_scope(2);
        let all = all_scope(&[0, 1, 2]);
        assert_eq!(
            clear_success_text(Some(&current), Some("阿禾")),
            "已清除阿禾的本机历史"
        );
        assert_eq!(
            clear_success_text(Some(&all), Some("阿禾")),
            "已清除全部角色的本机历史"
        );
        assert_eq!(
            clear_success_text(Some(&current), None),
            "已清除当前角色的本机历史"
        );
        assert_eq!(clear_success_text(None, None), "本机历史已清除");
    }

    #[test]
    fn not_started_then_cleared_only_clears_target_role_draft() {
        // 设备失败序列 + 多角色：A 在途/有草稿，当前 B；只清 B 时 A 草稿保留。
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "mina-test-user-2");
        let scope = current_scope(2);

        state.apply_outcome(ClearResult::NotStarted, None);
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), Some("mina-test-user-2"));
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());

        state.apply_outcome(ClearResult::Cleared, Some(&scope));
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), None);
        assert_eq!(state.reset_epoch, 1);
        assert!(state.success_notice);
        assert!(!state.can_send());
    }

    #[test]
    fn incomplete_all_clears_all_drafts_and_locks_send_and_retry() {
        let mut state = UiState::new(2);
        state.type_draft(0, "draft-mina");
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::Incomplete, Some(&all_scope(&[0, 1, 2])));
        assert!(state.drafts.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert_eq!(state.clear_state, ClearState::Incomplete);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // 同一代次的 Incomplete 快照不重复重置。
        state.apply_snapshot_state(ClearState::Incomplete, 1, Some(&all_scope(&[0, 1, 2])));
        assert_eq!(state.reset_epoch, 1);
    }

    #[test]
    fn not_started_and_restored_keep_all_drafts_and_allow_send_retry() {
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::NotStarted, None);
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());

        let scope = all_scope(&[0, 1, 2]);
        state.apply_outcome(ClearResult::Restored, Some(&scope));
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());
    }

    #[test]
    fn pending_verification_locks_but_keeps_hidden_drafts_until_recheck_result() {
        let scope = current_scope(2);
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::PendingVerification, Some(&scope));
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // Recheck 未提交：恢复并保留草稿。
        state.apply_outcome(ClearResult::Restored, Some(&scope));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());
        assert!(state.can_retry());

        // Recheck NotStarted：同样保留。
        let mut state = UiState::new(2);
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::PendingVerification, Some(&scope));
        state.apply_outcome(ClearResult::NotStarted, None);
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(state.can_send());

        // Recheck 已提交 Cleared：只清目标角色草稿并停止发送。
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::PendingVerification, Some(&scope));
        state.apply_outcome(ClearResult::Cleared, Some(&scope));
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), None);
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());

        // Recheck Incomplete（全部）：清全部并锁定发送/重试。
        let all = all_scope(&[0, 1, 2]);
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::PendingVerification, Some(&all));
        state.apply_outcome(ClearResult::Incomplete, Some(&all));
        assert!(state.drafts.is_empty());
        assert_eq!(state.reset_epoch, 1);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        // Recheck 仍待核实：继续锁定且不丢草稿。
        let mut state = UiState::new(2);
        state.type_draft(2, "draft-b");
        state.apply_outcome(ClearResult::PendingVerification, Some(&scope));
        state.apply_outcome(ClearResult::PendingVerification, Some(&scope));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());
    }

    #[test]
    fn clearing_locks_send_and_retry_but_keeps_hidden_drafts() {
        let mut state = UiState::new(2);
        state.type_draft(1, "draft-a");
        state.type_draft(2, "draft-b");
        state.apply_snapshot_state(ClearState::Clearing, 2, Some(&all_scope(&[0, 1, 2])));
        assert_eq!(state.draft(1), Some("draft-a"));
        assert_eq!(state.draft(2), Some("draft-b"));
        assert_eq!(state.reset_epoch, 0);
        assert!(!state.can_send());
        assert!(!state.can_retry());

        state.apply_snapshot_state(ClearState::Ready, 2, None);
        state.apply_outcome(ClearResult::NotStarted, None);
        assert_eq!(state.draft(2), Some("draft-b"));
        assert!(state.can_send());
        assert!(state.can_retry());
    }

    #[test]
    fn action_gate_blocks_global_in_flight_role_loading_settings_and_unconfigured() {
        let base = ActionGate {
            clear_state: ClearState::Ready,
            has_draft: true,
            sending: false,
            pending: false,
            role_loading: false,
            in_flight: false,
            settings_ok: true,
            configured: true,
        };
        assert!(send_allowed(base));
        assert!(retry_allowed(base));

        assert!(!send_allowed(ActionGate {
            has_draft: false,
            ..base
        }));
        assert!(retry_allowed(ActionGate {
            has_draft: false,
            ..base
        }));

        for gate in [
            ActionGate {
                sending: true,
                ..base
            },
            ActionGate {
                pending: true,
                ..base
            },
            ActionGate {
                role_loading: true,
                ..base
            },
            // A 在途、当前看 B：B 有草稿、未等待，但全局在途必须禁发/禁重试。
            ActionGate {
                in_flight: true,
                ..base
            },
            ActionGate {
                settings_ok: false,
                ..base
            },
            ActionGate {
                configured: false,
                ..base
            },
            ActionGate {
                clear_state: ClearState::Clearing,
                ..base
            },
            ActionGate {
                clear_state: ClearState::Incomplete,
                ..base
            },
            ActionGate {
                clear_state: ClearState::PendingVerification,
                ..base
            },
        ] {
            assert!(!send_allowed(gate), "{gate:?}");
            assert!(!retry_allowed(gate), "{gate:?}");
        }
    }

    #[test]
    fn send_start_clears_success_or_unstarted_notice_only_on_false_to_true() {
        assert!(clear_notices_on_send_start(false, true));
        assert!(!clear_notices_on_send_start(false, false));
        assert!(!clear_notices_on_send_start(true, true));
        assert!(!clear_notices_on_send_start(true, false));

        let mut state = UiState::new(2);
        state.success_notice = true;
        state.type_draft(2, "draft");
        state.start_send();
        assert!(!state.success_notice);
        assert!(!state.unstarted_notice);
        assert!(!state.can_send());

        state.finish_send();
        assert!(state.can_send());

        let mut state = UiState::new(2);
        state.unstarted_notice = true;
        state.type_draft(2, "draft");
        state.start_send();
        assert!(!state.unstarted_notice);
    }

    #[test]
    fn incomplete_state_reset_is_scoped_and_once_per_generation() {
        let scope = current_scope(2);
        assert!(should_reset_incomplete_state(
            ClearState::Incomplete,
            2,
            None,
            Some(&scope),
            2
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::Incomplete,
            2,
            Some(2),
            Some(&scope),
            2
        ));
        assert!(should_reset_incomplete_state(
            ClearState::Incomplete,
            3,
            Some(2),
            Some(&scope),
            2
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::Incomplete,
            2,
            None,
            Some(&scope),
            1
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::Ready,
            2,
            None,
            Some(&scope),
            2
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::Clearing,
            2,
            None,
            Some(&scope),
            2
        ));
        assert!(!should_reset_incomplete_state(
            ClearState::PendingVerification,
            2,
            None,
            Some(&scope),
            2
        ));
    }

    #[test]
    fn confirm_text_current_scope_explains_received_and_retained_copies() {
        let copy = clear_confirm_text(ClearScopeKind::Current, "小满");
        assert_eq!(copy.title, "清除小满的本机历史？");
        assert_eq!(copy.confirm_label, "清除小满的历史");
        assert_eq!(copy.paragraphs.len(), 4);
        assert!(
            copy.paragraphs[0].contains("小满的聊天、草稿、失败和未完成轮次、最近请求、角色记忆")
        );
        assert!(copy.paragraphs[0].contains("它从其他角色收到的转交副本"));
        assert!(copy.paragraphs[0].contains("无法恢复"));
        assert_eq!(
            copy.paragraphs[1],
            "其他角色已收到的、来自小满的记忆副本不会随这次清除消失；需要时请到对应角色清除。"
        );
        assert!(copy.paragraphs[2].contains("保留角色、设定、个人档案、模型配置与密钥"));
        assert!(copy.paragraphs[2].contains("其他角色的历史与记忆不变"));
        assert_eq!(copy.paragraphs[3], "已发送给外部服务的数据无法撤回。");
    }

    #[test]
    fn confirm_text_all_scope_clears_all_roles_and_copies() {
        let copy = clear_confirm_text(ClearScopeKind::All, "小满");
        assert_eq!(copy.title, "清除全部角色的本机历史？");
        assert_eq!(copy.confirm_label, "清除全部角色的历史");
        assert_eq!(copy.paragraphs.len(), 3);
        assert!(copy.paragraphs[0]
            .contains("所有角色的聊天、草稿、失败和未完成轮次、最近请求、角色记忆"));
        assert!(copy.paragraphs[0].contains("角色间转交的副本"));
        assert!(copy.paragraphs[0].contains("包括全部已收到的副本"));
        assert!(copy.paragraphs[0].contains("无法恢复"));
        assert!(copy.paragraphs[1].contains("保留角色、设定、个人档案、模型配置与密钥"));
        assert_eq!(copy.paragraphs[2], "已发送给外部服务的数据无法撤回。");
        assert!(!copy.title.contains("小满"));
        assert!(copy
            .paragraphs
            .iter()
            .all(|paragraph| !paragraph.contains("小满")));
    }

    #[test]
    fn confirm_text_handles_english_and_missing_role_names() {
        let english = clear_confirm_text(ClearScopeKind::Current, "Mina");
        assert_eq!(english.title, "清除Mina的本机历史？");
        assert_eq!(english.confirm_label, "清除Mina的历史");
        assert!(english.paragraphs[0].contains("Mina"));
        assert!(english.paragraphs[1].contains("来自Mina"));

        for blank in ["", "   "] {
            let fallback = clear_confirm_text(ClearScopeKind::Current, blank);
            assert_eq!(fallback.title, "清除当前角色的本机历史？");
            assert_eq!(fallback.confirm_label, "清除当前角色的历史");
            assert!(fallback.paragraphs[0].contains("当前角色的聊天"));
            assert!(fallback.paragraphs[1].contains("来自当前角色"));
        }
    }

    #[test]
    fn confirm_text_is_compact_and_never_includes_content_markers() {
        for (kind, name) in [
            (ClearScopeKind::Current, "小满"),
            (ClearScopeKind::Current, "Mina"),
            (ClearScopeKind::All, "小满"),
        ] {
            let copy = clear_confirm_text(kind, name);
            assert!(copy
                .paragraphs
                .iter()
                .all(|paragraph| paragraph.chars().count() <= 120));
            assert!(
                copy.paragraphs
                    .iter()
                    .map(|paragraph| paragraph.chars().count())
                    .sum::<usize>()
                    <= 300
            );
            assert!(copy.title.chars().count() <= 30);
            assert!(copy.confirm_label.chars().count() <= 20);
            let all_text = format!(
                "{}{}{}",
                copy.title,
                copy.paragraphs.join(""),
                copy.confirm_label
            );
            for forbidden in [
                "role_ref",
                "batch_id",
                "source.refs",
                "标题：",
                "正文：",
                "私密正文标记",
            ] {
                assert!(!all_text.contains(forbidden), "copy leaked {forbidden}");
            }
        }
    }
}

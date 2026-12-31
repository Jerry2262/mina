//! 产品宿主界面：对话根页面、角色切换、更多菜单与系统返回处理。
//! 对话规则在 `chat`；这里只负责页面深度、入口菜单、焦点与返回优先级。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use dioxus::prelude::*;

use crate::chat::clear_ui::{
    clear_notices_on_send_start, clear_success_text, reset_targets_for_outcome,
};
use crate::chat::{
    request_clear, request_recheck_clear, request_recheck_roles, request_retry_clear,
    request_switch_role, Avatar, ChatPage, ChatSnapshot, ClearBlockReason, ClearOutcome,
    ClearResult, ClearScope, ClearScopeKind, ClearState, MemoryPage, ProfilePage,
    RecentRequestsPage, RecheckRolesOutcome, RoleSummary, SettingsPage, SettingsState,
    SwitchOutcome, SwitchRejection,
};
use crate::platform;

const STYLE_CSS: &str = include_str!("style.css");

/// 系统返回是否由 Rust UI 消费；为 false 时交 Android 把任务移到后台。
/// 菜单/角色列表打开、清除确认流程打开或处于设置页/最近请求页时为 true；
/// 根对话页且无浮层时为 false。
static BACK_CONSUMED: AtomicBool = AtomicBool::new(false);
/// 设置/个人档案保存中：系统返回仍被消费，但不投递返回事件，避免保存失败后误离开页面。
static SETTINGS_SAVING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Chat,
    Settings,
    Profile,
    Memory,
    RecentRequests,
}

/// 从设置页/新建页返回对话时的焦点目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusOnReturn {
    More,
    RoleButton,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearPanelView {
    Clearing,
    Incomplete,
    PendingVerification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClearStep {
    Scope,
    Confirm,
}

#[derive(Clone, Copy)]
struct ClearUiSignals {
    snapshot: Signal<ChatSnapshot>,
    sending: Signal<bool>,
    menu_open: Signal<bool>,
    clear_pending: Signal<bool>,
    clear_pending_generation: Signal<Option<u64>>,
    clear_unstarted_notice: Signal<bool>,
    clear_success_notice: Signal<bool>,
    clear_success_scope: Signal<Option<ClearScope>>,
    clear_action_busy: Signal<bool>,
    focus_more_pending: Signal<bool>,
    chat_epoch: Signal<u64>,
    drafts: Signal<HashMap<u64, String>>,
    role_notice: Signal<Option<String>>,
}

fn focus_element(data: Rc<MountedData>) {
    spawn(async move {
        let _ = data.set_focus(true).await;
    });
}

fn focus_more_button(more_ref: Signal<Option<Rc<MountedData>>>) {
    if let Some(more) = more_ref() {
        focus_element(more);
    }
}

fn close_menu_to_more(
    mut menu_open: Signal<bool>,
    page: Signal<Page>,
    mut focus_more_pending: Signal<bool>,
) {
    menu_open.set(false);
    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
    focus_more_pending.set(true);
}

fn close_role_list_to_button(
    mut role_list_open: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
) {
    role_list_open.set(false);
    focus_role_pending.set(true);
    BACK_CONSUMED.store(false, Ordering::SeqCst);
}

fn return_to_chat(
    mut page: Signal<Page>,
    mut focus_more_pending: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
    mut recent_layer_open: Signal<bool>,
    mut recent_memory_detail_open: Signal<bool>,
    mut settings_creating: Signal<bool>,
    mut settings_saving: Signal<bool>,
    mut profile_saving: Signal<bool>,
    mut role_notice: Signal<Option<String>>,
    return_focus: FocusOnReturn,
) {
    page.set(Page::Chat);
    BACK_CONSUMED.store(false, Ordering::SeqCst);
    SETTINGS_SAVING.store(false, Ordering::SeqCst);
    settings_saving.set(false);
    profile_saving.set(false);
    recent_layer_open.set(false);
    recent_memory_detail_open.set(false);
    settings_creating.set(false);
    role_notice.set(None);
    focus_more_pending.set(false);
    focus_role_pending.set(false);
    match return_focus {
        FocusOnReturn::More => focus_more_pending.set(true),
        FocusOnReturn::RoleButton => focus_role_pending.set(true),
    }
}

fn open_settings_page(
    mut page: Signal<Page>,
    mut menu_open: Signal<bool>,
    mut role_list_open: Signal<bool>,
    mut settings_creating: Signal<bool>,
    mut settings_return_focus: Signal<FocusOnReturn>,
    mut settings_saving: Signal<bool>,
    mut clear_unstarted_notice: Signal<bool>,
    mut clear_success_notice: Signal<bool>,
    mut clear_success_scope: Signal<Option<ClearScope>>,
    mut role_notice: Signal<Option<String>>,
    mut focus_more_pending: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
    creating: bool,
    return_focus: FocusOnReturn,
) {
    menu_open.set(false);
    role_list_open.set(false);
    clear_unstarted_notice.set(false);
    clear_success_notice.set(false);
    clear_success_scope.set(None);
    role_notice.set(None);
    focus_more_pending.set(false);
    focus_role_pending.set(false);
    settings_saving.set(false);
    SETTINGS_SAVING.store(false, Ordering::SeqCst);
    settings_creating.set(creating);
    settings_return_focus.set(return_focus);
    page.set(Page::Settings);
    BACK_CONSUMED.store(true, Ordering::SeqCst);
}

fn open_profile_page(
    mut page: Signal<Page>,
    mut menu_open: Signal<bool>,
    mut role_list_open: Signal<bool>,
    mut profile_saving: Signal<bool>,
    mut clear_unstarted_notice: Signal<bool>,
    mut clear_success_notice: Signal<bool>,
    mut clear_success_scope: Signal<Option<ClearScope>>,
    mut role_notice: Signal<Option<String>>,
    mut focus_more_pending: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
) {
    menu_open.set(false);
    role_list_open.set(false);
    clear_unstarted_notice.set(false);
    clear_success_notice.set(false);
    clear_success_scope.set(None);
    role_notice.set(None);
    focus_more_pending.set(false);
    focus_role_pending.set(false);
    profile_saving.set(false);
    SETTINGS_SAVING.store(false, Ordering::SeqCst);
    page.set(Page::Profile);
    BACK_CONSUMED.store(true, Ordering::SeqCst);
}

fn open_memory_page(
    mut page: Signal<Page>,
    mut menu_open: Signal<bool>,
    mut role_list_open: Signal<bool>,
    mut clear_unstarted_notice: Signal<bool>,
    mut clear_success_notice: Signal<bool>,
    mut clear_success_scope: Signal<Option<ClearScope>>,
    mut role_notice: Signal<Option<String>>,
    mut focus_more_pending: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
) {
    menu_open.set(false);
    role_list_open.set(false);
    clear_unstarted_notice.set(false);
    clear_success_notice.set(false);
    clear_success_scope.set(None);
    role_notice.set(None);
    focus_more_pending.set(false);
    focus_role_pending.set(false);
    page.set(Page::Memory);
    BACK_CONSUMED.store(true, Ordering::SeqCst);
}

fn organizing_prompt(snapshot: &ChatSnapshot) -> Option<String> {
    snapshot.organizing_role_id.map(|id| {
        let name = snapshot
            .settings
            .role(id)
            .map(|role| role.name.clone())
            .unwrap_or_else(|| "其他角色".to_string());
        format!("正在整理{name}的记忆，结束后可发送")
    })
}

fn role_button_enabled(snapshot: &ChatSnapshot) -> bool {
    !snapshot.loading
        && !snapshot.role_loading
        && !snapshot.clear_locks_chat()
        && matches!(
            snapshot.settings,
            SettingsState::Ok(_) | SettingsState::Missing(_)
        )
}

fn start_switch_role(
    target: u64,
    snapshot: Signal<ChatSnapshot>,
    mut role_list_open: Signal<bool>,
    mut menu_open: Signal<bool>,
    mut focus_more_pending: Signal<bool>,
    mut focus_role_pending: Signal<bool>,
    mut clear_unstarted_notice: Signal<bool>,
    mut clear_success_notice: Signal<bool>,
    mut clear_success_scope: Signal<Option<ClearScope>>,
    mut role_notice: Signal<Option<String>>,
    mut switch_epoch: Signal<u64>,
) {
    let (enabled, current_role, timeline_generation, clear_generation) = {
        let snap = snapshot.peek();
        (
            role_button_enabled(&snap),
            snap.selected_role_id,
            snap.timeline_generation,
            snap.clear_generation,
        )
    };
    if !enabled {
        return;
    }
    if target == current_role {
        role_list_open.set(false);
        focus_role_pending.set(true);
        BACK_CONSUMED.store(false, Ordering::SeqCst);
        return;
    }

    role_list_open.set(false);
    menu_open.set(false);
    clear_unstarted_notice.set(false);
    clear_success_notice.set(false);
    clear_success_scope.set(None);
    role_notice.set(None);
    focus_more_pending.set(false);
    focus_role_pending.set(true);
    BACK_CONSUMED.store(false, Ordering::SeqCst);
    switch_epoch.set(switch_epoch() + 1);
    let epoch = switch_epoch();
    spawn(async move {
        let outcome = request_switch_role(target, timeline_generation, clear_generation).await;
        if switch_epoch() != epoch {
            return;
        }
        match outcome {
            Ok(SwitchOutcome::Switched { .. }) | Ok(SwitchOutcome::Unchanged) => {}
            Ok(SwitchOutcome::Rejected(reason)) => match reason {
                SwitchRejection::RolesUnavailable | SwitchRejection::ClearInProgress => {}
                _ => {
                    role_notice.set(Some("切换角色失败，请重试".to_string()));
                }
            },
            Err(_) => {
                role_notice.set(Some("切换角色失败，请重试".to_string()));
            }
        }
    });
}

fn clear_panel_view(snapshot: &ChatSnapshot, pending: bool) -> Option<ClearPanelView> {
    match &snapshot.clear_state {
        ClearState::Incomplete => Some(ClearPanelView::Incomplete),
        ClearState::PendingVerification => Some(ClearPanelView::PendingVerification),
        ClearState::Clearing => Some(ClearPanelView::Clearing),
        ClearState::Ready if pending => Some(ClearPanelView::Clearing),
        ClearState::Ready => None,
    }
}

fn clear_lock_reason_text(snapshot: &ChatSnapshot) -> &'static str {
    match &snapshot.clear_state {
        ClearState::Clearing => "正在清除本机历史…",
        ClearState::Incomplete => "清除未完成，可能仍有本机数据。请检查存储空间后重试。",
        ClearState::PendingVerification => "暂时无法确认本机历史状态",
        ClearState::Ready => "",
    }
}

fn settings_exception_reason(snapshot: &ChatSnapshot) -> &'static str {
    if snapshot.settings.requires_recheck() {
        "无法确认角色与设置，请先重新检查"
    } else if snapshot.settings.is_newer() {
        "设置来自更新版本，请先更新应用"
    } else {
        ""
    }
}

fn clear_scope_reason_text(
    reason: Option<ClearBlockReason>,
    all: bool,
    snapshot: &ChatSnapshot,
) -> String {
    match reason {
        Some(ClearBlockReason::Loading) => "正在读取本机对话与配置".to_string(),
        Some(ClearBlockReason::UnsupportedVersion) => {
            if all {
                "部分角色的本机对话来自更新版本，请先更新应用".to_string()
            } else {
                "本机对话来自更新版本，请先更新应用".to_string()
            }
        }
        Some(ClearBlockReason::Storage) => {
            if all {
                "无法读取部分角色的本机对话，请检查存储后重启".to_string()
            } else {
                "无法读取本机对话，请检查存储后重启".to_string()
            }
        }
        Some(ClearBlockReason::InProgress) => clear_lock_reason_text(snapshot).to_string(),
        None => String::new(),
    }
}

/// 清除菜单项在 Ready 且非 loading/role_loading、settings Ok/Missing 时可用（即使范围被阻止）；
/// 第一层选择框负责禁用被阻止范围并说明原因。锁定/loading/异常/Newer 时菜单禁用并给出原因。
fn clear_menu_state(snapshot: &ChatSnapshot, clear_pending: bool) -> (bool, String) {
    if snapshot.clear_locks_chat() || clear_pending {
        let reason = if snapshot.clear_state == ClearState::Ready {
            "正在清除本机历史…".to_string()
        } else {
            clear_lock_reason_text(snapshot).to_string()
        };
        return (false, reason);
    }
    if snapshot.loading {
        return (false, "正在读取本机对话与配置".to_string());
    }
    if snapshot.role_loading {
        return (false, "正在读取对话…".to_string());
    }
    match &snapshot.settings {
        SettingsState::Ok(_) | SettingsState::Missing(_) => (true, String::new()),
        SettingsState::Unreadable => (false, "无法确认角色与设置，请先重新检查".to_string()),
        SettingsState::Newer => (false, "设置来自更新版本，请先更新应用".to_string()),
    }
}

fn apply_clear_outcome(outcome: ClearOutcome, is_start: bool, mut ui: ClearUiSignals) {
    let generation = outcome.clear_generation;
    let current_generation = ui.snapshot.peek().clear_generation;
    if generation < current_generation {
        ui.clear_pending.set(false);
        ui.clear_pending_generation.set(None);
        ui.clear_action_busy.set(false);
        return;
    }

    let result = outcome.result;
    let scope = outcome.scope.clone();
    let targets = reset_targets_for_outcome(result, scope.as_ref());
    if !targets.is_empty() {
        let current_role = ui.snapshot.peek().selected_role_id;
        {
            let mut drafts = ui.drafts.write();
            for role in &targets {
                drafts.remove(role);
            }
        }
        if targets.contains(&current_role) {
            ui.sending.set(false);
            ui.chat_epoch.set((ui.chat_epoch)() + 1);
        }
    }
    match result {
        ClearResult::Cleared => {
            ui.clear_unstarted_notice.set(false);
            ui.clear_success_notice.set(true);
            ui.clear_success_scope.set(scope.clone());
            ui.role_notice.set(None);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::NotStarted => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(true);
            ui.clear_success_scope.set(None);
            ui.role_notice.set(None);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Restored => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.clear_success_scope.set(None);
            ui.role_notice.set(None);
            ui.focus_more_pending.set(true);
            if (ui.menu_open)() {
                ui.menu_open.set(false);
            }
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Incomplete => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.clear_success_scope.set(None);
            ui.role_notice.set(None);
            ui.focus_more_pending.set(false);
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::PendingVerification => {
            ui.clear_success_notice.set(false);
            ui.clear_unstarted_notice.set(false);
            ui.clear_success_scope.set(None);
            ui.role_notice.set(None);
            ui.focus_more_pending.set(false);
            ui.clear_pending_generation.set(Some(generation));
        }
        ClearResult::Stale => {
            ui.clear_pending.set(false);
            ui.clear_pending_generation.set(None);
        }
        ClearResult::Blocked => {
            ui.clear_pending.set(false);
            ui.clear_pending_generation.set(None);
            if is_start {
                let state_ready = {
                    let snap = ui.snapshot.peek();
                    snap.clear_state == ClearState::Ready
                };
                if state_ready {
                    ui.clear_success_notice.set(false);
                    ui.clear_success_scope.set(None);
                    ui.clear_unstarted_notice.set(true);
                    ui.focus_more_pending.set(true);
                    if (ui.menu_open)() {
                        ui.menu_open.set(false);
                    }
                }
            }
        }
    }
    ui.clear_action_busy.set(false);
}

fn start_retry_clear(mut ui: ClearUiSignals) {
    if (ui.clear_action_busy)() {
        return;
    }
    let (role_id, timeline_generation, clear_generation) = {
        let snap = ui.snapshot.peek();
        (
            snap.selected_role_id,
            snap.timeline_generation,
            snap.clear_generation,
        )
    };
    ui.clear_action_busy.set(true);
    ui.focus_more_pending.set(false);
    ui.clear_pending_generation.set(None);
    ui.clear_pending.set(true);
    spawn(async move {
        match request_retry_clear(role_id, timeline_generation, clear_generation).await {
            Ok(outcome) => apply_clear_outcome(outcome, false, ui),
            Err(_) => {
                ui.clear_pending.set(false);
                ui.clear_pending_generation.set(None);
                ui.clear_action_busy.set(false);
            }
        }
    });
}

fn start_recheck_clear(mut ui: ClearUiSignals) {
    if (ui.clear_action_busy)() {
        return;
    }
    let (role_id, timeline_generation, clear_generation) = {
        let snap = ui.snapshot.peek();
        (
            snap.selected_role_id,
            snap.timeline_generation,
            snap.clear_generation,
        )
    };
    ui.clear_action_busy.set(true);
    ui.focus_more_pending.set(false);
    ui.clear_pending_generation.set(None);
    ui.clear_pending.set(true);
    spawn(async move {
        match request_recheck_clear(role_id, timeline_generation, clear_generation).await {
            Ok(outcome) => apply_clear_outcome(outcome, false, ui),
            Err(_) => {
                ui.clear_pending.set(false);
                ui.clear_pending_generation.set(None);
                ui.clear_action_busy.set(false);
            }
        }
    });
}

fn more_icon() -> Element {
    rsx! {
        svg {
            class: "icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            "aria-hidden": "true",
            circle { cx: "12", cy: "6", r: "1.6", fill: "currentColor" }
            circle { cx: "12", cy: "12", r: "1.6", fill: "currentColor" }
            circle { cx: "12", cy: "18", r: "1.6", fill: "currentColor" }
        }
    }
}

fn avatar_icon(avatar: Avatar) -> Element {
    match avatar {
        Avatar::Sun => rsx! {
            svg {
                class: "icon role-avatar-icon",
                view_box: "0 0 24 24",
                width: "24",
                height: "24",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2",
                stroke_linecap: "round",
                stroke_linejoin: "round",
                "aria-hidden": "true",
                circle { cx: "12", cy: "12", r: "4" }
                path { d: "M12 2v2 M12 20v2 M2 12h2 M20 12h2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M19.1 4.9l-1.4 1.4 M6.3 17.7l-1.4 1.4" }
            }
        },
        Avatar::Moon => rsx! {
            svg {
                class: "icon role-avatar-icon",
                view_box: "0 0 24 24",
                width: "24",
                height: "24",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2",
                stroke_linecap: "round",
                stroke_linejoin: "round",
                "aria-hidden": "true",
                path { d: "M20 14.5A8.5 8.5 0 1 1 9.5 4 7 7 0 0 0 20 14.5Z" }
            }
        },
        Avatar::Leaf => rsx! {
            svg {
                class: "icon role-avatar-icon",
                view_box: "0 0 24 24",
                width: "24",
                height: "24",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2",
                stroke_linecap: "round",
                stroke_linejoin: "round",
                "aria-hidden": "true",
                path { d: "M5 19c0-8 5-13 14-13 0 9-5 14-13 14" }
                path { d: "M5 19c3-5 6-8 10-10" }
            }
        },
        Avatar::Star => rsx! {
            svg {
                class: "icon role-avatar-icon",
                view_box: "0 0 24 24",
                width: "24",
                height: "24",
                fill: "none",
                stroke: "currentColor",
                stroke_width: "2",
                stroke_linecap: "round",
                stroke_linejoin: "round",
                "aria-hidden": "true",
                path { d: "M12 3l2.6 5.6 6.1.7-4.5 4.2 1.2 6-5.4-3-5.4 3 1.2-6L3.3 9.3l6.1-.7L12 3Z" }
            }
        },
    }
}

fn check_icon() -> Element {
    rsx! {
        svg {
            class: "icon role-check-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M5 12.5l4.2 4.2L19 7" }
        }
    }
}

fn role_chevron() -> Element {
    rsx! {
        svg {
            class: "icon role-chevron-icon",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            path { d: "M6 9l6 6 6-6" }
        }
    }
}

/// 清除本机历史：第一层选择范围，继续后第二层确认。每次打开默认仅当前角色。
#[component]
fn ClearFlowDialog(
    current_name: String,
    role_count: usize,
    current_reason: String,
    all_reason: String,
    on_cancel: EventHandler<()>,
    on_confirm: EventHandler<ClearScopeKind>,
) -> Element {
    let mut step = use_signal(|| ClearStep::Scope);
    let mut selected = use_signal(|| ClearScopeKind::Current);
    let mut cancel_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut confirm_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let cancel = on_cancel;
    let confirm = on_confirm;
    let all_available = role_count > 1;
    let selected_kind = selected();
    let current_blocked = !current_reason.is_empty();
    let all_blocked = !all_available || !all_reason.is_empty();
    let selected_blocked = match selected_kind {
        ClearScopeKind::Current => current_blocked,
        ClearScopeKind::All => all_blocked,
    };
    let current_selected = selected_kind == ClearScopeKind::Current;
    let all_selected = selected_kind == ClearScopeKind::All;
    let current_checked = if current_selected { "true" } else { "false" };
    let all_checked = if all_selected { "true" } else { "false" };
    let current_class = if current_selected {
        "clear-scope-option clear-scope-option-selected"
    } else {
        "clear-scope-option"
    };
    let all_class = if all_selected {
        "clear-scope-option clear-scope-option-selected"
    } else {
        "clear-scope-option"
    };
    let current_describedby = if current_blocked {
        "clear-current-reason"
    } else {
        ""
    };
    let all_describedby = if all_available && !all_reason.is_empty() {
        "clear-all-reason"
    } else {
        ""
    };
    let continue_disabled = selected_blocked;

    let is_all = selected_kind == ClearScopeKind::All;
    let confirm_title = if is_all {
        "清除全部角色的本机历史？".to_string()
    } else {
        format!("清除{current_name}的本机历史？")
    };
    let confirm_label = if is_all {
        "清除全部角色的历史".to_string()
    } else {
        format!("清除{current_name}的历史")
    };
    let selected_reason = if is_all {
        all_reason.clone()
    } else {
        current_reason.clone()
    };
    let confirm_disabled = selected_blocked;
    let confirm_disabled_attr = if confirm_disabled { "true" } else { "false" };

    let scope_step = rsx! {
        h2 { id: "clear-flow-title", class: "clear-dialog-title", "清除本机历史" }
        div { id: "clear-flow-desc", class: "clear-dialog-body",
            div {
                class: "clear-scope-group",
                role: "radiogroup",
                aria_label: "清除范围",
                button {
                    class: "{current_class}",
                    r#type: "button",
                    role: "radio",
                    aria_checked: "{current_checked}",
                    aria_describedby: "{current_describedby}",
                    disabled: current_blocked,
                    aria_disabled: if current_blocked { "true" } else { "false" },
                    onclick: move |_| {
                        if !current_blocked {
                            selected.set(ClearScopeKind::Current);
                        }
                    },
                    span { class: "clear-scope-mark", aria_hidden: "true" }
                    span { class: "clear-scope-label", "仅当前角色：{current_name}" }
                }
                if current_blocked {
                    div { id: "clear-current-reason", class: "clear-scope-reason", "{current_reason}" }
                }
                if all_available {
                    button {
                        class: "{all_class}",
                        r#type: "button",
                        role: "radio",
                        aria_checked: "{all_checked}",
                        aria_describedby: "{all_describedby}",
                        disabled: all_blocked,
                        aria_disabled: if all_blocked { "true" } else { "false" },
                        onclick: move |_| {
                            if !all_blocked {
                                selected.set(ClearScopeKind::All);
                            }
                        },
                        span { class: "clear-scope-mark", aria_hidden: "true" }
                        span { class: "clear-scope-label", "全部角色（{role_count} 个）" }
                    }
                    if !all_reason.is_empty() {
                        div { id: "clear-all-reason", class: "clear-scope-reason", "{all_reason}" }
                    }
                    div { class: "clear-scope-hint", "另选全部并点「继续」后" }
                }
            }
        }
        div { class: "clear-dialog-actions",
            button {
                class: "secondary-button clear-dialog-cancel",
                r#type: "button",
                onmounted: move |event| {
                    let data = event.data();
                    cancel_ref.set(Some(data.clone()));
                    focus_element(data);
                },
                onclick: move |_| cancel.call(()),
                "取消"
            }
            button {
                class: "primary-button clear-dialog-continue",
                r#type: "button",
                disabled: continue_disabled,
                onclick: move |_| {
                    if !continue_disabled {
                        step.set(ClearStep::Confirm);
                    }
                },
                "继续"
            }
        }
    };

    let confirm_step = rsx! {
        h2 { id: "clear-flow-title", class: "clear-dialog-title", "{confirm_title}" }
        div { id: "clear-flow-desc", class: "clear-dialog-body",
            if is_all {
                p { "将删除所有角色的聊天、草稿、失败和未完成轮次、最近请求及全部历史衍生数据，无法恢复。" }
                p { "保留角色、设定、个人档案、模型配置与密钥。" }
                p { "已发送给外部服务的数据无法撤回。" }
            } else {
                p { "将删除{current_name}的聊天、草稿、失败和未完成轮次、最近请求及相关副本，无法恢复。" }
                p { "保留角色、设定、个人档案、模型配置与密钥。其他角色的历史不变。" }
                p { "已发送给外部服务的数据无法撤回。" }
            }
            if !selected_reason.is_empty() {
                div { class: "clear-scope-reason", role: "alert", "{selected_reason}" }
            }
        }
        div { class: "clear-dialog-actions",
            button {
                class: "secondary-button clear-dialog-cancel",
                r#type: "button",
                onmounted: move |event| {
                    let data = event.data();
                    cancel_ref.set(Some(data.clone()));
                    focus_element(data);
                },
                onkeydown: move |event| {
                    if event.key() == Key::Tab {
                        event.prevent_default();
                        if !confirm_disabled {
                            if let Some(confirm_button) = confirm_ref() {
                                focus_element(confirm_button);
                            }
                        } else if let Some(cancel_button) = cancel_ref() {
                            focus_element(cancel_button);
                        }
                    }
                },
                onclick: move |_| cancel.call(()),
                "取消"
            }
            button {
                class: "primary-button clear-dialog-confirm",
                r#type: "button",
                disabled: confirm_disabled,
                aria_disabled: "{confirm_disabled_attr}",
                onmounted: move |event| confirm_ref.set(Some(event.data())),
                onkeydown: move |event| {
                    if event.key() == Key::Tab {
                        event.prevent_default();
                        if let Some(cancel_button) = cancel_ref() {
                            focus_element(cancel_button);
                        }
                    }
                },
                onclick: move |_| {
                    if !confirm_disabled {
                        confirm.call(selected_kind);
                    }
                },
                "{confirm_label}"
            }
        }
    };

    rsx! {
        div { class: "clear-dialog-overlay",
            div {
                class: "clear-dialog-backdrop",
                aria_hidden: "true",
                onclick: move |_| cancel.call(()),
            }
            div {
                class: "clear-dialog clear-flow-dialog",
                role: "dialog",
                aria_modal: "true",
                aria_labelledby: "clear-flow-title",
                aria_describedby: "clear-flow-desc",
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.prevent_default();
                        cancel.call(());
                    }
                },
                if step() == ClearStep::Scope {
                    {scope_step}
                } else {
                    {confirm_step}
                }
            }
        }
    }
}

#[component]
fn SettingsUnavailablePage(
    unreadable: bool,
    rechecking: bool,
    error: Option<String>,
    on_recheck: EventHandler<()>,
) -> Element {
    let recheck = on_recheck;
    let heading = if unreadable {
        "无法确认角色与设置，请重新检查"
    } else {
        "本机设置来自更新版本"
    };
    let helper = if unreadable {
        "本机数据仍保留；重新检查前不会展示或改动角色与对话。"
    } else {
        "请先更新应用；当前版本不会读取或改动本机数据。"
    };
    rsx! {
        div { class: "settings-unavailable-panel", role: "alert",
            div { class: "settings-unavailable-inner",
                h2 {
                    class: "settings-unavailable-title",
                    "tabindex": "-1",
                    onmounted: move |event| focus_element(event.data()),
                    "{heading}"
                }
                p { class: "settings-unavailable-helper", "{helper}" }
                if let Some(error) = error {
                    div {
                        class: "settings-unavailable-error",
                        role: "alert",
                        aria_live: "assertive",
                        "{error}"
                    }
                }
                if unreadable {
                    button {
                        class: "primary-button settings-unavailable-action",
                        r#type: "button",
                        disabled: rechecking,
                        onclick: move |_| recheck.call(()),
                        if rechecking {
                            "正在重新检查…"
                        } else {
                            "重新检查"
                        }
                    }
                }
            }
        }
    }
}

pub fn app() -> Element {
    let mut page = use_signal(|| Page::Chat);
    let mut menu_open = use_signal(|| false);
    let mut role_list_open = use_signal(|| false);
    let mut clear_dialog_open = use_signal(|| false);
    let mut recent_layer_open = use_signal(|| false);
    let mut recent_memory_detail_open = use_signal(|| false);
    let mut settings_saving = use_signal(|| false);
    let mut profile_saving = use_signal(|| false);
    let mut settings_creating = use_signal(|| false);
    let settings_return_focus = use_signal(|| FocusOnReturn::More);
    let sending = use_signal(|| false);
    let chat_snapshot = use_signal(ChatSnapshot::loading);
    let mut more_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut role_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut focus_more_pending = use_signal(|| false);
    let mut focus_role_pending = use_signal(|| false);
    let mut clear_pending = use_signal(|| false);
    let mut clear_pending_generation = use_signal(|| Option::<u64>::None);
    let mut clear_unstarted_notice = use_signal(|| false);
    let mut clear_success_notice = use_signal(|| false);
    let mut clear_success_scope = use_signal(|| Option::<ClearScope>::None);
    let clear_action_busy = use_signal(|| false);
    let chat_epoch = use_signal(|| 0u64);
    let drafts = use_signal(HashMap::<u64, String>::new);
    let mut role_notice = use_signal(|| Option::<String>::None);
    let mut back_request = use_signal(|| 0u64);
    let mut role_rechecking = use_signal(|| false);
    let mut recheck_error = use_signal(|| Option::<String>::None);
    let switch_epoch = use_signal(|| 0u64);
    let clear_ui = ClearUiSignals {
        snapshot: chat_snapshot,
        sending,
        menu_open,
        clear_pending,
        clear_pending_generation,
        clear_unstarted_notice,
        clear_success_notice,
        clear_success_scope,
        clear_action_busy,
        focus_more_pending,
        chat_epoch,
        drafts,
        role_notice,
    };

    // 系统返回键在 Java 主线程触发，UI 状态只在 Dioxus 任务线程修改：
    // 用 channel 传一个「返回」消息，通过 Option::take 把接收端移入异步任务（只移动一次）。
    let back_rx_holder = use_hook(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        platform::set_back_handler(move || {
            if BACK_CONSUMED.load(Ordering::SeqCst) {
                if !SETTINGS_SAVING.load(Ordering::SeqCst) {
                    let _ = tx.send(());
                }
                true
            } else {
                false
            }
        });
        Rc::new(RefCell::new(Some(rx)))
    });

    use_future(move || {
        let receiver = back_rx_holder.borrow_mut().take();
        async move {
            let Some(mut rx) = receiver else {
                return;
            };
            while rx.recv().await.is_some() {
                if clear_dialog_open() {
                    clear_dialog_open.set(false);
                    focus_more_pending.set(true);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                } else if role_list_open() {
                    close_role_list_to_button(role_list_open, focus_role_pending);
                } else if menu_open() {
                    close_menu_to_more(menu_open, page, focus_more_pending);
                } else if page() == Page::Settings && !settings_saving() {
                    // 设置保存中忽略返回；其余交给设置页按未提交更改/保存中规则处理。
                    back_request.set(back_request() + 1);
                } else if page() == Page::Profile && !profile_saving() {
                    // 个人档案保存中忽略返回；其余交给页面按无未保存确认/读取中可离开规则处理。
                    back_request.set(back_request() + 1);
                } else if page() == Page::Memory {
                    // 记忆页内部步骤/保存/整理/返回由页面处理（app 不做保存静态锁）。
                    back_request.set(back_request() + 1);
                } else if page() == Page::RecentRequests {
                    if recent_memory_detail_open() {
                        recent_memory_detail_open.set(false);
                    } else if recent_layer_open() {
                        recent_layer_open.set(false);
                    } else {
                        return_to_chat(
                            page,
                            focus_more_pending,
                            focus_role_pending,
                            recent_layer_open,
                            recent_memory_detail_open,
                            settings_creating,
                            settings_saving,
                            profile_saving,
                            role_notice,
                            FocusOnReturn::More,
                        );
                    }
                }
            }
        }
    });

    use_effect(move || {
        BACK_CONSUMED.store(
            page() != Page::Chat || menu_open() || role_list_open() || clear_dialog_open(),
            Ordering::SeqCst,
        );
    });

    use_effect(move || {
        if page() == Page::Chat
            && focus_more_pending()
            && !menu_open()
            && !role_list_open()
            && !clear_dialog_open()
        {
            let snap = chat_snapshot();
            if clear_panel_view(&snap, clear_pending()).is_none() {
                focus_more_pending.set(false);
                focus_more_button(more_ref);
            }
        }
    });

    use_effect(move || {
        let snap = chat_snapshot();
        let settings_exception = snap.settings.requires_recheck() || snap.settings.is_newer();
        let clear_panel_active = clear_panel_view(&snap, clear_pending()).is_some();
        if page() == Page::Chat
            && focus_role_pending()
            && !menu_open()
            && !role_list_open()
            && !clear_dialog_open()
            && !snap.loading
            && !snap.role_loading
            && !snap.clear_locks_chat()
            && !clear_panel_active
            && !settings_exception
        {
            if let Some(role_button) = role_ref() {
                focus_role_pending.set(false);
                focus_element(role_button);
            }
        }
    });

    // 清除后首次发送/重试开始时收起成功/未开始提示与角色失败提示，避免遮住新消息。
    let previous_sending = use_hook(|| Rc::new(RefCell::new(*sending.peek())));
    use_effect(move || {
        let current = sending();
        let previous = *previous_sending.borrow();
        *previous_sending.borrow_mut() = current;
        if clear_notices_on_send_start(previous, current) {
            clear_unstarted_notice.set(false);
            clear_success_notice.set(false);
            clear_success_scope.set(None);
            role_notice.set(None);
        }
    });

    // 确认后本地立即遮蔽；待快照代次/清除状态追上结果后结束 pending。
    use_effect(move || {
        let snap = chat_snapshot();
        let pending = clear_pending();
        let expected = clear_pending_generation();
        if pending && expected.is_some_and(|generation| snap.clear_generation >= generation) {
            clear_pending.set(false);
            clear_pending_generation.set(None);
        } else if !pending && expected.is_some() {
            clear_pending_generation.set(None);
        }
    });

    // 设置异常时关闭角色列表并退出设置/个人档案/角色记忆/最近请求页，由异常页接管；不中止在途请求。
    let previous_settings_exception = use_hook(|| Rc::new(Cell::new(false)));
    use_effect(move || {
        let snap = chat_snapshot();
        let exception = snap.settings.requires_recheck() || snap.settings.is_newer();
        let was_exception = previous_settings_exception.get();
        previous_settings_exception.set(exception);
        if exception {
            if !was_exception {
                recheck_error.set(None);
                focus_more_pending.set(false);
                focus_role_pending.set(false);
                if menu_open() {
                    menu_open.set(false);
                }
            }
            if role_list_open() {
                role_list_open.set(false);
            }
            role_notice.set(None);
            if page() == Page::Settings
                || page() == Page::Profile
                || page() == Page::Memory
                || page() == Page::RecentRequests
            {
                page.set(Page::Chat);
                recent_layer_open.set(false);
                recent_memory_detail_open.set(false);
                settings_creating.set(false);
                settings_saving.set(false);
                profile_saving.set(false);
                SETTINGS_SAVING.store(false, Ordering::SeqCst);
                focus_more_pending.set(false);
                focus_role_pending.set(false);
            }
        } else if was_exception
            && page() == Page::Chat
            && clear_panel_view(&snap, clear_pending()).is_none()
        {
            recheck_error.set(None);
            focus_role_pending.set(true);
        }
    });

    // 角色记忆页遇到清除锁定（正常入口不可达，防外部状态变化）时退出到对话以显示清除面板。
    use_effect(move || {
        let snap = chat_snapshot();
        if page() == Page::Memory && (snap.clear_locks_chat() || clear_pending()) {
            page.set(Page::Chat);
            focus_more_pending.set(false);
            focus_role_pending.set(false);
        }
    });

    let previous_clear_panel = use_hook(|| Rc::new(RefCell::new(None::<ClearPanelView>)));
    use_effect(move || {
        let snap = chat_snapshot();
        let pending = clear_pending();
        let view = clear_panel_view(&snap, pending);
        let previous = *previous_clear_panel.borrow();
        if previous.is_some() && view.is_none() {
            focus_more_pending.set(true);
        }
        *previous_clear_panel.borrow_mut() = view;
    });

    let snap = chat_snapshot();
    let settings_exception = snap.settings.requires_recheck() || snap.settings.is_newer();
    let settings_unreadable = snap.settings.requires_recheck();
    let settings_exception_text = settings_exception_reason(&snap);
    let organizing_prompt_text = organizing_prompt(&snap);
    let clear_locks_chat = snap.clear_locks_chat();
    let clear_in_progress = clear_locks_chat || clear_pending();
    let dialog_open = clear_dialog_open();
    let clear_view = clear_panel_view(&snap, clear_pending());
    let clear_panel_active = clear_view.is_some();
    let settings_enabled = snap.settings_enabled()
        && snap.organizing_role_id.is_none()
        && !sending()
        && !clear_in_progress;
    let memory_enabled =
        !snap.loading && !snap.role_loading && !clear_in_progress && !settings_exception;
    let recent_enabled = !clear_in_progress && !settings_exception;
    let (clear_enabled, clear_reason) = clear_menu_state(&snap, clear_pending());
    let clear_lock_reason = if clear_locks_chat {
        clear_lock_reason_text(&snap)
    } else if clear_pending() {
        "正在清除本机历史…"
    } else {
        ""
    };
    let settings_disabled_reason: String = if settings_exception {
        settings_exception_text.to_string()
    } else if clear_in_progress {
        clear_lock_reason.to_string()
    } else if snap.loading {
        "正在读取本机对话与配置".to_string()
    } else if snap.role_loading {
        "正在读取对话…".to_string()
    } else if let Some(prompt) = organizing_prompt_text.as_deref() {
        prompt.to_string()
    } else if snap.in_flight_role_id.is_some() {
        "等待回复结束后可设置".to_string()
    } else if sending() {
        "正在发送，请稍后".to_string()
    } else {
        String::new()
    };
    let memory_disabled_reason = if settings_exception {
        settings_exception_text
    } else if clear_in_progress {
        clear_lock_reason
    } else if snap.loading {
        "正在读取本机对话与配置"
    } else if snap.role_loading {
        "正在读取对话…"
    } else {
        ""
    };
    let recent_disabled_reason = if clear_in_progress {
        clear_lock_reason
    } else if settings_exception {
        settings_exception_text
    } else {
        ""
    };
    let menu_is_open = menu_open();
    let role_list_is_open = role_list_open();
    let is_settings = page() == Page::Settings;
    let is_profile = page() == Page::Profile;
    let is_memory = page() == Page::Memory;
    let is_recent = page() == Page::RecentRequests;
    let shell_hidden = is_settings || is_profile || is_memory || is_recent;
    let shell_class = if shell_hidden {
        "app-shell app-shell-hidden"
    } else {
        "app-shell"
    };
    let shell_inert = if dialog_open { Some("true") } else { None };
    let more_class = if menu_is_open {
        "icon-button more-button more-button-open"
    } else {
        "icon-button more-button"
    };
    let more_expanded = if menu_is_open { "true" } else { "false" };
    let role_list_expanded = if role_list_is_open { "true" } else { "false" };
    let settings_disabled = if settings_enabled { "false" } else { "true" };
    let memory_disabled = if memory_enabled { "false" } else { "true" };
    let recent_disabled = if recent_enabled { "false" } else { "true" };
    let clear_disabled = if clear_enabled { "false" } else { "true" };
    let clear_describedby = if !clear_reason.is_empty() {
        "clear-menu-reason"
    } else {
        ""
    };
    let shell_aria_hidden = if shell_hidden || dialog_open {
        "true"
    } else {
        "false"
    };
    let chat_aria_hidden = if clear_panel_active || settings_exception {
        "true"
    } else {
        "false"
    };
    let chat_inert = if clear_panel_active || settings_exception {
        Some("true")
    } else {
        None
    };
    let chat_class = if clear_panel_active || settings_exception {
        "app-chat app-chat-hidden"
    } else {
        "app-chat"
    };

    let settings_summary = snap.settings.summary();
    let role_count = settings_summary.map_or(0, |summary| summary.roles.len());
    let selected_role = snap.settings.selected_role().cloned();
    let selected_role_id = snap.selected_role_id;
    let role_name = selected_role
        .as_ref()
        .map(|role| role.name.clone())
        .unwrap_or_else(|| "mina".to_string());
    let role_avatar = selected_role
        .as_ref()
        .map(|role| role.avatar)
        .unwrap_or(Avatar::Sun);
    let show_role_button =
        !snap.loading && !settings_exception && !clear_panel_active && selected_role.is_some();
    let role_button_enabled_now = role_button_enabled(&snap);
    let in_flight_role_id = snap.in_flight_role_id;
    let current_waiting = in_flight_role_id == Some(selected_role_id);
    let role_button_label = if current_waiting {
        format!("当前角色：{role_name}，等待回复，切换角色")
    } else {
        format!("当前角色：{role_name}，切换角色")
    };
    let role_button_class = if role_list_is_open {
        "role-button role-button-open"
    } else {
        "role-button"
    };
    let role_button_disabled_attr = if role_button_enabled_now {
        "false"
    } else {
        "true"
    };
    let roles: Vec<RoleSummary> = settings_summary
        .map(|summary| summary.roles.clone())
        .unwrap_or_default();
    let new_role_enabled = !snap.loading
        && !snap.role_loading
        && !clear_locks_chat
        && !clear_pending()
        && !settings_exception
        && in_flight_role_id.is_none()
        && snap.organizing_role_id.is_none()
        && !sending()
        && matches!(
            snap.settings,
            SettingsState::Ok(_) | SettingsState::Missing(_)
        );
    let new_role_disabled_attr = if new_role_enabled { "false" } else { "true" };
    let current_role_name = if role_name.is_empty() {
        "当前角色".to_string()
    } else {
        role_name.clone()
    };
    let current_clear_reason =
        clear_scope_reason_text(snap.clear_current_block_reason, false, &snap);
    let all_clear_reason = clear_scope_reason_text(snap.clear_all_block_reason, true, &snap);

    let clear_panel_node = clear_view.map(|view| {
        let (card_class, message_class, message, role, live) = match view {
            ClearPanelView::Clearing => (
                "clear-state-card",
                "clear-state-message",
                "正在清除本机历史…",
                "status",
                "polite",
            ),
            ClearPanelView::Incomplete => (
                "clear-state-card clear-state-card-error",
                "clear-state-message clear-state-message-error",
                "清除未完成，可能仍有本机数据。请检查存储空间后重试。",
                "alert",
                "assertive",
            ),
            ClearPanelView::PendingVerification => (
                "clear-state-card clear-state-card-warning",
                "clear-state-message clear-state-message-warning",
                "暂时无法确认本机历史状态",
                "status",
                "polite",
            ),
        };
        let action_node = match view {
            ClearPanelView::Clearing => None,
            ClearPanelView::Incomplete => Some(rsx! {
                button {
                    class: "primary-button clear-state-action",
                    r#type: "button",
                    disabled: clear_action_busy(),
                    onclick: move |_| start_retry_clear(clear_ui),
                    "重试清除"
                }
            }),
            ClearPanelView::PendingVerification => Some(rsx! {
                button {
                    class: "primary-button clear-state-action",
                    r#type: "button",
                    disabled: clear_action_busy(),
                    onclick: move |_| start_recheck_clear(clear_ui),
                    "重新检查"
                }
            }),
        };
        rsx! {
            div { class: "clear-state-panel",
                div { class: "clear-state-inner",
                    div {
                        class: "{card_class}",
                        "tabindex": "-1",
                        role: "{role}",
                        aria_live: "{live}",
                        onmounted: move |event| {
                            if !menu_open() && !clear_dialog_open() {
                                focus_element(event.data());
                            }
                        },
                        p { class: "{message_class}", "{message}" }
                        {action_node}
                    }
                }
            }
        }
    });
    let notice_node = if clear_panel_active || settings_exception {
        None
    } else if clear_success_notice() {
        let text = clear_success_scope()
            .map(|scope| {
                let name = scope
                    .targets
                    .first()
                    .and_then(|id| snap.settings.role(*id))
                    .map(|role| role.name.as_str());
                clear_success_text(Some(&scope), name)
            })
            .unwrap_or_else(|| clear_success_text(None, None));
        Some(rsx! {
            div { class: "app-clear-notice-wrap",
                div {
                    class: "app-clear-notice app-clear-notice-success",
                    role: "status",
                    aria_live: "polite",
                    "{text}"
                }
            }
        })
    } else if clear_unstarted_notice() {
        Some(rsx! {
            div { class: "app-clear-notice-wrap",
                div {
                    class: "app-clear-notice app-clear-notice-error",
                    role: "alert",
                    aria_live: "assertive",
                    "未能开始清除，历史仍保留。请稍后重试。"
                }
            }
        })
    } else if let Some(text) = role_notice() {
        Some(rsx! {
            div { class: "app-clear-notice-wrap",
                div {
                    class: "app-clear-notice app-clear-notice-error",
                    role: "alert",
                    aria_live: "assertive",
                    "{text}"
                }
            }
        })
    } else {
        None
    };
    let clear_dialog_node = if dialog_open {
        Some(rsx! {
            ClearFlowDialog {
                current_name: current_role_name,
                role_count,
                current_reason: current_clear_reason,
                all_reason: all_clear_reason,
                on_cancel: move |_| {
                    clear_dialog_open.set(false);
                    focus_more_pending.set(true);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                },
                on_confirm: move |kind: ClearScopeKind| {
                    if !clear_dialog_open() {
                        return;
                    }
                    let (role_id, timeline_generation, clear_generation, blocked) = {
                        let snap = chat_snapshot.peek();
                        let blocked = match kind {
                            ClearScopeKind::Current => {
                                snap.clear_current_block_reason.is_some()
                            }
                            ClearScopeKind::All => snap.clear_all_block_reason.is_some(),
                        };
                        (
                            snap.selected_role_id,
                            snap.timeline_generation,
                            snap.clear_generation,
                            blocked,
                        )
                    };
                    if blocked {
                        return;
                    }
                    clear_dialog_open.set(false);
                    clear_unstarted_notice.set(false);
                    clear_success_notice.set(false);
                    clear_success_scope.set(None);
                    role_notice.set(None);
                    clear_pending_generation.set(None);
                    clear_pending.set(true);
                    focus_more_pending.set(false);
                    BACK_CONSUMED.store(page() != Page::Chat, Ordering::SeqCst);
                    let ui = clear_ui;
                    spawn(async move {
                        let mut ui = ui;
                        match request_clear(
                            kind,
                            role_id,
                            timeline_generation,
                            clear_generation,
                        )
                        .await
                        {
                            Ok(outcome) => apply_clear_outcome(outcome, true, ui),
                            Err(_) => {
                                ui.clear_pending.set(false);
                                ui.clear_pending_generation.set(None);
                                ui.clear_success_notice.set(false);
                                ui.clear_success_scope.set(None);
                                ui.clear_unstarted_notice.set(true);
                                ui.focus_more_pending.set(true);
                            }
                        }
                    });
                },
            }
        })
    } else {
        None
    };

    let exception_page = if settings_exception && !clear_panel_active {
        Some(rsx! {
            SettingsUnavailablePage {
                unreadable: settings_unreadable,
                rechecking: role_rechecking(),
                error: recheck_error(),
                on_recheck: move |_| {
                    if role_rechecking() {
                        return;
                    }
                    role_rechecking.set(true);
                    recheck_error.set(None);
                    spawn(async move {
                        match request_recheck_roles().await {
                            Ok(RecheckRolesOutcome::Reloaded)
                            | Ok(RecheckRolesOutcome::Unreadable)
                            | Ok(RecheckRolesOutcome::Newer) => {}
                            Err(_) => {
                                recheck_error.set(Some("重新检查失败，请稍后重试".to_string()));
                            }
                        }
                        role_rechecking.set(false);
                    });
                },
            }
        })
    } else {
        None
    };

    let role_menu_items: Vec<Element> = roles
        .into_iter()
        .map(|role| {
            let item_id = role.id;
            let item_name = role.name;
            let item_avatar = role.avatar;
            let item_selected = item_id == selected_role_id;
            let item_waiting = in_flight_role_id == Some(item_id);
            let item_class = if item_selected {
                "role-menu-item role-menu-item-selected"
            } else {
                "role-menu-item"
            };
            let item_checked = if item_selected { "true" } else { "false" };
            rsx! {
                button {
                    key: "{item_id}",
                    class: "{item_class}",
                    r#type: "button",
                    role: "menuitemradio",
                    aria_checked: "{item_checked}",
                    onmounted: move |event| {
                        if item_selected {
                            focus_element(event.data());
                        }
                    },
                    onclick: move |_| {
                        start_switch_role(
                            item_id,
                            chat_snapshot,
                            role_list_open,
                            menu_open,
                            focus_more_pending,
                            focus_role_pending,
                            clear_unstarted_notice,
                            clear_success_notice,
                            clear_success_scope,
                            role_notice,
                            switch_epoch,
                        );
                    },
                    span { class: "role-menu-avatar", aria_hidden: "true", {avatar_icon(item_avatar)} }
                    span { class: "role-menu-name", "{item_name}" }
                    if item_waiting {
                        span { class: "role-menu-status", "等待回复" }
                    }
                    if item_selected {
                        span { class: "role-menu-check", aria_hidden: "true", {check_icon()} }
                    }
                }
            }
        })
        .collect();

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "{shell_class}",
            aria_hidden: "{shell_aria_hidden}",
            inert: shell_inert,
            div {
                class: "top-bar-wrap",
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        if menu_open() {
                            close_menu_to_more(menu_open, page, focus_more_pending);
                        } else if role_list_open() {
                            close_role_list_to_button(role_list_open, focus_role_pending);
                        }
                    }
                },
                header {
                    class: "top-bar",
                    onclick: move |_| {
                        if menu_open() {
                            close_menu_to_more(menu_open, page, focus_more_pending);
                        } else if role_list_open() {
                            close_role_list_to_button(role_list_open, focus_role_pending);
                        }
                    },
                    if show_role_button {
                        button {
                            class: "{role_button_class}",
                            r#type: "button",
                            aria_label: "{role_button_label}",
                            aria_haspopup: "menu",
                            aria_expanded: "{role_list_expanded}",
                            aria_disabled: "{role_button_disabled_attr}",
                            disabled: !role_button_enabled_now,
                            onmounted: move |event| role_ref.set(Some(event.data())),
                            onclick: move |event| {
                                event.stop_propagation();
                                let snap = chat_snapshot.peek();
                                if !role_button_enabled(&snap) {
                                    return;
                                }
                                if role_list_open() {
                                    close_role_list_to_button(role_list_open, focus_role_pending);
                                } else {
                                    if menu_open() {
                                        menu_open.set(false);
                                    }
                                    if !clear_panel_active {
                                        clear_unstarted_notice.set(false);
                                        clear_success_notice.set(false);
                                        clear_success_scope.set(None);
                                    }
                                    role_notice.set(None);
                                    focus_more_pending.set(false);
                                    focus_role_pending.set(false);
                                    role_list_open.set(true);
                                    BACK_CONSUMED.store(true, Ordering::SeqCst);
                                }
                            },
                            span { class: "role-button-avatar", aria_hidden: "true", {avatar_icon(role_avatar)} }
                            span { class: "role-name", "{role_name}" }
                            {role_chevron()}
                        }
                    } else {
                        h1 { class: "wordmark", "mina" }
                    }
                    button {
                        class: "{more_class}",
                        aria_label: "更多",
                        aria_haspopup: "menu",
                        aria_expanded: "{more_expanded}",
                        onmounted: move |event| more_ref.set(Some(event.data())),
                        onclick: move |event| {
                            event.stop_propagation();
                            if menu_open() {
                                close_menu_to_more(menu_open, page, focus_more_pending);
                            } else {
                                if role_list_open() {
                                    role_list_open.set(false);
                                    focus_role_pending.set(false);
                                }
                                if !clear_panel_active {
                                    clear_unstarted_notice.set(false);
                                    clear_success_notice.set(false);
                                    clear_success_scope.set(None);
                                }
                                role_notice.set(None);
                                focus_more_pending.set(false);
                                menu_open.set(true);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            }
                        },
                        {more_icon()}
                    }
                }
                if role_list_is_open {
                    div {
                        class: "role-menu",
                        role: "menu",
                        aria_label: "角色",
                        for item in role_menu_items {
                            {item}
                        }
                        button {
                            class: "role-menu-item role-menu-new",
                            r#type: "button",
                            role: "menuitem",
                            disabled: !new_role_enabled,
                            aria_disabled: "{new_role_disabled_attr}",
                            onclick: move |_| {
                                let snap = chat_snapshot.peek();
                                if !new_role_enabled
                                    || snap.loading
                                    || snap.role_loading
                                    || snap.clear_locks_chat()
                                    || clear_pending()
                                    || snap.in_flight_role_id.is_some()
                                    || snap.organizing_role_id.is_some()
                                    || snap.settings.requires_recheck()
                                    || snap.settings.is_newer()
                                    || sending()
                                {
                                    return;
                                }
                                open_settings_page(
                                    page,
                                    menu_open,
                                    role_list_open,
                                    settings_creating,
                                    settings_return_focus,
                                    settings_saving,
                                    clear_unstarted_notice,
                                    clear_success_notice,
                                    clear_success_scope,
                                    role_notice,
                                    focus_more_pending,
                                    focus_role_pending,
                                    true,
                                    FocusOnReturn::RoleButton,
                                );
                            },
                            span { class: "role-menu-new-icon", aria_hidden: "true", "+" }
                            span { class: "role-menu-name", "新建角色" }
                            if !new_role_enabled {
                                span { class: "role-menu-status", "暂不可用" }
                            }
                        }
                    }
                }
                if menu_is_open {
                    div {
                        class: "more-menu",
                        role: "menu",
                        aria_label: "更多菜单",
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !settings_enabled,
                            aria_disabled: "{settings_disabled}",
                            onmounted: move |event| {
                                if settings_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !settings_enabled {
                                    return;
                                }
                                {
                                    let snap = chat_snapshot.peek();
                                    if !snap.settings_enabled()
                                        || sending()
                                        || snap.clear_locks_chat()
                                        || clear_pending()
                                    {
                                        return;
                                    }
                                }
                                open_settings_page(
                                    page,
                                    menu_open,
                                    role_list_open,
                                    settings_creating,
                                    settings_return_focus,
                                    settings_saving,
                                    clear_unstarted_notice,
                                    clear_success_notice,
                                    clear_success_scope,
                                    role_notice,
                                    focus_more_pending,
                                    focus_role_pending,
                                    false,
                                    FocusOnReturn::More,
                                );
                            },
                            "设置"
                            if !settings_disabled_reason.is_empty() {
                                span { class: "sr-only", "，{settings_disabled_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !settings_enabled,
                            aria_disabled: "{settings_disabled}",
                            onclick: move |_| {
                                if !settings_enabled {
                                    return;
                                }
                                {
                                    let snap = chat_snapshot.peek();
                                    if !snap.settings_enabled()
                                        || sending()
                                        || snap.clear_locks_chat()
                                        || clear_pending()
                                    {
                                        return;
                                    }
                                }
                                open_profile_page(
                                    page,
                                    menu_open,
                                    role_list_open,
                                    profile_saving,
                                    clear_unstarted_notice,
                                    clear_success_notice,
                                    clear_success_scope,
                                    role_notice,
                                    focus_more_pending,
                                    focus_role_pending,
                                );
                            },
                            "个人档案"
                            if !settings_disabled_reason.is_empty() {
                                span { class: "sr-only", "，{settings_disabled_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !memory_enabled,
                            aria_disabled: "{memory_disabled}",
                            onmounted: move |event| {
                                if !settings_enabled && memory_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !memory_enabled {
                                    return;
                                }
                                {
                                    let snap = chat_snapshot.peek();
                                    if snap.loading
                                        || snap.role_loading
                                        || snap.clear_locks_chat()
                                        || clear_pending()
                                        || snap.settings.requires_recheck()
                                        || snap.settings.is_newer()
                                    {
                                        return;
                                    }
                                }
                                open_memory_page(
                                    page,
                                    menu_open,
                                    role_list_open,
                                    clear_unstarted_notice,
                                    clear_success_notice,
                                    clear_success_scope,
                                    role_notice,
                                    focus_more_pending,
                                    focus_role_pending,
                                );
                            },
                            "角色记忆"
                            if !memory_disabled_reason.is_empty() {
                                span { class: "sr-only", "，{memory_disabled_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: !recent_enabled,
                            aria_disabled: "{recent_disabled}",
                            onmounted: move |event| {
                                if !settings_enabled && !memory_enabled && recent_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !recent_enabled {
                                    return;
                                }
                                {
                                    let snap = chat_snapshot.peek();
                                    if snap.clear_locks_chat()
                                        || clear_pending()
                                        || snap.settings.requires_recheck()
                                        || snap.settings.is_newer()
                                    {
                                        return;
                                    }
                                }
                                menu_open.set(false);
                                if !clear_panel_active {
                                    clear_unstarted_notice.set(false);
                                    clear_success_notice.set(false);
                                    clear_success_scope.set(None);
                                }
                                role_notice.set(None);
                                recent_layer_open.set(false);
                                recent_memory_detail_open.set(false);
                                page.set(Page::RecentRequests);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "最近请求"
                            if !recent_disabled_reason.is_empty() {
                                span { class: "sr-only", "，{recent_disabled_reason}" }
                            }
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            onmounted: move |event| {
                                if !settings_enabled && !memory_enabled && !recent_enabled {
                                    focus_element(event.data());
                                }
                            },
                            onclick: move |_| {
                                if !clear_panel_active {
                                    clear_unstarted_notice.set(false);
                                    clear_success_notice.set(false);
                                    clear_success_scope.set(None);
                                }
                                role_notice.set(None);
                                close_menu_to_more(menu_open, page, focus_more_pending);
                                platform::event("maintenance_open");
                            },
                            "更新与诊断"
                        }
                        div { class: "menu-divider", role: "separator" }
                        button {
                            class: "menu-item menu-item-danger",
                            role: "menuitem",
                            disabled: !clear_enabled,
                            aria_disabled: "{clear_disabled}",
                            aria_describedby: "{clear_describedby}",
                            onclick: move |_| {
                                if !clear_enabled {
                                    return;
                                }
                                {
                                    let (enabled_now, _) =
                                        clear_menu_state(&chat_snapshot.peek(), clear_pending());
                                    if !enabled_now {
                                        return;
                                    }
                                }
                                menu_open.set(false);
                                clear_unstarted_notice.set(false);
                                clear_success_notice.set(false);
                                clear_success_scope.set(None);
                                role_notice.set(None);
                                focus_more_pending.set(false);
                                focus_role_pending.set(false);
                                clear_dialog_open.set(true);
                                BACK_CONSUMED.store(true, Ordering::SeqCst);
                            },
                            "清除本机历史…"
                        }
                        if !clear_reason.is_empty() {
                            div { id: "clear-menu-reason", class: "menu-reason", "{clear_reason}" }
                        }
                    }
                }
            }
            div { class: "app-content",
                div {
                    class: "{chat_class}",
                    aria_hidden: "{chat_aria_hidden}",
                    inert: chat_inert,
                    ChatPage {
                        visible: page() == Page::Chat
                            && !clear_panel_active
                            && !settings_exception,
                        snapshot: chat_snapshot,
                        sending: sending,
                        drafts: drafts,
                        clear_reset_epoch: chat_epoch,
                        on_open_settings: move |_| {
                            open_settings_page(
                                page,
                                menu_open,
                                role_list_open,
                                settings_creating,
                                settings_return_focus,
                                settings_saving,
                                clear_unstarted_notice,
                                clear_success_notice,
                                clear_success_scope,
                                role_notice,
                                focus_more_pending,
                                focus_role_pending,
                                false,
                                FocusOnReturn::RoleButton,
                            );
                        },
                    }
                }
                {exception_page}
                {notice_node}
                {clear_panel_node}
            }
            if menu_is_open {
                div {
                    class: "menu-backdrop",
                    aria_hidden: "true",
                    onclick: move |_| close_menu_to_more(menu_open, page, focus_more_pending),
                }
            }
            if role_list_is_open {
                div {
                    class: "role-menu-backdrop",
                    aria_hidden: "true",
                    onclick: move |_| {
                        close_role_list_to_button(role_list_open, focus_role_pending);
                    },
                }
            }
        }
        if is_settings && !settings_exception {
            SettingsPage {
                snapshot: chat_snapshot,
                creating: settings_creating(),
                back_request: back_request,
                on_close: move |_| {
                    if !settings_saving() {
                        let return_focus = settings_return_focus();
                        return_to_chat(
                            page,
                            focus_more_pending,
                            focus_role_pending,
                            recent_layer_open,
                            recent_memory_detail_open,
                            settings_creating,
                            settings_saving,
                            profile_saving,
                            role_notice,
                            return_focus,
                        );
                    }
                },
                on_saved: move |_| {
                    let return_focus = settings_return_focus();
                    return_to_chat(
                        page,
                        focus_more_pending,
                        focus_role_pending,
                        recent_layer_open,
                        recent_memory_detail_open,
                        settings_creating,
                        settings_saving,
                        profile_saving,
                        role_notice,
                        return_focus,
                    );
                },
                on_saving_change: move |saving| {
                    settings_saving.set(saving);
                    SETTINGS_SAVING.store(saving, Ordering::SeqCst);
                },
            }
        }
        if is_profile && !settings_exception {
            ProfilePage {
                back_request: back_request,
                on_close: move |_| {
                    if !profile_saving() {
                        return_to_chat(
                            page,
                            focus_more_pending,
                            focus_role_pending,
                            recent_layer_open,
                            recent_memory_detail_open,
                            settings_creating,
                            settings_saving,
                            profile_saving,
                            role_notice,
                            FocusOnReturn::More,
                        );
                    }
                },
                on_saved: move |_| {
                    return_to_chat(
                        page,
                        focus_more_pending,
                        focus_role_pending,
                        recent_layer_open,
                        recent_memory_detail_open,
                        settings_creating,
                        settings_saving,
                        profile_saving,
                        role_notice,
                        FocusOnReturn::More,
                    );
                },
                on_saving_change: move |saving| {
                    profile_saving.set(saving);
                    SETTINGS_SAVING.store(saving, Ordering::SeqCst);
                },
            }
        }
        if is_memory && !settings_exception && !clear_panel_active {
            MemoryPage {
                snapshot: chat_snapshot,
                back_request: back_request,
                on_close: move |_| {
                    return_to_chat(
                        page,
                        focus_more_pending,
                        focus_role_pending,
                        recent_layer_open,
                        recent_memory_detail_open,
                        settings_creating,
                        settings_saving,
                        profile_saving,
                        role_notice,
                        FocusOnReturn::More,
                    );
                },
            }
        }
        if is_recent && !settings_exception {
            RecentRequestsPage {
                snapshot: chat_snapshot,
                layer_open: recent_layer_open,
                memory_detail_open: recent_memory_detail_open,
                on_close: move |_| {
                    return_to_chat(
                        page,
                        focus_more_pending,
                        focus_role_pending,
                        recent_layer_open,
                        recent_memory_detail_open,
                        settings_creating,
                        settings_saving,
                        profile_saving,
                        role_notice,
                        FocusOnReturn::More,
                    );
                },
            }
        }
        {clear_dialog_node}
    }
}

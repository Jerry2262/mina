//! 角色记忆页（#31）：查看、纠正、整理与提案确认。
//! 纯状态决定与文案在 `chat::memory_ui`（主机可测），这里只渲染页面并调用
//! 记忆命令；记忆读写、整理请求、提案与权威校验在控制器、记忆模块与原生层。
//! 页面正文、提案与请求体不写入日志或诊断。

use std::cell::Cell;
use std::rc::Rc;

use dioxus::prelude::*;

use super::{back_icon, focus_element};
use crate::chat::controller::{
    MemoryAvailability, MemoryDetailOutcome, MemoryOrganizePreview, MemoryOrganizePreviewOutcome,
    MemoryOrganizeStartOutcome, MemoryOrganizeStartRejection, MemoryProposalDiscardOutcome,
    MemoryProposalItemOp, MemoryProposalOutcome, MemoryProposalSaveOutcome,
    MemoryProposalSaveRejection, MemoryProposalView, MemoryRecheckOutcome, MemoryResolution,
    MemoryScopeToken, MemoryView, MemoryViewOutcome, MemoryWriteOutcome, MemoryWriteRejection,
    TransferCandidateView, TransferCandidatesOutcome, TransferConfirmOutcome, TransferCopyView,
    TransferPendingView, TransferPreview, TransferPreviewOutcome, TransferPreviewRejection,
    TransferRecheckOutcome, TransferTargetView, TransferTargetsOutcome,
};
use crate::chat::memory::{
    MemoryEntryView, MemoryScope, MemoryState, MemoryTopicView, UserCorrectionAction,
};
use crate::chat::memory_ui::{
    self, back_decision_for, correction_save_effect, detail_effect, discard_effect, organize_gate,
    preview_effect, proposal_save_effect, start_effect, transfer_leave_discard_plan, BackDecision,
    CorrectionKind, CorrectionResult, DetailResult, DiscardResult, FocusTarget, OrganizeGateInput,
    PageStep, PreviewResult, ProposalSaveResult, StartResult, TransferDiscardPlan,
    TransferEntryGateInput, TransferLoadError, TransferRecheckAction, TransferRecheckResult,
    TransferRecheckSide, TransferRejectionAction,
};
use crate::chat::protocol::Avatar;
use crate::chat::{
    request_memory_correct, request_memory_detail, request_memory_organize_preview,
    request_memory_organize_start, request_memory_proposal, request_memory_proposal_discard,
    request_memory_proposal_save, request_memory_recheck, request_memory_transfer_candidates,
    request_memory_transfer_confirm, request_memory_transfer_discard,
    request_memory_transfer_preview, request_memory_transfer_recheck,
    request_memory_transfer_targets, request_memory_view, ChatSnapshot,
};

const STYLE_CSS: &str = include_str!("memory.css");
const BLUR_INPUT_JS: &str = r#"var el = document.activeElement;
if (el && (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT' || el.tagName === 'SELECT')) { el.blur(); }"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ViewKey {
    role_id: u64,
    timeline_generation: u64,
    clear_generation: u64,
    memory_revision: u64,
    refresh: u64,
    role_loading: bool,
    clear_locked: bool,
    organizing_role_id: Option<u64>,
    memory_extraction_revision: u64,
    proposal_pending: bool,
    memory_availability: MemoryAvailability,
}

fn snapshot_token(snapshot: &ChatSnapshot) -> MemoryScopeToken {
    MemoryScopeToken {
        role_id: snapshot.selected_role_id,
        timeline_generation: snapshot.timeline_generation,
        clear_generation: snapshot.clear_generation,
        memory_revision: snapshot.memory_revision,
        native_revision: snapshot.native_revision,
    }
}

fn active_token(view: Option<&MemoryView>, snapshot: &ChatSnapshot) -> MemoryScopeToken {
    view.map(|view| view.token)
        .unwrap_or_else(|| snapshot_token(snapshot))
}

fn correction_action(kind: CorrectionKind) -> UserCorrectionAction {
    match kind {
        CorrectionKind::Mistaken => UserCorrectionAction::Mistaken,
        CorrectionKind::Changed => UserCorrectionAction::Changed,
        CorrectionKind::Remove => UserCorrectionAction::Remove,
    }
}

fn correction_result(outcome: MemoryWriteOutcome) -> CorrectionResult {
    match outcome {
        MemoryWriteOutcome::Updated { .. } => CorrectionResult::Updated,
        MemoryWriteOutcome::Rejected(rejection) => match rejection {
            MemoryWriteRejection::EntryNotFound | MemoryWriteRejection::EntryNotEditable => {
                CorrectionResult::EntryChanged
            }
            MemoryWriteRejection::TextTooLong => CorrectionResult::TextTooLong,
            MemoryWriteRejection::EndTimeInvalid => CorrectionResult::EndTimeInvalid,
            MemoryWriteRejection::Storage => CorrectionResult::Storage,
        },
        MemoryWriteOutcome::Stale => CorrectionResult::Stale,
        MemoryWriteOutcome::ClearInProgress => CorrectionResult::ClearInProgress,
        MemoryWriteOutcome::Busy => CorrectionResult::Busy,
        MemoryWriteOutcome::ProposalPending => CorrectionResult::ProposalPending,
        MemoryWriteOutcome::Unavailable => CorrectionResult::Unavailable,
        MemoryWriteOutcome::Unverified => CorrectionResult::Unverified,
        MemoryWriteOutcome::PendingVerification => CorrectionResult::PendingVerification,
    }
}

fn start_result(outcome: MemoryOrganizeStartOutcome) -> StartResult {
    match outcome {
        MemoryOrganizeStartOutcome::Started { .. } => StartResult::Started,
        MemoryOrganizeStartOutcome::Rejected(rejection) => match rejection {
            MemoryOrganizeStartRejection::Stale => StartResult::Stale,
            MemoryOrganizeStartRejection::Busy => StartResult::Busy,
            MemoryOrganizeStartRejection::ClearInProgress => StartResult::ClearInProgress,
            MemoryOrganizeStartRejection::ProposalPending => StartResult::ProposalPending,
            MemoryOrganizeStartRejection::NotConfigured => StartResult::NotConfigured,
            MemoryOrganizeStartRejection::Unavailable => StartResult::Unavailable,
            MemoryOrganizeStartRejection::Unverified => StartResult::Unverified,
            MemoryOrganizeStartRejection::Internal => StartResult::Internal,
        },
    }
}

fn proposal_save_result(outcome: MemoryProposalSaveOutcome) -> ProposalSaveResult {
    match outcome {
        MemoryProposalSaveOutcome::Saved { .. } => ProposalSaveResult::Saved,
        MemoryProposalSaveOutcome::Rejected(rejection) => match rejection {
            MemoryProposalSaveRejection::NothingSelected => ProposalSaveResult::NothingSelected,
            MemoryProposalSaveRejection::Stale => ProposalSaveResult::Stale,
            MemoryProposalSaveRejection::Storage => ProposalSaveResult::Storage,
            MemoryProposalSaveRejection::Invalid => ProposalSaveResult::Invalid,
        },
        MemoryProposalSaveOutcome::Stale => ProposalSaveResult::Stale,
        MemoryProposalSaveOutcome::ClearInProgress => ProposalSaveResult::ClearInProgress,
        MemoryProposalSaveOutcome::Busy => ProposalSaveResult::Busy,
        MemoryProposalSaveOutcome::ProposalMissing => ProposalSaveResult::ProposalMissing,
        MemoryProposalSaveOutcome::Unavailable => ProposalSaveResult::Unavailable,
        MemoryProposalSaveOutcome::Unverified => ProposalSaveResult::Unverified,
        MemoryProposalSaveOutcome::PendingVerification => ProposalSaveResult::PendingVerification,
    }
}

fn discard_result(outcome: MemoryProposalDiscardOutcome) -> DiscardResult {
    match outcome {
        MemoryProposalDiscardOutcome::Discarded => DiscardResult::Discarded,
        MemoryProposalDiscardOutcome::Stale => DiscardResult::Stale,
        MemoryProposalDiscardOutcome::ClearInProgress => DiscardResult::ClearInProgress,
        MemoryProposalDiscardOutcome::Busy => DiscardResult::Busy,
        MemoryProposalDiscardOutcome::None => DiscardResult::None,
    }
}

fn detail_result(outcome: MemoryDetailOutcome) -> DetailResult {
    match outcome {
        MemoryDetailOutcome::Detail { .. } => DetailResult::Loaded,
        MemoryDetailOutcome::Stale => DetailResult::Stale,
        MemoryDetailOutcome::ClearInProgress => DetailResult::ClearInProgress,
        MemoryDetailOutcome::Busy => DetailResult::Busy,
        MemoryDetailOutcome::Unavailable => DetailResult::Unavailable,
    }
}

fn proposal_context_error(
    step: Signal<PageStep>,
    mut correction_error: Signal<Option<&'static str>>,
    mut proposal_error: Signal<Option<&'static str>>,
    mut page_error: Signal<Option<&'static str>>,
    message: &'static str,
) {
    match step() {
        PageStep::Correct => correction_error.set(Some(message)),
        PageStep::Proposal => proposal_error.set(Some(message)),
        _ => page_error.set(Some(message)),
    }
}

fn fetch_proposal(
    token: MemoryScopeToken,
    mut proposal: Signal<Option<MemoryProposalView>>,
    mut selection: Signal<Vec<usize>>,
    mut step: Signal<PageStep>,
    mut page_error: Signal<Option<&'static str>>,
    mut refresh: Signal<u64>,
    mut proposal_epoch: Signal<u64>,
) {
    let epoch = memory_ui::next_page_epoch(proposal_epoch());
    proposal_epoch.set(epoch);
    page_error.set(None);
    let rx = request_memory_proposal(token);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => MemoryProposalOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, proposal_epoch()) {
            return;
        }
        match outcome {
            MemoryProposalOutcome::Proposal(view) => {
                let count = view.items.len();
                proposal.set(Some(view));
                selection.set(memory_ui::all_selected(count));
                step.set(PageStep::Proposal);
                page_error.set(None);
            }
            MemoryProposalOutcome::None => {
                page_error.set(Some(memory_ui::PROPOSAL_MISSING_TEXT));
                refresh.set(refresh() + 1);
            }
            MemoryProposalOutcome::Stale => {
                page_error.set(Some(memory_ui::MEMORY_STALE_TEXT));
                refresh.set(refresh() + 1);
            }
            MemoryProposalOutcome::ClearInProgress => {
                page_error.set(Some(memory_ui::ORGANIZE_CLEARING_TEXT));
            }
            MemoryProposalOutcome::Busy => {
                page_error.set(Some(memory_ui::ORGANIZE_BUSY_TEXT));
            }
            MemoryProposalOutcome::Unavailable => {
                page_error.set(Some(memory_ui::MEMORY_UNAVAILABLE_TEXT));
                refresh.set(refresh() + 1);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn fetch_topic_detail(
    ids: Vec<String>,
    snapshot: Signal<ChatSnapshot>,
    view: Signal<Option<MemoryView>>,
    mut detail_epoch: Signal<u64>,
    mut detail_entries: Signal<Vec<MemoryEntryView>>,
    mut detail_loading: Signal<bool>,
    mut detail_error: Signal<Option<&'static str>>,
    mut page_error: Signal<Option<&'static str>>,
    mut refresh: Signal<u64>,
) {
    let snap = snapshot.peek();
    let token = active_token(view().as_ref(), &*snap);
    let epoch = memory_ui::next_page_epoch(detail_epoch());
    detail_epoch.set(epoch);
    detail_entries.set(Vec::new());
    detail_error.set(None);
    detail_loading.set(true);
    let rx = request_memory_detail(token, ids);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => MemoryDetailOutcome::Unavailable,
        };
        if !memory_ui::response_is_current(epoch, detail_epoch()) {
            return;
        }
        detail_loading.set(false);
        let result = detail_result(outcome.clone());
        let effect = detail_effect(result);
        if let MemoryDetailOutcome::Detail { token, entries, .. } = outcome {
            let snap = snapshot.peek();
            if active_token(view().as_ref(), &*snap) != token {
                return;
            }
            if entries.is_empty() {
                detail_error.set(Some("没有可显示的明细"));
            } else {
                detail_entries.set(entries);
            }
        }
        if let Some(message) = effect.error {
            if result == DetailResult::Stale {
                page_error.set(Some(message));
                refresh.set(refresh() + 1);
            } else {
                detail_error.set(Some(message));
            }
        }
        if effect.refresh {
            refresh.set(refresh() + 1);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn start_preview(
    token: MemoryScopeToken,
    mut preview: Signal<Option<MemoryOrganizePreview>>,
    mut preview_loading: Signal<bool>,
    mut page_error: Signal<Option<&'static str>>,
    mut step: Signal<PageStep>,
    mut show_request_body: Signal<bool>,
    mut refresh: Signal<u64>,
) {
    if preview_loading() {
        return;
    }
    preview_loading.set(true);
    page_error.set(None);
    let rx = request_memory_organize_preview(token);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => MemoryOrganizePreviewOutcome::Busy,
        };
        preview_loading.set(false);
        let result = match outcome {
            MemoryOrganizePreviewOutcome::Preview(value) => {
                preview.set(Some(value));
                step.set(PageStep::Confirm);
                show_request_body.set(false);
                return;
            }
            MemoryOrganizePreviewOutcome::NoTurns => PreviewResult::NoTurns,
            MemoryOrganizePreviewOutcome::TooLarge => PreviewResult::TooLarge,
            MemoryOrganizePreviewOutcome::NotConfigured => PreviewResult::NotConfigured,
            MemoryOrganizePreviewOutcome::Unavailable => PreviewResult::Unavailable,
            MemoryOrganizePreviewOutcome::Unverified => PreviewResult::Unverified,
            MemoryOrganizePreviewOutcome::ProposalPending => PreviewResult::ProposalPending,
            MemoryOrganizePreviewOutcome::Stale => PreviewResult::Stale,
            MemoryOrganizePreviewOutcome::ClearInProgress => PreviewResult::ClearInProgress,
            MemoryOrganizePreviewOutcome::Busy => PreviewResult::Busy,
        };
        let effect = preview_effect(result);
        if let Some(message) = effect.error {
            page_error.set(Some(message));
        }
        if effect.refresh {
            refresh.set(refresh() + 1);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn start_recheck(
    token: MemoryScopeToken,
    use_transfer: bool,
    mut step: Signal<PageStep>,
    mut rechecking: Signal<bool>,
    mut correction_error: Signal<Option<&'static str>>,
    mut proposal_error: Signal<Option<&'static str>>,
    mut page_error: Signal<Option<&'static str>>,
    mut needs_recheck: Signal<bool>,
    mut refresh: Signal<u64>,
    mut correct_target: Signal<Option<MemoryEntryView>>,
    mut proposal: Signal<Option<MemoryProposalView>>,
    mut selection: Signal<Vec<usize>>,
    mut announcement: Signal<Option<String>>,
) {
    if rechecking() {
        return;
    }
    rechecking.set(true);
    page_error.set(None);
    let rx = request_memory_recheck(token);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => MemoryRecheckOutcome::Busy,
        };
        rechecking.set(false);
        match outcome {
            MemoryRecheckOutcome::Rechecked {
                memory_availability,
                resolution,
                transfer_resolution,
                ..
            } => {
                refresh.set(refresh() + 1);
                let still_unverified = memory_availability != MemoryAvailability::Ready;
                needs_recheck.set(still_unverified);
                // 原生操作只读 resolution；转交副本纠正只读 transfer_resolution，互不串报。
                // 主页状态重查在原生无结果时回退到转交结果（方向由 pending banner 处理）。
                let (resolution, used_transfer) = if use_transfer {
                    (transfer_resolution, true)
                } else if resolution.is_some() {
                    (resolution, false)
                } else if transfer_resolution.is_some() {
                    (transfer_resolution, true)
                } else {
                    (None, false)
                };
                match resolution {
                    Some(MemoryResolution::Saved) => {
                        needs_recheck.set(false);
                        step.set(PageStep::Main);
                        correct_target.set(None);
                        proposal.set(None);
                        selection.set(Vec::new());
                        correction_error.set(None);
                        proposal_error.set(None);
                        page_error.set(None);
                        announcement.set(Some(memory_ui::MEMORY_UPDATED_ANNOUNCEMENT.to_string()));
                    }
                    Some(MemoryResolution::NotSaved) => {
                        let message = if step() == PageStep::Proposal {
                            memory_ui::PROPOSAL_SAVE_FAILED_TEXT
                        } else if step() == PageStep::Main && used_transfer {
                            memory_ui::TRANSFER_NOT_SAVED_GENERIC_TEXT
                        } else {
                            memory_ui::CORRECTION_FAILED_TEXT
                        };
                        proposal_context_error(
                            step,
                            correction_error,
                            proposal_error,
                            page_error,
                            message,
                        );
                    }
                    None => {
                        if still_unverified {
                            // 仍未核实/不可用：保留面板与输入，提示并保留重新检查入口。
                            proposal_context_error(
                                step,
                                correction_error,
                                proposal_error,
                                page_error,
                                memory_ui::PENDING_VERIFICATION_TEXT,
                            );
                        } else {
                            correction_error.set(None);
                            proposal_error.set(None);
                            page_error.set(None);
                        }
                    }
                }
            }
            MemoryRecheckOutcome::Stale => {
                proposal_context_error(
                    step,
                    correction_error,
                    proposal_error,
                    page_error,
                    memory_ui::MEMORY_STALE_TEXT,
                );
                refresh.set(refresh() + 1);
            }
            MemoryRecheckOutcome::ClearInProgress => {
                proposal_context_error(
                    step,
                    correction_error,
                    proposal_error,
                    page_error,
                    memory_ui::ORGANIZE_CLEARING_TEXT,
                );
            }
            MemoryRecheckOutcome::Busy => {
                proposal_context_error(
                    step,
                    correction_error,
                    proposal_error,
                    page_error,
                    memory_ui::ORGANIZE_BUSY_TEXT,
                );
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn run_back(
    decision: BackDecision,
    mut step: Signal<PageStep>,
    mut correct_target: Signal<Option<MemoryEntryView>>,
    mut correction_error: Signal<Option<&'static str>>,
    mut preview: Signal<Option<MemoryOrganizePreview>>,
    mut proposal_error: Signal<Option<&'static str>>,
    mut page_error: Signal<Option<&'static str>>,
    mut needs_recheck: Signal<bool>,
    mut view_epoch: Signal<u64>,
    mut detail_epoch: Signal<u64>,
    mut proposal_epoch: Signal<u64>,
    confirm_trigger: Signal<Option<FocusTarget>>,
    mut pending_focus: Signal<Option<FocusTarget>>,
    mut suppress_title_focus: Signal<bool>,
    mut ts: TransferSignals,
    transfer_entry_available: bool,
    discard_token: MemoryScopeToken,
    on_close: EventHandler<()>,
    blur: impl FnOnce(),
) {
    match decision {
        BackDecision::Ignore => {}
        BackDecision::ReturnTo(PageStep::Main) => {
            let previous = step();
            if is_transfer_step(previous) {
                // 取消/返回/结果页返回：丢弃转交本地流程与响应，不写数据。
                let target_id = (ts.target)().map(|target| target.role_id);
                let preview_id = (ts.preview)().map(|preview| preview.preview_id);
                apply_transfer_discard(
                    discard_token,
                    memory_ui::transfer_discard_plan(previous, target_id, preview_id),
                );
                reset_transfer_flow(ts);
                ts.banner_error.set(None);
                step.set(PageStep::Main);
                if transfer_entry_available {
                    pending_focus.set(Some(FocusTarget::TransferEntry));
                    suppress_title_focus.set(true);
                } else {
                    pending_focus.set(None);
                    suppress_title_focus.set(false);
                }
                return;
            }
            let focus = match step() {
                PageStep::Correct => correct_target()
                    .map(|entry| memory_ui::focus_after_correction_closed(&entry.id)),
                PageStep::Confirm => Some(memory_ui::focus_after_confirm_closed(confirm_trigger())),
                _ => None,
            };
            if let Some(target) = focus {
                pending_focus.set(Some(target));
                suppress_title_focus.set(true);
            }
            step.set(PageStep::Main);
            correct_target.set(None);
            correction_error.set(None);
            preview.set(None);
            proposal_error.set(None);
            page_error.set(None);
            needs_recheck.set(false);
            // 提案保留在进程内，返回记忆页后可再次进入。
        }
        BackDecision::ReturnTo(PageStep::TransferSelect) => {
            // 从目标选择返回条目选择：保留已选条目，丢弃目标与预览。
            let target_id = (ts.target)().map(|target| target.role_id);
            let preview_id = (ts.preview)().map(|preview| preview.preview_id);
            apply_transfer_discard(
                discard_token,
                memory_ui::transfer_discard_plan(step(), target_id, preview_id),
            );
            let epoch = memory_ui::next_page_epoch(ts.epoch());
            ts.epoch.set(epoch);
            ts.targets.set(Vec::new());
            ts.targets_loading.set(false);
            ts.target.set(None);
            ts.preview.set(None);
            ts.preview_loading.set(false);
            ts.error.set(None);
            ts.result_pending.set(false);
            pending_focus.set(None);
            suppress_title_focus.set(false);
            step.set(PageStep::TransferSelect);
        }
        BackDecision::ReturnTo(PageStep::TransferTarget) => {
            // 从预览返回目标选择：保留已选与目标，仅丢弃预览与错误。
            let target_id = (ts.target)().map(|target| target.role_id);
            let preview_id = (ts.preview)().map(|preview| preview.preview_id);
            apply_transfer_discard(
                discard_token,
                memory_ui::transfer_discard_plan(PageStep::TransferPreview, target_id, preview_id),
            );
            let epoch = memory_ui::next_page_epoch(ts.epoch());
            ts.epoch.set(epoch);
            ts.preview.set(None);
            ts.preview_loading.set(false);
            ts.error.set(None);
            ts.result_pending.set(false);
            pending_focus.set(None);
            suppress_title_focus.set(false);
            step.set(PageStep::TransferTarget);
        }
        BackDecision::ReturnTo(_) => {}
        BackDecision::Close => {
            view_epoch.set(memory_ui::next_page_epoch(view_epoch()));
            detail_epoch.set(memory_ui::next_page_epoch(detail_epoch()));
            proposal_epoch.set(memory_ui::next_page_epoch(proposal_epoch()));
            reset_transfer_flow(ts);
            apply_transfer_discard(discard_token, transfer_leave_discard_plan());
            blur();
            on_close.call(());
        }
    }
}

#[derive(Clone, Copy)]
struct TransferSignals {
    candidates: Signal<Option<Vec<TransferCandidateView>>>,
    candidates_loading: Signal<bool>,
    targets: Signal<Vec<TransferTargetView>>,
    targets_loading: Signal<bool>,
    target: Signal<Option<TransferTargetView>>,
    preview: Signal<Option<TransferPreview>>,
    preview_loading: Signal<bool>,
    selected: Signal<Vec<String>>,
    error: Signal<Option<String>>,
    banner_error: Signal<Option<String>>,
    writing: Signal<bool>,
    result_pending: Signal<bool>,
    rechecking: Signal<bool>,
    flow_token: Signal<Option<MemoryScopeToken>>,
    epoch: Signal<u64>,
}

impl TransferSignals {
    fn epoch(self) -> u64 {
        (self.epoch)()
    }
    fn flow_token(self) -> Option<MemoryScopeToken> {
        (self.flow_token)()
    }
    fn candidates_loading(self) -> bool {
        (self.candidates_loading)()
    }
    fn preview_loading(self) -> bool {
        (self.preview_loading)()
    }
    fn targets_loading(self) -> bool {
        (self.targets_loading)()
    }
    fn selected(self) -> Vec<String> {
        (self.selected)()
    }
    fn rechecking(self) -> bool {
        (self.rechecking)()
    }
    fn result_pending(self) -> bool {
        (self.result_pending)()
    }
    fn writing(self) -> bool {
        (self.writing)()
    }
}

/// 发送预览缓存清理命令；结果不参与页面状态（只用于控制器回收正文）。
fn discard_transfer_previews(
    token: MemoryScopeToken,
    target_role_id: Option<u64>,
    preview_id: Option<u64>,
) {
    let _ = request_memory_transfer_discard(token, target_role_id, preview_id);
}

fn apply_transfer_discard(token: MemoryScopeToken, plan: TransferDiscardPlan) {
    match plan {
        TransferDiscardPlan::Nothing => {}
        TransferDiscardPlan::All => discard_transfer_previews(token, None, None),
        TransferDiscardPlan::Target {
            target_role_id,
            preview_id,
        } => discard_transfer_previews(token, Some(target_role_id), preview_id),
    }
}

fn is_transfer_step(step: PageStep) -> bool {
    matches!(
        step,
        PageStep::TransferSelect | PageStep::TransferTarget | PageStep::TransferPreview
    )
}

/// 清空当前转交流程并递增流程 epoch，使旧加载/确认/重查响应被丢弃。
fn reset_transfer_flow(mut ts: TransferSignals) {
    ts.candidates.set(None);
    ts.candidates_loading.set(false);
    ts.targets.set(Vec::new());
    ts.targets_loading.set(false);
    ts.target.set(None);
    ts.preview.set(None);
    ts.preview_loading.set(false);
    ts.selected.set(Vec::new());
    ts.error.set(None);
    ts.writing.set(false);
    ts.result_pending.set(false);
    ts.rechecking.set(false);
    ts.flow_token.set(None);
    let epoch = memory_ui::next_page_epoch(ts.epoch());
    ts.epoch.set(epoch);
}

/// 流程内取消：不写数据，丢弃流程与响应，焦点回入口（不可用回标题）。
fn cancel_transfer_flow(
    mut ts: TransferSignals,
    mut step: Signal<PageStep>,
    mut pending_focus: Signal<Option<FocusTarget>>,
    mut suppress_title_focus: Signal<bool>,
    entry_available: bool,
    snapshot: Signal<ChatSnapshot>,
) {
    let target_id = (ts.target)().map(|target| target.role_id);
    let preview_id = (ts.preview)().map(|preview| preview.preview_id);
    let token = snapshot_token(&snapshot.peek());
    apply_transfer_discard(
        token,
        memory_ui::transfer_discard_plan(step(), target_id, preview_id),
    );
    reset_transfer_flow(ts);
    ts.banner_error.set(None);
    step.set(PageStep::Main);
    if entry_available {
        pending_focus.set(Some(FocusTarget::TransferEntry));
        suppress_title_focus.set(true);
    } else {
        pending_focus.set(None);
        suppress_title_focus.set(false);
    }
}

/// 转交入口当前是否可用（焦点回入口或标题的判定与 gate 一致）。
fn transfer_entry_available(
    snapshot: &ChatSnapshot,
    view: Option<&MemoryView>,
    saving: bool,
    needs_recheck: bool,
) -> bool {
    let memory_ready = snapshot.memory_availability == MemoryAvailability::Ready
        && view.is_some_and(|value| value.memory_availability == MemoryAvailability::Ready);
    memory_ui::transfer_entry_gate(TransferEntryGateInput {
        memory_ready,
        transferable_count: view.map(|value| value.transferable_count).unwrap_or(0),
        organizing: snapshot.organizing_role_id.is_some(),
        request_in_flight: snapshot.in_flight_role_id.is_some(),
        clear_locked: snapshot.clear_locks_chat(),
        saving,
        needs_recheck,
    })
    .enabled
}

/// 转交流程遇到令牌失效/清除/不可用/未核实：丢弃旧预览与步骤，回到记忆主页并提示。
fn abort_transfer_to_main(
    mut ts: TransferSignals,
    mut step: Signal<PageStep>,
    mut refresh: Signal<u64>,
    text: String,
) {
    let target_id = (ts.target)().map(|target| target.role_id);
    let preview_id = (ts.preview)().map(|preview| preview.preview_id);
    if let Some(token) = ts.flow_token() {
        apply_transfer_discard(
            token,
            memory_ui::transfer_discard_plan(step(), target_id, preview_id),
        );
    }
    reset_transfer_flow(ts);
    ts.banner_error.set(Some(text));
    ts.error.set(None);
    step.set(PageStep::Main);
    refresh.set(refresh() + 1);
}

fn fetch_transfer_candidates(
    token: MemoryScopeToken,
    preserve_selection: bool,
    mut ts: TransferSignals,
    step: Signal<PageStep>,
    refresh: Signal<u64>,
) {
    let epoch = memory_ui::next_page_epoch(ts.epoch());
    ts.epoch.set(epoch);
    ts.candidates_loading.set(true);
    ts.candidates.set(None);
    if !preserve_selection {
        ts.selected.set(Vec::new());
    }
    let rx = request_memory_transfer_candidates(token);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => TransferCandidatesOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, ts.epoch()) {
            return;
        }
        ts.candidates_loading.set(false);
        match outcome {
            TransferCandidatesOutcome::Candidates {
                token: outcome_token,
                candidates,
                ..
            } => {
                if ts.flow_token() != Some(outcome_token) {
                    abort_transfer_to_main(
                        ts,
                        step,
                        refresh,
                        memory_ui::MEMORY_STALE_TEXT.to_string(),
                    );
                    return;
                }
                if preserve_selection {
                    let valid: Vec<String> = candidates
                        .iter()
                        .map(|candidate| candidate.entry.id.clone())
                        .collect();
                    let mut selected = ts.selected();
                    selected.retain(|id| valid.contains(id));
                    ts.selected.set(selected);
                }
                ts.candidates.set(Some(candidates));
            }
            TransferCandidatesOutcome::Stale => {
                abort_transfer_to_main(ts, step, refresh, memory_ui::MEMORY_STALE_TEXT.to_string())
            }
            TransferCandidatesOutcome::ClearInProgress => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::ORGANIZE_CLEARING_TEXT.to_string(),
            ),
            TransferCandidatesOutcome::Busy => {
                ts.error
                    .set(Some("当前有其他操作进行中，请稍后重试".to_string()));
            }
            TransferCandidatesOutcome::Unavailable => {
                abort_transfer_to_main(ts, step, refresh, "无法读取记忆，暂时不能转交".to_string())
            }
            TransferCandidatesOutcome::Unverified => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::PENDING_VERIFICATION_TEXT.to_string(),
            ),
        }
    });
}

fn fetch_transfer_targets(
    token: MemoryScopeToken,
    entry_ids: Vec<String>,
    mut ts: TransferSignals,
    mut step: Signal<PageStep>,
    refresh: Signal<u64>,
) {
    let epoch = memory_ui::next_page_epoch(ts.epoch());
    ts.epoch.set(epoch);
    ts.targets_loading.set(true);
    ts.targets.set(Vec::new());
    ts.target.set(None);
    ts.preview.set(None);
    ts.preview_loading.set(false);
    ts.result_pending.set(false);
    let rx = request_memory_transfer_targets(token, entry_ids);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => TransferTargetsOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, ts.epoch()) {
            return;
        }
        ts.targets_loading.set(false);
        match outcome {
            TransferTargetsOutcome::Targets {
                token: outcome_token,
                targets,
            } => {
                if ts.flow_token() != Some(outcome_token) {
                    abort_transfer_to_main(
                        ts,
                        step,
                        refresh,
                        memory_ui::MEMORY_STALE_TEXT.to_string(),
                    );
                    return;
                }
                ts.targets.set(targets);
            }
            TransferTargetsOutcome::Stale => {
                abort_transfer_to_main(ts, step, refresh, memory_ui::MEMORY_STALE_TEXT.to_string())
            }
            TransferTargetsOutcome::ClearInProgress => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::ORGANIZE_CLEARING_TEXT.to_string(),
            ),
            TransferTargetsOutcome::Busy => {
                ts.error
                    .set(Some("当前有其他操作进行中，请稍后重试".to_string()));
            }
            TransferTargetsOutcome::Unavailable => {
                abort_transfer_to_main(ts, step, refresh, "无法读取记忆，暂时不能转交".to_string())
            }
            TransferTargetsOutcome::Unverified => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::PENDING_VERIFICATION_TEXT.to_string(),
            ),
            TransferTargetsOutcome::InvalidSelection => {
                ts.error.set(Some(
                    memory_ui::transfer_load_error_text(TransferLoadError::InvalidSelection)
                        .to_string(),
                ));
                ts.target.set(None);
                ts.preview.set(None);
                step.set(PageStep::TransferSelect);
                let current_token = ts.flow_token().unwrap_or(token);
                fetch_transfer_candidates(current_token, true, ts, step, refresh);
            }
        }
    });
}

fn fetch_transfer_preview(
    token: MemoryScopeToken,
    entry_ids: Vec<String>,
    target_role_id: u64,
    mut ts: TransferSignals,
    mut step: Signal<PageStep>,
    refresh: Signal<u64>,
) {
    let epoch = memory_ui::next_page_epoch(ts.epoch());
    ts.epoch.set(epoch);
    ts.preview_loading.set(true);
    ts.preview.set(None);
    ts.result_pending.set(false);
    step.set(PageStep::TransferTarget);
    let rx = request_memory_transfer_preview(token, entry_ids, target_role_id);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => TransferPreviewOutcome::Busy,
        };
        let current_epoch = ts.epoch();
        if !memory_ui::response_is_current(epoch, current_epoch) {
            // 迟到预览响应：始终按该响应自己的 (target, preview_id) 精确清理；
            // 同目标已有 P2 时控制器按 id 匹配为 no-op，不会误删 P2。
            if let TransferPreviewOutcome::Preview(value) = outcome {
                if let Some((target, preview_id)) = memory_ui::transfer_late_preview_discard(
                    epoch,
                    current_epoch,
                    value.target_role_id,
                    value.preview_id,
                ) {
                    discard_transfer_previews(value.token, Some(target), Some(preview_id));
                }
            }
            return;
        }
        ts.preview_loading.set(false);
        match outcome {
            TransferPreviewOutcome::Preview(value) => {
                if ts.flow_token() != Some(value.token) {
                    discard_transfer_previews(
                        value.token,
                        Some(value.target_role_id),
                        Some(value.preview_id),
                    );
                    abort_transfer_to_main(
                        ts,
                        step,
                        refresh,
                        memory_ui::MEMORY_STALE_TEXT.to_string(),
                    );
                    return;
                }
                ts.error.set(None);
                ts.preview.set(Some(value));
                step.set(PageStep::TransferPreview);
            }
            TransferPreviewOutcome::Rejected(rejection) => {
                ts.error.set(Some(
                    memory_ui::transfer_preview_rejection_text(rejection).to_string(),
                ));
                let current_token = ts.flow_token().unwrap_or(token);
                match rejection {
                    TransferPreviewRejection::InvalidSelection => {
                        ts.target.set(None);
                        ts.preview.set(None);
                        step.set(PageStep::TransferSelect);
                        fetch_transfer_candidates(current_token, true, ts, step, refresh);
                    }
                    TransferPreviewRejection::TargetInvalid => {
                        ts.target.set(None);
                        ts.preview.set(None);
                        step.set(PageStep::TransferTarget);
                        let selected = ts.selected();
                        fetch_transfer_targets(current_token, selected, ts, step, refresh);
                    }
                    TransferPreviewRejection::Storage => {}
                }
            }
            TransferPreviewOutcome::Stale => {
                abort_transfer_to_main(ts, step, refresh, memory_ui::MEMORY_STALE_TEXT.to_string())
            }
            TransferPreviewOutcome::ClearInProgress => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::ORGANIZE_CLEARING_TEXT.to_string(),
            ),
            TransferPreviewOutcome::Busy => {
                ts.error
                    .set(Some("当前有其他操作进行中，请稍后重试".to_string()));
            }
            TransferPreviewOutcome::Unavailable => {
                abort_transfer_to_main(ts, step, refresh, "无法读取记忆，暂时不能转交".to_string())
            }
            TransferPreviewOutcome::Unverified => abort_transfer_to_main(
                ts,
                step,
                refresh,
                memory_ui::PENDING_VERIFICATION_TEXT.to_string(),
            ),
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn recheck_transfer_pending_result(
    token: MemoryScopeToken,
    target_role_id: u64,
    preview_id: u64,
    source_name: String,
    item_count: usize,
    mut ts: TransferSignals,
    mut step: Signal<PageStep>,
    mut refresh: Signal<u64>,
    mut announcement: Signal<Option<String>>,
    mut pending_focus_after_view: Signal<Option<FocusTarget>>,
    mut suppress_title_focus: Signal<bool>,
) {
    if ts.rechecking() {
        return;
    }
    ts.rechecking.set(true);
    ts.error.set(None);
    let epoch = ts.epoch();
    let rx = request_memory_transfer_recheck(token, target_role_id);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => TransferRecheckOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, ts.epoch()) {
            return;
        }
        ts.rechecking.set(false);
        let result = match outcome {
            TransferRecheckOutcome::Saved {
                target_role_name,
                count,
                ..
            } => TransferRecheckResult::Saved {
                target: target_role_name,
                count,
            },
            TransferRecheckOutcome::NotSaved {
                target_role_name,
                retryable,
                ..
            } => TransferRecheckResult::NotSaved {
                target: target_role_name,
                retryable,
            },
            TransferRecheckOutcome::StillPending {
                target_role_name, ..
            } => TransferRecheckResult::StillPending {
                target: target_role_name,
                count: item_count,
            },
            TransferRecheckOutcome::Stale => TransferRecheckResult::Stale,
            TransferRecheckOutcome::ClearInProgress => TransferRecheckResult::ClearInProgress,
            TransferRecheckOutcome::Busy => TransferRecheckResult::Busy,
            TransferRecheckOutcome::NothingPending => TransferRecheckResult::NothingPending,
        };
        let effect = memory_ui::transfer_recheck_effect(result, &source_name);
        let action = effect.action;
        let message = effect.text;
        if let Some(text) = message.clone() {
            ts.error.set(Some(text));
        }
        match action {
            TransferRecheckAction::Resolved => {
                reset_transfer_flow(ts);
                ts.banner_error.set(None);
                step.set(PageStep::Main);
                announcement.set(effect.announcement);
                pending_focus_after_view.set(Some(FocusTarget::TransferEntry));
                suppress_title_focus.set(true);
                refresh.set(refresh() + 1);
            }
            TransferRecheckAction::Retry => {
                // 仅当控制器标记 retryable 才保留同一预览供重试。
                ts.result_pending.set(false);
            }
            TransferRecheckAction::StillPending => {
                ts.result_pending.set(true);
            }
            TransferRecheckAction::Reload => {
                discard_transfer_previews(token, Some(target_role_id), Some(preview_id));
                reset_transfer_flow(ts);
                ts.banner_error.set(Some(
                    message.unwrap_or_else(|| memory_ui::MEMORY_STALE_TEXT.to_string()),
                ));
                pending_focus_after_view.set(None);
                suppress_title_focus.set(false);
                step.set(PageStep::Main);
                refresh.set(refresh() + 1);
            }
        }
    });
}

fn start_banner_transfer_recheck(
    token: MemoryScopeToken,
    pending: TransferPendingView,
    side: TransferRecheckSide,
    mut ts: TransferSignals,
    mut announcement: Signal<Option<String>>,
    mut refresh: Signal<u64>,
) {
    if ts.rechecking() {
        return;
    }
    ts.rechecking.set(true);
    ts.banner_error.set(None);
    let epoch = ts.epoch();
    let target_role_id = pending.target_role_id;
    let pending_count = pending.count;
    let source_name = pending.source_role_name.clone();
    let rx = request_memory_transfer_recheck(token, target_role_id);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => TransferRecheckOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, ts.epoch()) {
            return;
        }
        ts.rechecking.set(false);
        let result = match outcome {
            TransferRecheckOutcome::Saved {
                target_role_name,
                count,
                ..
            } => TransferRecheckResult::Saved {
                target: target_role_name,
                count,
            },
            TransferRecheckOutcome::NotSaved {
                target_role_name,
                retryable,
                ..
            } => TransferRecheckResult::NotSaved {
                target: target_role_name,
                retryable,
            },
            TransferRecheckOutcome::StillPending {
                target_role_name, ..
            } => TransferRecheckResult::StillPending {
                target: target_role_name,
                count: pending_count,
            },
            TransferRecheckOutcome::Stale => TransferRecheckResult::Stale,
            TransferRecheckOutcome::ClearInProgress => TransferRecheckResult::ClearInProgress,
            TransferRecheckOutcome::Busy => TransferRecheckResult::Busy,
            TransferRecheckOutcome::NothingPending => TransferRecheckResult::NothingPending,
        };
        let effect = memory_ui::transfer_banner_recheck_effect(result, side, &source_name);
        match effect.action {
            TransferRecheckAction::Resolved => {
                ts.banner_error.set(None);
                announcement.set(effect.announcement);
                refresh.set(refresh() + 1);
            }
            TransferRecheckAction::Retry | TransferRecheckAction::Reload => {
                ts.banner_error.set(effect.text);
                refresh.set(refresh() + 1);
            }
            TransferRecheckAction::StillPending => {
                ts.banner_error.set(effect.text);
            }
        }
    });
}

/// 目标页待核实 banner 重查：走 request_memory_recheck，同时分别处理原生 resolution
/// 与转入 transfer_resolution，避免原生 pending 与转入 pending 并存时卡住一方。
fn start_target_banner_recheck(
    token: MemoryScopeToken,
    pending: TransferPendingView,
    side: TransferRecheckSide,
    mut ts: TransferSignals,
    mut announcement: Signal<Option<String>>,
    mut refresh: Signal<u64>,
) {
    if ts.rechecking() {
        return;
    }
    ts.rechecking.set(true);
    ts.banner_error.set(None);
    let epoch = ts.epoch();
    let source_name = pending.source_role_name.clone();
    let target_name = pending.target_role_name.clone();
    let pending_count = pending.count;
    let rx = request_memory_recheck(token);
    spawn(async move {
        let outcome = match rx.await {
            Ok(outcome) => outcome,
            Err(_) => MemoryRecheckOutcome::Busy,
        };
        if !memory_ui::response_is_current(epoch, ts.epoch()) {
            return;
        }
        ts.rechecking.set(false);
        match outcome {
            MemoryRecheckOutcome::Rechecked {
                memory_availability,
                resolution,
                transfer_resolution,
                ..
            } => {
                let mut announcements: Vec<String> = Vec::new();
                let mut errors: Vec<String> = Vec::new();
                match resolution {
                    Some(MemoryResolution::Saved) => {
                        announcements.push(memory_ui::MEMORY_UPDATED_ANNOUNCEMENT.to_string());
                    }
                    Some(MemoryResolution::NotSaved) => {
                        errors.push(memory_ui::MEMORY_CHANGE_NOT_SAVED_TEXT.to_string());
                    }
                    None => {}
                }
                match transfer_resolution {
                    Some(MemoryResolution::Saved) => match side {
                        TransferRecheckSide::TargetAppend => announcements.push(
                            memory_ui::transfer_pending_in_saved_text(&source_name, pending_count),
                        ),
                        TransferRecheckSide::TargetCorrection => {
                            announcements.push(memory_ui::MEMORY_UPDATED_ANNOUNCEMENT.to_string());
                        }
                        TransferRecheckSide::Source => {
                            announcements.push(memory_ui::transfer_pending_in_saved_text(
                                &source_name,
                                pending_count,
                            ));
                        }
                    },
                    Some(MemoryResolution::NotSaved) => match side {
                        TransferRecheckSide::TargetAppend => errors.push(
                            memory_ui::transfer_pending_in_not_saved_text(&source_name, false),
                        ),
                        TransferRecheckSide::TargetCorrection => {
                            errors.push(memory_ui::CORRECTION_FAILED_TEXT.to_string());
                        }
                        TransferRecheckSide::Source => errors.push(
                            memory_ui::transfer_pending_in_not_saved_text(&source_name, false),
                        ),
                    },
                    None => {}
                }
                let (combined_announcement, combined_error) =
                    memory_ui::combine_recheck_messages(&announcements, &errors);
                if combined_announcement.is_some() {
                    announcement.set(combined_announcement);
                }
                ts.banner_error.set(combined_error);
                if resolution.is_some() || transfer_resolution.is_some() {
                    refresh.set(refresh() + 1);
                } else if memory_availability == MemoryAvailability::Ready {
                    // 待核实已不存在（例如目标已清除/已处理）：清掉旧提示并刷新。
                    ts.banner_error.set(None);
                    refresh.set(refresh() + 1);
                } else {
                    let text = match side {
                        TransferRecheckSide::TargetAppend => {
                            memory_ui::transfer_pending_in_text(&source_name, pending_count)
                        }
                        TransferRecheckSide::TargetCorrection => {
                            memory_ui::transfer_pending_correction_text().to_string()
                        }
                        TransferRecheckSide::Source => {
                            memory_ui::transfer_pending_out_text(&target_name, pending_count)
                        }
                    };
                    ts.banner_error.set(Some(text));
                }
            }
            MemoryRecheckOutcome::Stale => {
                ts.banner_error
                    .set(Some(memory_ui::MEMORY_STALE_TEXT.to_string()));
                refresh.set(refresh() + 1);
            }
            MemoryRecheckOutcome::ClearInProgress => {
                ts.banner_error
                    .set(Some(memory_ui::ORGANIZE_CLEARING_TEXT.to_string()));
                refresh.set(refresh() + 1);
            }
            MemoryRecheckOutcome::Busy => {
                ts.banner_error
                    .set(Some("当前无法重新检查，请稍后重试".to_string()));
            }
        }
    });
}

fn avatar_glyph(avatar: Avatar) -> &'static str {
    match avatar {
        Avatar::Sun => "☀",
        Avatar::Moon => "☾",
        Avatar::Leaf => "❧",
        Avatar::Star => "★",
    }
}

fn chevron(down: bool, class: &'static str) -> Element {
    rsx! {
        svg {
            class: "{class}",
            view_box: "0 0 24 24",
            width: "24",
            height: "24",
            fill: "none",
            stroke: "currentColor",
            stroke_width: "2",
            stroke_linecap: "round",
            stroke_linejoin: "round",
            "aria-hidden": "true",
            if down {
                path { d: "M6 9l6 6 6-6" }
            } else {
                path { d: "M6 15l6-9 6 9" }
            }
        }
    }
}

fn entry_card<F: FnMut() + 'static>(
    entry: &MemoryEntryView,
    allow_correct: bool,
    mut pending_focus: Signal<Option<FocusTarget>>,
    mut on_correct: F,
) -> Element {
    let removed = entry.state == MemoryState::Removed;
    let retracted = entry.state == MemoryState::Retracted;
    let participants = entry.participants.join("、");
    let state_class = if retracted || removed {
        "memory-badge memory-badge-state memory-badge-corrected"
    } else {
        "memory-badge memory-badge-state"
    };
    let title = entry.title.clone();
    let body = entry.body.clone();
    let time = entry.time.clone();
    let id = entry.id.clone();
    let source_label = entry.source_label.clone();
    let kind_label = entry.kind.label();
    let state_label = entry.state.label();
    let focus_entry_id = entry.id.clone();
    rsx! {
        article { class: "memory-card",
            div { class: "memory-card-head",
                if !removed {
                    h3 { class: "memory-card-title", "{title}" }
                }
                if allow_correct {
                    button {
                        class: "text-button memory-correct-button",
                        r#type: "button",
                        onmounted: move |event| {
                            if pending_focus().as_ref()
                                == Some(&FocusTarget::EntryAction(focus_entry_id.clone()))
                            {
                                pending_focus.set(None);
                                focus_element(event.data());
                            }
                        },
                        onclick: move |_| on_correct(),
                        "纠正"
                    }
                }
            }
            div { class: "memory-badges",
                span { class: "memory-badge memory-badge-kind", "{kind_label}" }
                span { class: "{state_class}", "{state_label}" }
            }
            if retracted {
                p { class: "memory-corrected-note", "之前记错了，不再作为事实" }
            }
            if removed {
                p { class: "memory-meta", "已移除记录，不保留原文" }
                p { class: "memory-meta", "编号：{id}" }
                p { class: "memory-meta", "移除时间：{time}" }
                p { class: "memory-source", "来源：{source_label}" }
            } else {
                if !participants.is_empty() {
                    p { class: "memory-meta", "参与者：{participants}" }
                }
                p { class: "memory-meta", "时间：{time}" }
                if !body.is_empty() {
                    p { class: "memory-body", "{body}" }
                }
                p { class: "memory-source", "来源：{source_label}" }
            }
        }
    }
}

/// 目标页的转交副本卡片：显示来源链与来源可确认性；不显示内部 id、role_ref、批次或路径。
fn transfer_copy_card<F: FnMut() + 'static>(
    copy: &TransferCopyView,
    allow_correct: bool,
    mut pending_focus: Signal<Option<FocusTarget>>,
    mut on_correct: F,
) -> Element {
    let entry = &copy.entry;
    let removed = entry.state == MemoryState::Removed;
    let retracted = entry.state == MemoryState::Retracted;
    let title = entry.title.clone();
    let body = entry.body.clone();
    let time = entry.time.clone();
    let recorded_at = entry.recorded_at.clone();
    let participants = entry.participants.join("、");
    let tags = entry.tags.join("、");
    let source_label = entry.source_label.clone();
    let kind_label = entry.kind.label();
    let state_label = memory_ui::transfer_state_label(entry.state);
    let source_verified =
        memory_ui::transfer_copy_verified_text(entry.source_verified, copy.origin_valid);
    let origin_lines = memory_ui::transfer_origin_lines(&copy.origin);
    let notices = memory_ui::transfer_source_notices(entry.source_verified, copy.origin_valid);
    let focus_entry_id = entry.id.clone();
    let state_class = if retracted || removed {
        "memory-badge memory-badge-state memory-badge-corrected"
    } else {
        "memory-badge memory-badge-state"
    };
    rsx! {
        article { class: "memory-card memory-transfer-card",
            div { class: "memory-card-head",
                if !removed {
                    h3 { class: "memory-card-title", "{title}" }
                }
                if allow_correct {
                    button {
                        class: "text-button memory-correct-button",
                        r#type: "button",
                        onmounted: move |event| {
                            if pending_focus().as_ref()
                                == Some(&FocusTarget::EntryAction(focus_entry_id.clone()))
                            {
                                pending_focus.set(None);
                                focus_element(event.data());
                            }
                        },
                        onclick: move |_| on_correct(),
                        "纠正"
                    }
                }
            }
            div { class: "memory-badges",
                span { class: "memory-badge memory-badge-kind", "{kind_label}" }
                span { class: "{state_class}", "{state_label}" }
            }
            if removed {
                p { class: "memory-corrected-note", "已移除记录，不保留原文" }
                p { class: "memory-meta", "时间：{time}" }
            } else {
                if retracted {
                    p { class: "memory-corrected-note", "之前记错了，不再作为事实" }
                }
                if !participants.is_empty() {
                    p { class: "memory-meta", "参与者：{participants}" }
                }
                p { class: "memory-meta", "时间：{time}" }
                if !recorded_at.is_empty() {
                    p { class: "memory-meta", "记录时间：{recorded_at}" }
                }
                if !tags.is_empty() {
                    p { class: "memory-meta", "标签：{tags}" }
                }
                if !body.is_empty() {
                    p { class: "memory-body", "{body}" }
                }
            }
            p { class: "memory-source", "来源：{source_label}" }
            p { class: "memory-meta", "{source_verified}" }
            for notice in notices {
                p { class: "memory-origin-notice", "{notice}" }
            }
            div { class: "memory-origin",
                {origin_lines.into_iter().map(|line| rsx! { p { class: "memory-meta memory-origin-line", "{line}" } })}
            }
        }
    }
}

/// 角色记忆页：只读查看、页内纠正、整理确认/进度与整理结果提案。
#[component]
pub fn MemoryPage(
    snapshot: Signal<ChatSnapshot>,
    back_request: Signal<u64>,
    on_close: EventHandler<()>,
) -> Element {
    let mut view = use_signal(|| Option::<MemoryView>::None);
    let mut view_loading = use_signal(|| true);
    let mut view_error = use_signal(|| Option::<&'static str>::None);
    let mut page_error = use_signal(|| Option::<&'static str>::None);
    let mut announcement = use_signal(|| Option::<String>::None);
    let mut needs_recheck = use_signal(|| false);
    let rechecking = use_signal(|| false);
    let mut step = use_signal(|| PageStep::Main);
    let mut expanded_topic = use_signal(|| Option::<String>::None);
    let mut detail_entries = use_signal(Vec::<MemoryEntryView>::new);
    let mut detail_loading = use_signal(|| false);
    let mut detail_error = use_signal(|| Option::<&'static str>::None);
    let mut detail_epoch = use_signal(|| 1u64);
    let mut corrected_open = use_signal(|| false);
    let mut correct_target = use_signal(|| Option::<MemoryEntryView>::None);
    let mut correction_kind = use_signal(|| CorrectionKind::Mistaken);
    let mut correction_text = use_signal(String::new);
    let mut correction_end_time = use_signal(String::new);
    let mut correction_time_unknown = use_signal(|| false);
    let mut correction_error = use_signal(|| Option::<&'static str>::None);
    let mut correcting = use_signal(|| false);
    let mut preview = use_signal(|| Option::<MemoryOrganizePreview>::None);
    let preview_loading = use_signal(|| false);
    let mut show_request_body = use_signal(|| false);
    let mut starting = use_signal(|| false);
    let mut after_organize = use_signal(|| false);
    let mut proposal = use_signal(|| Option::<MemoryProposalView>::None);
    let mut selection = use_signal(Vec::<usize>::new);
    let mut proposal_error = use_signal(|| Option::<&'static str>::None);
    let mut proposal_saving = use_signal(|| false);
    let mut proposal_show_body = use_signal(|| false);
    let mut proposal_epoch = use_signal(|| 1u64);
    let mut refresh = use_signal(|| 0u64);
    let mut view_epoch = use_signal(|| 1u64);
    let mut last_identity = use_signal(|| Option::<(u64, u64, u64)>::None);
    let mut last_view_key = use_signal(|| Option::<ViewKey>::None);
    let mut last_back = use_signal(|| *back_request.peek());
    let mut last_step = use_signal(|| PageStep::Main);
    let mut title_ref = use_signal(|| Option::<Rc<MountedData>>::None);
    let mut pending_focus = use_signal(|| Option::<FocusTarget>::None);
    let mut pending_focus_after_view = use_signal(|| Option::<FocusTarget>::None);
    let mut suppress_title_focus = use_signal(|| false);
    let mut confirm_trigger = use_signal(|| Option::<FocusTarget>::None);
    let mut transfer_corrected_open = use_signal(|| false);
    let mut ts = TransferSignals {
        candidates: use_signal(|| Option::<Vec<TransferCandidateView>>::None),
        candidates_loading: use_signal(|| false),
        targets: use_signal(Vec::<TransferTargetView>::new),
        targets_loading: use_signal(|| false),
        target: use_signal(|| Option::<TransferTargetView>::None),
        preview: use_signal(|| Option::<TransferPreview>::None),
        preview_loading: use_signal(|| false),
        selected: use_signal(Vec::<String>::new),
        error: use_signal(|| Option::<String>::None),
        banner_error: use_signal(|| Option::<String>::None),
        writing: use_signal(|| false),
        result_pending: use_signal(|| false),
        rechecking: use_signal(|| false),
        flow_token: use_signal(|| Option::<MemoryScopeToken>::None),
        epoch: use_signal(|| 1u64),
    };
    let mut preview_session_ready = use_signal(|| false);
    let discard_token_holder = use_hook(|| Rc::new(Cell::new(Option::<MemoryScopeToken>::None)));
    let drop_discard_token = discard_token_holder.clone();
    use_drop(move || {
        if let Some(token) = drop_discard_token.get() {
            discard_transfer_previews(token, None, None);
        }
    });

    let window = dioxus::mobile::use_window();

    // 挂载/角色重建：先清理当前角色残留的全部转交预览，再允许发起新的转交流程。
    use_effect(move || {
        if preview_session_ready() {
            return;
        }
        let snap = snapshot();
        if snap.role_loading {
            return;
        }
        let token = snapshot_token(&snap);
        discard_transfer_previews(token, None, None);
        preview_session_ready.set(true);
    });

    // 读取记忆视图：按角色/时间线/清除代次/记忆修订号/快照忙碌与整理代次刷新；
    // 旧角色内容与旧响应由身份重置与页面 epoch 丢弃。
    let view_token_holder = discard_token_holder.clone();
    use_effect(move || {
        let snap = snapshot();
        let identity = (
            snap.selected_role_id,
            snap.timeline_generation,
            snap.clear_generation,
        );
        let key = ViewKey {
            role_id: snap.selected_role_id,
            timeline_generation: snap.timeline_generation,
            clear_generation: snap.clear_generation,
            memory_revision: snap.memory_revision,
            refresh: refresh(),
            role_loading: snap.role_loading,
            clear_locked: snap.clear_locks_chat(),
            organizing_role_id: snap.organizing_role_id,
            memory_extraction_revision: snap.memory_extraction_revision,
            proposal_pending: snap.memory_proposal_pending,
            memory_availability: snap.memory_availability,
        };
        if last_view_key() == Some(key) {
            return;
        }
        let token = snapshot_token(&snap);
        view_token_holder.set(Some(token));
        let identity_changed = last_identity() != Some(identity);
        let availability = match snap.memory_availability {
            MemoryAvailability::Ready => memory_ui::Availability::Ready,
            MemoryAvailability::Unavailable => memory_ui::Availability::Unavailable,
            MemoryAvailability::Unverified => memory_ui::Availability::Unverified,
        };
        // 身份变化时重置页面；记忆不可用/未核实时只清空旧视图正文，
        // 保留正在纠正/提案面板里的输入与重新检查入口（核实前不关闭页面）。
        let stale_view = memory_ui::should_clear_stale_view(availability);
        last_identity.set(Some(identity));
        last_view_key.set(Some(key));
        if identity_changed {
            step.set(PageStep::Main);
            correct_target.set(None);
            preview.set(None);
            proposal.set(None);
            selection.set(Vec::new());
            expanded_topic.set(None);
            detail_entries.set(Vec::new());
            detail_error.set(None);
            detail_loading.set(false);
            detail_epoch.set(memory_ui::next_page_epoch(detail_epoch()));
            proposal_epoch.set(memory_ui::next_page_epoch(proposal_epoch()));
            page_error.set(None);
            correction_error.set(None);
            proposal_error.set(None);
            announcement.set(None);
            needs_recheck.set(false);
            corrected_open.set(false);
            view.set(None);
            after_organize.set(false);
            pending_focus.set(None);
            pending_focus_after_view.set(None);
            suppress_title_focus.set(false);
            confirm_trigger.set(None);
            transfer_corrected_open.set(false);
            reset_transfer_flow(ts);
            ts.banner_error.set(None);
            preview_session_ready.set(false);
            apply_transfer_discard(token, transfer_leave_discard_plan());
        } else if stale_view {
            view.set(None);
            if is_transfer_step(step()) && !ts.result_pending() {
                // 待核实/不可用/未核实：旧预览与旧步骤作废，回到主页显示状态与重查。
                apply_transfer_discard(token, transfer_leave_discard_plan());
                reset_transfer_flow(ts);
                ts.banner_error.set(None);
                step.set(PageStep::Main);
                pending_focus.set(None);
                pending_focus_after_view.set(None);
                suppress_title_focus.set(false);
            }
        }
        let epoch = memory_ui::next_page_epoch(view_epoch());
        view_epoch.set(epoch);
        view_loading.set(true);
        view_error.set(None);
        if snap.role_loading {
            return;
        }
        if snap.clear_locks_chat() && is_transfer_step(step()) {
            // 清除中：旧流程/旧预览立即作废（pending 由控制器保留/作废，不复活旧预览）。
            apply_transfer_discard(token, transfer_leave_discard_plan());
            reset_transfer_flow(ts);
            ts.banner_error.set(None);
            step.set(PageStep::Main);
            pending_focus.set(None);
            pending_focus_after_view.set(None);
            suppress_title_focus.set(false);
        }
        if snap.clear_locks_chat() {
            view_loading.set(false);
            view_error.set(Some(memory_ui::ORGANIZE_CLEARING_TEXT));
            return;
        }
        if is_transfer_step(step())
            && memory_ui::should_drop_transfer_flow(ts.flow_token(), token, ts.result_pending())
        {
            // 令牌变化（清除/修订号/角色代次）：旧预览、已选与旧响应全部作废。
            apply_transfer_discard(token, transfer_leave_discard_plan());
            reset_transfer_flow(ts);
            ts.banner_error
                .set(Some(memory_ui::TRANSFER_STALE_FLOW_TEXT.to_string()));
            step.set(PageStep::Main);
            pending_focus.set(None);
            pending_focus_after_view.set(None);
            suppress_title_focus.set(false);
        }
        let rx = request_memory_view(token);
        spawn(async move {
            let outcome = match rx.await {
                Ok(outcome) => outcome,
                Err(_) => MemoryViewOutcome::Busy,
            };
            if !memory_ui::response_is_current(epoch, view_epoch()) {
                return;
            }
            view_loading.set(false);
            match outcome {
                MemoryViewOutcome::View(value) => {
                    view_error.set(None);
                    let organizing = value.organizing;
                    let proposal_pending = value.proposal_pending;
                    let view_token = value.token;
                    let transfer_entry_open = value.memory_availability
                        == MemoryAvailability::Ready
                        && value.transferable_count > 0
                        && !value.organizing;
                    let flow_dropped = is_transfer_step(step())
                        && !ts.result_pending()
                        && (value.memory_availability != MemoryAvailability::Ready
                            || memory_ui::should_drop_transfer_flow(
                                ts.flow_token(),
                                value.token,
                                false,
                            ));
                    view.set(Some(value));
                    if flow_dropped {
                        apply_transfer_discard(view_token, transfer_leave_discard_plan());
                        reset_transfer_flow(ts);
                        ts.banner_error
                            .set(Some(memory_ui::TRANSFER_STALE_FLOW_TEXT.to_string()));
                        step.set(PageStep::Main);
                        pending_focus.set(None);
                        pending_focus_after_view.set(None);
                        suppress_title_focus.set(false);
                    } else if let Some(target) = pending_focus_after_view() {
                        pending_focus_after_view.set(None);
                        if target == FocusTarget::TransferEntry {
                            if transfer_entry_open {
                                pending_focus.set(Some(target));
                            } else {
                                // 转交入口不可用时回记忆页标题。
                                pending_focus.set(None);
                                suppress_title_focus.set(false);
                                let title = {
                                    let guard = title_ref.peek();
                                    (*guard).clone()
                                };
                                if let Some(title) = title {
                                    focus_element(title);
                                }
                            }
                        } else {
                            pending_focus.set(Some(target));
                        }
                    }
                    if expanded_topic().is_some() {
                        // 视图刷新后重新读取展开主题的明细，避免展示旧状态。
                        detail_entries.set(Vec::new());
                    }
                    if after_organize() && !organizing {
                        after_organize.set(false);
                        step.set(PageStep::Main);
                        if proposal_pending {
                            fetch_proposal(
                                view_token,
                                proposal,
                                selection,
                                step,
                                page_error,
                                refresh,
                                proposal_epoch,
                            );
                        }
                    } else if step() == PageStep::Progress && !organizing {
                        step.set(PageStep::Main);
                    }
                }
                MemoryViewOutcome::Stale => {
                    view_error.set(Some(memory_ui::MEMORY_STALE_TEXT));
                }
                MemoryViewOutcome::Busy => {
                    view_error.set(Some(memory_ui::ORGANIZE_BUSY_TEXT));
                }
                MemoryViewOutcome::ClearInProgress => {
                    view_error.set(Some(memory_ui::ORGANIZE_CLEARING_TEXT));
                }
            }
        });
    });

    // 焦点要回到某条目时，若该条目因核心整理被移到未展开的主题，自动展开并读取明细；
    // 条目按钮挂载后由 onmounted 取回焦点。
    use_effect(move || {
        let Some(FocusTarget::EntryAction(entry_id)) = pending_focus() else {
            return;
        };
        if step() != PageStep::Main {
            return;
        }
        let Some(current_view) = view() else {
            return;
        };
        if current_view.core.iter().any(|entry| entry.id == entry_id) {
            return;
        }
        let Some(topic) = current_view
            .topics
            .iter()
            .find(|topic| topic.entries.iter().any(|entry| entry.id == entry_id))
        else {
            return;
        };
        if expanded_topic().as_deref() == Some(topic.topic.as_str()) {
            if detail_loading()
                || detail_error().is_some()
                || detail_entries().iter().any(|entry| entry.id == entry_id)
            {
                return;
            }
        } else {
            expanded_topic.set(Some(topic.topic.clone()));
        }
        let ids = topic.entries.iter().map(|entry| entry.id.clone()).collect();
        fetch_topic_detail(
            ids,
            snapshot,
            view,
            detail_epoch,
            detail_entries,
            detail_loading,
            detail_error,
            page_error,
            refresh,
        );
    });

    // 展开的主题在视图刷新/返回后补读明细；无待恢复焦点时也保持明细最新。
    use_effect(move || {
        if step() != PageStep::Main {
            return;
        }
        let Some(expanded) = expanded_topic() else {
            return;
        };
        if detail_loading() || detail_error().is_some() || !detail_entries().is_empty() {
            return;
        }
        let Some(current_view) = view() else {
            return;
        };
        let Some(topic) = current_view
            .topics
            .iter()
            .find(|topic| topic.topic == expanded)
        else {
            return;
        };
        if topic.entries.is_empty() {
            return;
        }
        let ids = topic.entries.iter().map(|entry| entry.id.clone()).collect();
        fetch_topic_detail(
            ids,
            snapshot,
            view,
            detail_epoch,
            detail_entries,
            detail_loading,
            detail_error,
            page_error,
            refresh,
        );
    });

    // 进入页面/切换步骤后聚焦标题，不自动聚焦或朗读记忆正文。
    use_effect(move || {
        let current = step();
        if last_step() != current {
            last_step.set(current);
            if matches!(current, PageStep::Confirm | PageStep::TransferPreview) {
                return;
            }
            if current == PageStep::Main && suppress_title_focus() {
                suppress_title_focus.set(false);
                return;
            }
            let target = {
                let guard = title_ref.peek();
                (*guard).clone()
            };
            if let Some(target) = target {
                focus_element(target);
            }
        }
    });

    // 系统返回：保存中/发送整理请求在途忽略；整理已受理可返回；
    // 页内子步骤先回记忆页，主页面收键盘后回对话。
    let back_window = window.clone();
    use_effect(move || {
        let request = back_request();
        if request == last_back() {
            return;
        }
        last_back.set(request);
        let snap = snapshot();
        let organizing =
            snap.organizing_role_id.is_some() || view().is_some_and(|view| view.organizing);
        let saving = correcting()
            || proposal_saving()
            || starting()
            || rechecking()
            || ts.writing()
            || ts.rechecking();
        let pending_result = step() == PageStep::TransferPreview && ts.result_pending();
        let decision = back_decision_for(step(), saving, starting(), organizing, pending_result);
        let entry_available =
            transfer_entry_available(&snap, view().as_ref(), saving, needs_recheck())
                && preview_session_ready();
        let discard_token = snapshot_token(&snap);
        run_back(
            decision,
            step,
            correct_target,
            correction_error,
            preview,
            proposal_error,
            page_error,
            needs_recheck,
            view_epoch,
            detail_epoch,
            proposal_epoch,
            confirm_trigger,
            pending_focus,
            suppress_title_focus,
            ts,
            entry_available,
            discard_token,
            on_close,
            || {
                let _ = back_window.webview.evaluate_script(BLUR_INPUT_JS);
            },
        );
        if pending_result && decision != BackDecision::Ignore {
            refresh.set(refresh() + 1);
        }
    });

    let snap = snapshot();
    let role_name = snap
        .settings
        .selected_role()
        .map(|role| role.name.clone())
        .unwrap_or_else(|| "mina".to_string());
    let organizer_name = snap
        .organizing_role_id
        .and_then(|id| {
            snap.settings.summary().and_then(|summary| {
                summary
                    .roles
                    .iter()
                    .find(|role| role.id == id)
                    .map(|role| role.name.clone())
            })
        })
        .unwrap_or_else(|| "其他角色".to_string());
    let view_value = view();
    let step_value = step();
    let organizing_view =
        memory_ui::organizing_view(snap.organizing_role_id, snap.selected_role_id);
    let organizing_any = organizing_view.is_organizing();
    let organizing_current = organizing_view.is_current_role();
    let snapshot_state = match snap.memory_availability {
        MemoryAvailability::Ready => None,
        MemoryAvailability::Unavailable => Some(memory_ui::ViewState::Unavailable),
        MemoryAvailability::Unverified => Some(memory_ui::ViewState::Unverified),
    };
    let view_ready = snapshot_state.is_none()
        && view_value
            .as_ref()
            .is_some_and(|view| view.memory_availability == MemoryAvailability::Ready);
    let proposal_pending = view_value
        .as_ref()
        .is_some_and(|view| view.proposal_pending)
        || snap.memory_proposal_pending;
    let correcting_value = correcting();
    let starting_value = starting();
    let proposal_saving_value = proposal_saving();
    let rechecking_value = rechecking();
    let saving_value =
        correcting_value || proposal_saving_value || starting_value || rechecking_value;
    let locked_back = saving_value || ts.writing() || ts.rechecking();
    let needs_recheck_value = needs_recheck();
    let read_only =
        memory_ui::submission_locked(needs_recheck_value, view_ready, false, organizing_any);
    let correction_allowed = view_ready && !read_only && !proposal_pending && !saving_value;
    let transfer_saving = saving_value || ts.writing() || ts.rechecking();
    let transferable_count = view_value
        .as_ref()
        .map(|view| view.transferable_count)
        .unwrap_or(0);
    let transfer_gate = memory_ui::transfer_entry_gate(TransferEntryGateInput {
        memory_ready: view_ready,
        transferable_count,
        organizing: organizing_any,
        request_in_flight: snap.in_flight_role_id.is_some(),
        clear_locked: snap.clear_locks_chat(),
        saving: transfer_saving,
        needs_recheck: needs_recheck_value,
    });
    let preview_session_ready_value = preview_session_ready();
    let transfer_entry_enabled = transfer_gate.enabled && preview_session_ready_value;
    let pending_transfer_in = view_value
        .as_ref()
        .is_some_and(|view| view.pending_transfer_in.is_some());
    // 转交副本更正只受整理/待核实/保存/目标待核实锁定影响；原生提案待确认不阻止。
    let transfer_correction_allowed =
        view_ready && !read_only && !saving_value && !pending_transfer_in;
    let correction_lock_reason = if !view_ready {
        None
    } else if organizing_any {
        Some("正在整理记忆，暂时不能更正或移除")
    } else if needs_recheck_value {
        Some("暂时无法确认记忆是否已保存，请先重新检查")
    } else if proposal_pending {
        Some("有整理结果待确认，请先保存或放弃")
    } else if saving_value {
        Some("正在保存，请稍后")
    } else {
        None
    };
    let gate = organize_gate(OrganizeGateInput {
        memory_ready: view_ready,
        can_organize: view_value.as_ref().is_some_and(|view| view.can_organize),
        configured: snap.settings.is_configured(),
        waiting_or_streaming: snap.in_flight_role_id.is_some(),
        organizing: organizing_any,
        proposal_pending: proposal_pending,
        saving: saving_value,
    });
    let title = match step_value {
        PageStep::Main | PageStep::Progress => format!("{role_name}的记忆"),
        PageStep::Correct => "纠正这条记忆".to_string(),
        PageStep::Confirm => "整理记忆".to_string(),
        PageStep::Proposal => "整理结果".to_string(),
        PageStep::TransferSelect => "交给其他角色".to_string(),
        PageStep::TransferTarget => "选择目标角色".to_string(),
        PageStep::TransferPreview => {
            let target = ts
                .preview
                .read()
                .as_ref()
                .map(|preview| preview.target_role_name.clone())
                .unwrap_or_default();
            if target.is_empty() {
                "确认交给".to_string()
            } else {
                format!("交给{target}这些记忆？")
            }
        }
    };
    let view_state = snapshot_state.or_else(|| {
        view_value.as_ref().map(|view| {
            memory_ui::view_state(
                match view.memory_availability {
                    MemoryAvailability::Ready => memory_ui::Availability::Ready,
                    MemoryAvailability::Unavailable => memory_ui::Availability::Unavailable,
                    MemoryAvailability::Unverified => memory_ui::Availability::Unverified,
                },
                !view.core.is_empty()
                    || !view.topics.is_empty()
                    || !view.corrected.is_empty()
                    || !view.transfer_groups.is_empty()
                    || !view.transfer_corrected.is_empty(),
            )
        })
    });
    let view_error_value = if snapshot_state.is_some() {
        None
    } else {
        view_error()
    };
    let page_error_value = page_error();
    let announcement_value = announcement();
    let recheck_token = snapshot_token(&snap);
    let transfer_candidates_value = (ts.candidates)();
    let transfer_candidates_loading = (ts.candidates_loading)();
    let transfer_targets_value = (ts.targets)();
    let transfer_targets_loading = (ts.targets_loading)();
    let transfer_target_value = (ts.target)();
    let transfer_preview_value = (ts.preview)();
    let transfer_preview_loading = (ts.preview_loading)();
    let transfer_selected_value = (ts.selected)();
    let transfer_error_value = (ts.error)();
    let transfer_banner_error_value = (ts.banner_error)();
    let transfer_writing_value = (ts.writing)();
    let transfer_result_pending_value = (ts.result_pending)();
    let transfer_rechecking_value = (ts.rechecking)();
    let other_role_count = snap
        .settings
        .summary()
        .map(|summary| summary.roles.len().saturating_sub(1))
        .unwrap_or(0);
    let transfer_group_total = view_value
        .as_ref()
        .map(|view| {
            view.transfer_groups
                .iter()
                .map(|group| group.copies.len())
                .sum::<usize>()
        })
        .unwrap_or(0);
    let click_window = window.clone();
    let transfer_click_window = window.clone();
    let save_blur_window = window.clone();
    let step_for_back = step;
    let correction_target_value = correct_target();
    let correction_kind_value = correction_kind();
    let correction_input_label = correction_kind_value.input_label();
    let correction_unknown_value = correction_time_unknown();
    let correction_target_title = correction_target_value
        .as_ref()
        .map(|target| target.title.clone())
        .unwrap_or_default();
    let correction_target_kind = correction_target_value
        .as_ref()
        .map(|target| target.kind.label())
        .unwrap_or("");
    let correction_target_state = correction_target_value
        .as_ref()
        .map(|target| {
            if target.scope == MemoryScope::Transfer {
                memory_ui::transfer_state_label(target.state)
            } else {
                target.state.label()
            }
        })
        .unwrap_or("");
    let correction_is_transfer = correction_target_value
        .as_ref()
        .is_some_and(|target| target.scope == MemoryScope::Transfer);
    let preview_value = preview();
    let preview_loading_value = preview_loading();
    let preview_show_body = show_request_body();
    let preview_composition = preview_value
        .as_ref()
        .map(|preview| memory_ui::composition_lines(&preview.composition))
        .unwrap_or_default();
    let preview_range = preview_value
        .as_ref()
        .map(|preview| memory_ui::organize_range_text(&preview.turns, preview.remaining_turns))
        .unwrap_or_default();
    let preview_base = preview_value
        .as_ref()
        .map(|preview| preview.base_url.clone())
        .unwrap_or_default();
    let preview_model = preview_value
        .as_ref()
        .map(|preview| preview.model.clone())
        .unwrap_or_default();
    let preview_request_body = preview_value
        .as_ref()
        .map(|preview| preview.request_body.clone())
        .unwrap_or_default();
    let preview_id = preview_value
        .as_ref()
        .map(|preview| preview.preview_id)
        .unwrap_or(0);
    let proposal_value = proposal();
    let selected = selection();
    let proposal_items_count = proposal_value
        .as_ref()
        .map(|proposal| proposal.items.len())
        .unwrap_or(0);
    let all_selected_value = memory_ui::all_items_selected(&selected, proposal_items_count);
    let proposal_show_body_value = proposal_show_body();
    let proposal_error_value = proposal_error();
    let proposal_range = proposal_value
        .as_ref()
        .map(|proposal| {
            memory_ui::proposal_range_text(&proposal.turns, proposal.items.len() as u32)
        })
        .unwrap_or_default();
    let proposal_request_body = proposal_value
        .as_ref()
        .map(|proposal| proposal.request_body.clone())
        .unwrap_or_default();
    let proposal_select_label = if all_selected_value {
        "全取消"
    } else {
        "全选"
    };
    let proposal_save_label = if proposal_saving_value {
        "正在保存…".to_string()
    } else {
        memory_ui::save_selected_label(selected.len())
    };
    let memory_count_text = if view_ready {
        view_value
            .as_ref()
            .map(|view| {
                let transfer_count: usize = view
                    .transfer_groups
                    .iter()
                    .map(|group| group.copies.len())
                    .sum();
                format!(
                    "{role_name}的记忆，共 {} 条核心记忆、{} 个主题、{} 条已纠正记录、{} 条来自其他角色的记忆",
                    view.core.len(),
                    view.topics.len(),
                    view.corrected.len(),
                    transfer_count
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    // 视图修订号变化时强制重挂载记忆主页，保证保存后的待恢复焦点在新节点上触发。
    let main_key = view_value
        .as_ref()
        .map(|view| {
            memory_ui::view_remount_key(
                view.token.role_id,
                view.token.timeline_generation,
                view.token.clear_generation,
                view.token.memory_revision,
            )
        })
        .unwrap_or_else(|| {
            memory_ui::view_remount_key(
                snap.selected_role_id,
                snap.timeline_generation,
                snap.clear_generation,
                snap.memory_revision,
            )
        });

    let recheck_button = |token: MemoryScopeToken, use_transfer: bool| -> Element {
        rsx! {
            button {
                class: "secondary-button",
                r#type: "button",
                disabled: rechecking_value || starting_value || correcting_value || proposal_saving_value,
                onclick: move |_| {
                    start_recheck(
                        token,
                        use_transfer,
                        step,
                        rechecking,
                        correction_error,
                        proposal_error,
                        page_error,
                        needs_recheck,
                        refresh,
                        correct_target,
                        proposal,
                        selection,
                        announcement,
                    );
                },
                "重新检查"
            }
        }
    };

    rsx! {
        style { "{STYLE_CSS}" }
        div {
            class: "settings-root memory-root",
            div {
                class: "settings-top-bar",
                button {
                    class: "icon-button settings-back",
                    r#type: "button",
                    aria_label: "返回对话",
                    disabled: locked_back,
                    onclick: move |_| {
                        let snap = snapshot.peek();
                        let organizing = snap.organizing_role_id.is_some()
                            || view.peek().as_ref().is_some_and(|view| view.organizing);
                        let saving = correcting()
                            || proposal_saving()
                            || rechecking()
                            || ts.writing()
                            || ts.rechecking();
                        let pending_result = step_for_back() == PageStep::TransferPreview
                            && ts.result_pending();
                        let decision = back_decision_for(
                            step_for_back(),
                            saving,
                            starting(),
                            organizing,
                            pending_result,
                        );
                        let entry_available = {
                            let guard = view.peek();
                            transfer_entry_available(
                                &snap,
                                guard.as_ref(),
                                saving || starting(),
                                needs_recheck(),
                            ) && preview_session_ready()
                        };
                        let discard_token = snapshot_token(&snap);
                        run_back(
                            decision,
                            step_for_back,
                            correct_target,
                            correction_error,
                            preview,
                            proposal_error,
                            page_error,
                            needs_recheck,
                            view_epoch,
                            detail_epoch,
                            proposal_epoch,
                            confirm_trigger,
                            pending_focus,
                            suppress_title_focus,
                            ts,
                            entry_available,
                            discard_token,
                            on_close,
                            || {
                                let _ = click_window.webview.evaluate_script(BLUR_INPUT_JS);
                            },
                        );
                        if pending_result && decision != BackDecision::Ignore {
                            refresh.set(refresh() + 1);
                        }
                    },
                    {back_icon()}
                }
                h1 {
                    class: "page-title memory-title",
                    "tabindex": "-1",
                    onmounted: move |event| {
                        title_ref.set(Some(event.data()));
                        focus_element(event.data());
                    },
                    "{title}"
                }
            }
            div {
                class: "settings-form memory-scroll",
                div {
                    class: "memory-boundary",
                    p { class: "settings-hint memory-boundary-line", "只属于{role_name}，不会自动共享给其他角色" }
                    p { class: "settings-hint memory-boundary-line", "个人档案由你手填，与角色记忆分开；本页不读写档案。" }
                }
                if let Some(message) = announcement_value {
                    div { class: "memory-notice memory-notice-success", role: "status", aria_live: "polite",
                        p { class: "memory-notice-text", "{message}" }
                    }
                }
                if !memory_count_text.is_empty() {
                    div { class: "sr-only", role: "status", aria_live: "polite", "{memory_count_text}" }
                }
                if organizing_any && !organizing_current {
                    div { class: "memory-notice memory-notice-info", role: "status", aria_live: "polite",
                        p { class: "memory-notice-text", "正在整理{organizer_name}的记忆；整理期间只能查看，不能更正、整理或保存提案。" }
                    }
                }
                if step_value == PageStep::Main {
                    div { key: "{main_key}", class: "memory-main",
                    if let Some(view_ref) = view_value.as_ref() {
                        {
                            view_ref.pending_transfers_out.iter().enumerate().map(|(index, pending)| {
                                let recheck_pending = pending.clone();
                                let key = format!("pending-out-{index}");
                                rsx! {
                                    div { key: "{key}", class: "memory-notice memory-notice-info memory-transfer-pending", role: "status", aria_live: "polite",
                                        p { class: "memory-notice-text", "{memory_ui::transfer_pending_out_text(&pending.target_role_name, pending.count)}" }
                                        div { class: "memory-notice-actions",
                                            button {
                                                class: "secondary-button",
                                                r#type: "button",
                                                disabled: saving_value || transfer_writing_value || transfer_rechecking_value,
                                                onclick: move |_| {
                                                    let snap = snapshot.peek();
                                                    let token = snapshot_token(&snap);
                                                    start_banner_transfer_recheck(
                                                        token,
                                                        recheck_pending.clone(),
                                                        TransferRecheckSide::Source,
                                                        ts,
                                                        announcement,
                                                        refresh,
                                                    );
                                                },
                                                if transfer_rechecking_value { "正在检查…" } else { "重新检查" }
                                            }
                                        }
                                    }
                                }
                            })
                        }
                        if let Some(pending) = view_ref.pending_transfer_in.as_ref() {
                            {
                                let recheck_pending = pending.clone();
                                let side = if pending.is_correction {
                                    TransferRecheckSide::TargetCorrection
                                } else {
                                    TransferRecheckSide::TargetAppend
                                };
                                let text = if pending.is_correction {
                                    memory_ui::transfer_pending_correction_text().to_string()
                                } else {
                                    memory_ui::transfer_pending_in_text(
                                        &pending.source_role_name,
                                        pending.count,
                                    )
                                };
                                rsx! {
                                    div { class: "memory-notice memory-notice-info memory-transfer-pending", role: "status", aria_live: "polite",
                                        p { class: "memory-notice-text", "{text}" }
                                        div { class: "memory-notice-actions",
                                            button {
                                                class: "secondary-button",
                                                r#type: "button",
                                                disabled: saving_value || transfer_writing_value || transfer_rechecking_value,
                                                onclick: move |_| {
                                                    let snap = snapshot.peek();
                                                    let token = snapshot_token(&snap);
                                                    start_target_banner_recheck(
                                                        token,
                                                        recheck_pending.clone(),
                                                        side,
                                                        ts,
                                                        announcement,
                                                        refresh,
                                                    );
                                                },
                                                if transfer_rechecking_value { "正在检查…" } else { "重新检查" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(message) = transfer_banner_error_value {
                        div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                            p { class: "memory-notice-text", "{message}" }
                        }
                    }
                    if view_loading() && view_value.is_none() && snapshot_state.is_none() {
                        div { class: "memory-state", role: "status", aria_live: "polite",
                            p { class: "memory-state-text", "正在读取{role_name}的记忆…" }
                        }
                    } else if let Some(message) = view_error_value {
                        div { class: "memory-state",
                            div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                p { class: "memory-notice-text", "{message}" }
                                div { class: "memory-notice-actions",
                                    button {
                                        class: "secondary-button",
                                        r#type: "button",
                                        onclick: move |_| refresh.set(refresh() + 1),
                                        "重新读取"
                                    }
                                }
                            }
                        }
                    } else if view_state.is_some() {
                        if view_state == Some(memory_ui::ViewState::Unavailable) {
                            div { class: "memory-state",
                                p { class: "memory-state-title", "无法读取{role_name}的记忆，已保留原文件" }
                                if !pending_transfer_in {
                                    {recheck_button(recheck_token, false)}
                                }
                            }
                        }
                        if view_state == Some(memory_ui::ViewState::Unverified) {
                            div { class: "memory-state",
                                p { class: "memory-state-title", "暂时无法确认记忆是否已保存" }
                                if !pending_transfer_in {
                                    {recheck_button(recheck_token, false)}
                                }
                            }
                        }
                        if matches!(view_state, Some(memory_ui::ViewState::Ready) | Some(memory_ui::ViewState::Empty)) {
                            if organizing_current {
                                div { class: "memory-state", role: "status", aria_live: "polite",
                                    p { class: "memory-state-title", "{memory_ui::organize_progress_text(&role_name)}" }
                                    p { class: "memory-state-text", "{memory_ui::ORGANIZE_PROGRESS_EXPLANATION}" }
                                }
                            }
                            if let Some(message) = page_error_value {
                                div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                    p { class: "memory-notice-text", "{message}" }
                                    if needs_recheck_value {
                                        {recheck_button(recheck_token, false)}
                                    }
                                }
                            }
                            if let Some(view_value_ref) = view_value.as_ref() {
                                if memory_ui::proposal_banner_visible(
                                    view_value_ref.proposal_pending,
                                    organizing_view,
                                ) {
                                    button {
                                        class: "memory-proposal-banner",
                                        r#type: "button",
                                        onclick: move |_| {
                                            pending_focus.set(None);
                                            suppress_title_focus.set(false);
                                            let snap = snapshot.peek();
                                            let token = active_token(view().as_ref(), &*snap);
                                            fetch_proposal(
                                                token,
                                                proposal,
                                                selection,
                                                step,
                                                page_error,
                                                refresh,
                                                proposal_epoch,
                                            );
                                        },
                                        span { "有 1 份整理结果待确认" }
                                        {chevron(true, "memory-banner-chevron")}
                                    }
                                }
                                if let Some(failure) = view_value_ref.organize_failure {
                                    div { class: "memory-notice memory-notice-error", role: "status", aria_live: "polite",
                                        p { class: "memory-notice-text", "{memory_ui::organize_failure_with_reason(failure.reason_text())}" }
                                        if gate.enabled && !preview_loading() && !read_only {
                                            div { class: "memory-notice-actions",
                                                button {
                                                    class: "secondary-button",
                                                    r#type: "button",
                                                    onmounted: move |event| {
                                                        if pending_focus().as_ref()
                                                            == Some(&FocusTarget::RetryButton)
                                                        {
                                                            pending_focus.set(None);
                                                            focus_element(event.data());
                                                        }
                                                    },
                                                    onclick: move |_| {
                                                        confirm_trigger.set(Some(FocusTarget::RetryButton));
                                                        pending_focus.set(None);
                                                        suppress_title_focus.set(false);
                                                        let snap = snapshot.peek();
                                                        let token = active_token(view().as_ref(), &*snap);
                                                        start_preview(
                                                            token,
                                                            preview,
                                                            preview_loading,
                                                            page_error,
                                                            step,
                                                            show_request_body,
                                                            refresh,
                                                        );
                                                    },
                                                    "重试"
                                                }
                                            }
                                        }
                                    }
                                }
                                if view_value_ref.no_proposals_notice {
                                    div { class: "memory-notice memory-notice-info", role: "status", aria_live: "polite",
                                        p { class: "memory-notice-text", "{memory_ui::PROPOSAL_EMPTY_NOTICE_TEXT}" }
                                    }
                                }
                                if view_state == Some(memory_ui::ViewState::Empty) {
                                        div { class: "memory-state", role: "status",
                                            p { class: "memory-state-title", "还没有记忆" }
                                            p { class: "memory-state-text", "聊天后点「整理记忆」，把对话里值得记住的事整理出来。整理会先展示要发送的内容，结果由你确认。" }
                                            if !snap.settings.is_configured() {
                                                p { class: "memory-state-text", "请先在「更多 → 设置」连接模型服务" }
                                            }
                                        }
                                }
                                if view_state == Some(memory_ui::ViewState::Ready) {
                                        if let Some(reason) = correction_lock_reason {
                                            p { class: "memory-disabled-reason", "{reason}" }
                                        }
                                        if !view_value_ref.core.is_empty() {
                                            div { class: "memory-section",
                                                div { class: "memory-section-head",
                                                    h2 { class: "memory-section-title", "核心记忆" }
                                                    span { class: "memory-section-count", "{view_value_ref.core.len()} 条" }
                                                }
                                                div { class: "memory-cards",
                                                    {
                                                        view_value_ref.core.iter().map(|entry| {
                                                            let target = entry.clone();
                                                            entry_card(entry, correction_allowed, pending_focus, move || {
                                                                correct_target.set(Some(target.clone()));
                                                                correction_kind.set(CorrectionKind::Mistaken);
                                                                correction_text.set(String::new());
                                                                correction_end_time
                                                                    .set(memory_ui::current_utc_timestamp());
                                                                correction_time_unknown.set(false);
                                                                correction_error.set(None);
                                                                needs_recheck.set(false);
                                                                pending_focus.set(None);
                                                                suppress_title_focus.set(false);
                                                                step.set(PageStep::Correct);
                                                            })
                                                        })
                                                    }
                                                }
                                            }
                                        }
                                        if !view_value_ref.topics.is_empty() {
                                            div { class: "memory-section",
                                                div { class: "memory-section-head",
                                                    h2 { class: "memory-section-title", "更多记忆（索引）" }
                                                    span { class: "memory-section-count", "点开主题看明细" }
                                                }
                                                div { class: "memory-topics",
                                                    {
                                                        view_value_ref.topics.iter().map(|topic| {
                                                            let topic_name = topic.topic.clone();
                                                            let expanded = expanded_topic() == Some(topic_name.clone());
                                                            let ids: Vec<String> = topic.entries.iter().map(|entry| entry.id.clone()).collect();
                                                            let topic_for_click = topic_name.clone();
                                                            let entries_count = topic.entries.len();
                                                            let detail_entries_value = detail_entries();
                                                            let detail_loading_value = detail_loading();
                                                            let detail_error_value = detail_error();
                                                            let topic_view: &MemoryTopicView = topic;
                                                            rsx! {
                                                                div { key: "{topic_name}",
                                                                    button {
                                                                        class: "memory-topic",
                                                                        r#type: "button",
                                                                        aria_expanded: if expanded { "true" } else { "false" },
                                                                        onclick: move |_| {
                                                                            if expanded_topic().as_deref()
                                                                                == Some(topic_for_click.as_str())
                                                                            {
                                                                                expanded_topic.set(None);
                                                                                detail_epoch.set(memory_ui::next_page_epoch(detail_epoch()));
                                                                                detail_entries.set(Vec::new());
                                                                                detail_error.set(None);
                                                                                detail_loading.set(false);
                                                                                return;
                                                                            }
                                                                            expanded_topic.set(Some(topic_for_click.clone()));
                                                                            fetch_topic_detail(
                                                                                ids.clone(),
                                                                                snapshot,
                                                                                view,
                                                                                detail_epoch,
                                                                                detail_entries,
                                                                                detail_loading,
                                                                                detail_error,
                                                                                page_error,
                                                                                refresh,
                                                                            );
                                                                        },
                                                                        span { class: "memory-topic-title", "{topic_view.topic}" }
                                                                        span { class: "memory-topic-count", "{entries_count} 条" }
                                                                        {chevron(!expanded, "memory-topic-chevron")}
                                                                    }
                                                                    if expanded {
                                                                        div { class: "memory-topic-detail",
                                                                            if detail_loading_value {
                                                                                p { class: "memory-detail-state", "正在读取明细…" }
                                                                            } else if let Some(message) = detail_error_value {
                                                                                p { class: "memory-detail-state", "{message}" }
                                                                            } else if detail_entries_value.is_empty() {
                                                                                p { class: "memory-detail-state", "没有可显示的明细" }
                                                                            } else {
                                                                                div { class: "memory-cards",
                                                                                    {
                                                                                        detail_entries_value.iter().map(|entry| {
                                                                                            let target = entry.clone();
                                                                                            entry_card(entry, correction_allowed, pending_focus, move || {
                                                                                                correct_target.set(Some(target.clone()));
                                                                                                correction_kind.set(CorrectionKind::Mistaken);
                                                                                                correction_text.set(String::new());
                                                                                                correction_end_time
                                                                                                    .set(memory_ui::current_utc_timestamp());
                                                                                                correction_time_unknown.set(false);
                                                                                                correction_error.set(None);
                                                                                                needs_recheck.set(false);
                                                                                                pending_focus.set(None);
                                                                                                suppress_title_focus.set(false);
                                                                                                step.set(PageStep::Correct);
                                                                                            })
                                                                                        })
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        })
                                                    }
                                                }
                                            }
                                        }
                                        if !view_value_ref.corrected.is_empty() {
                                            div { class: "memory-section",
                                                button {
                                                    class: "memory-collapse-toggle",
                                                    r#type: "button",
                                                    aria_expanded: if corrected_open() { "true" } else { "false" },
                                                    onmounted: move |event| {
                                                        if pending_focus().as_ref()
                                                            == Some(&FocusTarget::CorrectedSection)
                                                        {
                                                            pending_focus.set(None);
                                                            focus_element(event.data());
                                                        }
                                                    },
                                                    onclick: move |_| corrected_open.set(!corrected_open()),
                                                    span { "已纠正 · {view_value_ref.corrected.len()} 条（不作为事实）" }
                                                    {chevron(!corrected_open(), "memory-collapse-chevron")}
                                                }
                                                if corrected_open() {
                                                    p { class: "memory-corrected-note", "之前记错了，不再作为事实" }
                                                    div { class: "memory-corrected-list",
                                                        {
                                                            view_value_ref.corrected.iter().map(|entry| {
                                                                entry_card(entry, false, pending_focus, || {})
                                                            })
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !view_value_ref.transfer_groups.is_empty() {
                                            div { class: "memory-section memory-transfer-section",
                                                div { class: "memory-section-head",
                                                    h2 { class: "memory-section-title", "来自其他角色的记忆" }
                                                    span { class: "memory-section-count", "{transfer_group_total} 条" }
                                                }
                                                p { class: "settings-hint memory-transfer-section-note", "以下副本属于你从其他角色收到或继续转交的记忆；不并入{role_name}自己的记忆与整理。" }
                                                {
                                                    view_value_ref.transfer_groups.iter().map(|group| {
                                                        let group_key = group.key.clone();
                                                        let group_label = group.label.clone();
                                                        let sync_source = group
                                                            .copies
                                                            .first()
                                                            .map(|copy| copy.origin.transferred_from_name.clone())
                                                            .unwrap_or_default();
                                                        let copies = group.copies.iter().map(|copy| {
                                                            let target = copy.entry.clone();
                                                            transfer_copy_card(copy, transfer_correction_allowed, pending_focus, move || {
                                                                correct_target.set(Some(target.clone()));
                                                                correction_kind.set(CorrectionKind::Mistaken);
                                                                correction_text.set(String::new());
                                                                correction_end_time
                                                                    .set(memory_ui::current_utc_timestamp());
                                                                correction_time_unknown.set(false);
                                                                correction_error.set(None);
                                                                needs_recheck.set(false);
                                                                pending_focus.set(None);
                                                                suppress_title_focus.set(false);
                                                                step.set(PageStep::Correct);
                                                            })
                                                        });
                                                        rsx! {
                                                            div { key: "{group_key}", class: "memory-transfer-group",
                                                                h3 { class: "memory-transfer-group-title", "{group_label}" }
                                                                if !sync_source.is_empty() {
                                                                    p { class: "memory-transfer-sync", "{memory_ui::transfer_not_sync_text(&sync_source)}" }
                                                                }
                                                                div { class: "memory-cards", {copies} }
                                                            }
                                                        }
                                                    })
                                                }
                                            }
                                        }
                                        if !view_value_ref.transfer_corrected.is_empty() {
                                            div { class: "memory-section memory-transfer-corrected",
                                                button {
                                                    class: "memory-collapse-toggle",
                                                    r#type: "button",
                                                    aria_expanded: if transfer_corrected_open() { "true" } else { "false" },
                                                    onmounted: move |event| {
                                                        if pending_focus().as_ref()
                                                            == Some(&FocusTarget::TransferCorrectedSection)
                                                        {
                                                            pending_focus.set(None);
                                                            focus_element(event.data());
                                                        }
                                                    },
                                                    onclick: move |_| transfer_corrected_open.set(!transfer_corrected_open()),
                                                    span { "已纠正（来自其他角色） · {view_value_ref.transfer_corrected.len()} 条（不作为事实）" }
                                                    {chevron(!transfer_corrected_open(), "memory-collapse-chevron")}
                                                }
                                                if transfer_corrected_open() {
                                                    p { class: "memory-corrected-note", "已纠正或已移除的转交副本；不作为事实，已移除副本不保留原文" }
                                                    div { class: "memory-cards",
                                                        {
                                                            view_value_ref.transfer_corrected.iter().map(|copy| {
                                                                transfer_copy_card(copy, false, pending_focus, || {})
                                                            })
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                }
                            }
                            div { class: "memory-organize",
                                button {
                                    class: "primary-button memory-organize-button",
                                    r#type: "button",
                                    disabled: !gate.enabled || preview_loading() || read_only,
                                    onmounted: move |event| {
                                        let pending = pending_focus();
                                        let claim_retry_fallback = pending.as_ref()
                                            == Some(&FocusTarget::RetryButton)
                                            && view()
                                                .as_ref()
                                                .is_some_and(|view| view.organize_failure.is_none());
                                        if pending.as_ref()
                                            == Some(&FocusTarget::OrganizeButton)
                                            || claim_retry_fallback
                                        {
                                            pending_focus.set(None);
                                            focus_element(event.data());
                                        }
                                    },
                                    onclick: move |_| {
                                        if !gate.enabled || preview_loading() || read_only {
                                            return;
                                        }
                                        confirm_trigger.set(Some(FocusTarget::OrganizeButton));
                                        pending_focus.set(None);
                                        suppress_title_focus.set(false);
                                        let snap = snapshot.peek();
                                        let token = active_token(view().as_ref(), &*snap);
                                        start_preview(
                                            token,
                                            preview,
                                            preview_loading,
                                            page_error,
                                            step,
                                            show_request_body,
                                            refresh,
                                        );
                                    },
                                    "整理记忆"
                                }
                                if let Some(reason) = gate.reason {
                                    p { class: "memory-disabled-reason", "{reason}" }
                                }
                                p { class: "settings-hint memory-organize-note", "{memory_ui::ORGANIZE_NOTE_TEXT}" }
                            }
                            div { class: "memory-organize memory-transfer-entry",
                                button {
                                    class: "secondary-button memory-transfer-button",
                                    r#type: "button",
                                    disabled: !transfer_entry_enabled || transfer_writing_value || transfer_rechecking_value || view_loading(),
                                    onmounted: move |event| {
                                        if pending_focus().as_ref() == Some(&FocusTarget::TransferEntry) {
                                            pending_focus.set(None);
                                            if transfer_entry_enabled {
                                                focus_element(event.data());
                                            } else {
                                                suppress_title_focus.set(false);
                                                let title = {
                                                    let guard = title_ref.peek();
                                                    (*guard).clone()
                                                };
                                                if let Some(title) = title {
                                                    focus_element(title);
                                                }
                                            }
                                        }
                                    },
                                    onclick: move |_| {
                                        if !transfer_entry_enabled
                                            || transfer_writing_value
                                            || transfer_rechecking_value
                                            || view_loading()
                                        {
                                            return;
                                        }
                                        let snap = snapshot.peek();
                                        let token = snapshot_token(&snap);
                                        let _ = transfer_click_window
                                            .webview
                                            .evaluate_script(BLUR_INPUT_JS);
                                        reset_transfer_flow(ts);
                                        ts.banner_error.set(None);
                                        ts.flow_token.set(Some(token));
                                        pending_focus.set(None);
                                        suppress_title_focus.set(false);
                                        announcement.set(None);
                                        step.set(PageStep::TransferSelect);
                                        fetch_transfer_candidates(token, false, ts, step, refresh);
                                    },
                                    "{memory_ui::TRANSFER_ENTRY_TEXT}"
                                }
                                if let Some(reason) = transfer_gate.reason {
                                    p { class: "memory-disabled-reason", "{reason}" }
                                } else if !preview_session_ready_value {
                                    p { class: "memory-disabled-reason", "正在准备转交…" }
                                } else {
                                    p { class: "settings-hint memory-transfer-entry-note", "只复制所选记忆，交给另一个角色一份独立副本；{role_name}的记忆不变。" }
                                }
                            }
                        }
                    }
                    }
                } else if step_value == PageStep::Correct {
                    if correction_target_value.is_some() {
                        div {
                            class: "memory-panel memory-correct-panel",
                            div { class: "memory-target",
                                p { class: "memory-target-title", "{correction_target_title}" }
                                div { class: "memory-badges",
                                    span { class: "memory-badge memory-badge-kind", "{correction_target_kind}" }
                                    span { class: "memory-badge memory-badge-state", "{correction_target_state}" }
                                }
                            }
                            div {
                                class: "memory-choice-list",
                                role: "radiogroup",
                                aria_label: "纠正方式",
                                {
                                    CorrectionKind::ALL.into_iter().map(|kind| {
                                        let selected = correction_kind_value == kind;
                                        let class = if selected { "memory-choice memory-choice-selected" } else { "memory-choice" };
                                        let label = kind.label();
                                        let help = kind.description();
                                        rsx! {
                                            label { key: "{label}", class: "{class}",
                                                input {
                                                    class: "sr-only settings-radio-input",
                                                    r#type: "radio",
                                                    name: "memory-correction-kind",
                                                    value: "{label}",
                                                    checked: selected,
                                                    disabled: correcting_value,
                                                    onchange: move |_| {
                                                        if !correcting() {
                                                            correction_kind.set(kind);
                                                            correction_error.set(None);
                                                        }
                                                    },
                                                    onclick: move |_| {
                                                        if !correcting() {
                                                            correction_kind.set(kind);
                                                            correction_error.set(None);
                                                        }
                                                    },
                                                }
                                                span { class: "settings-radio-mark", aria_hidden: "true" }
                                                span { class: "memory-choice-body",
                                                    span { class: "memory-choice-label", "{label}" }
                                                    span { class: "memory-choice-help", "{help}" }
                                                }
                                            }
                                        }
                                    })
                                }
                            }
                            if let Some(input_label) = correction_input_label {
                                div { class: "settings-field",
                                    label { class: "settings-label", r#for: "memory-correction-text", "{input_label}" }
                                    textarea {
                                        id: "memory-correction-text",
                                        class: "settings-textarea",
                                        placeholder: "{input_label}",
                                        value: "{correction_text()}",
                                        disabled: correcting_value,
                                        oninput: move |event| {
                                            if !correcting() {
                                                correction_text.set(event.value());
                                                correction_error.set(None);
                                            }
                                        },
                                    }
                                }
                            }
                            if correction_kind_value == CorrectionKind::Changed {
                                div { class: "settings-field",
                                    label { class: "settings-label", r#for: "memory-correction-end-time", "结束时间" }
                                    input {
                                        id: "memory-correction-end-time",
                                        class: "settings-input",
                                        r#type: "text",
                                        autocomplete: "off",
                                        value: "{correction_end_time()}",
                                        disabled: correcting_value || correction_unknown_value,
                                        oninput: move |event| {
                                            if !correcting() {
                                                correction_end_time.set(event.value());
                                                correction_error.set(None);
                                            }
                                        },
                                    }
                                    label { class: "memory-check-row",
                                        input {
                                            r#type: "checkbox",
                                            checked: correction_unknown_value,
                                            disabled: correcting_value,
                                            onchange: move |event| {
                                                if !correcting() {
                                                    correction_time_unknown.set(event.checked());
                                                    correction_error.set(None);
                                                }
                                            },
                                        }
                                        span { "时间不详" }
                                    }
                                    p { class: "settings-hint", "写入结束时间后旧条目标为过去；无法确认时勾选「时间不详」。" }
                                }
                            }
                            if let Some(message) = correction_error() {
                                div { class: "settings-error memory-error", role: "alert", aria_live: "assertive", "{message}" }
                                if needs_recheck() {
                                    {recheck_button(recheck_token, correction_is_transfer)}
                                }
                            }
                            div { class: "memory-actions-row",
                                button {
                                    class: "secondary-button",
                                    r#type: "button",
                                    disabled: correcting_value,
                                    onclick: move |_| {
                                        if correcting() {
                                            return;
                                        }
                                        let Some(target) = correct_target() else {
                                            return;
                                        };
                                        pending_focus.set(Some(
                                            memory_ui::focus_after_correction_closed(&target.id),
                                        ));
                                        suppress_title_focus.set(true);
                                        step.set(PageStep::Main);
                                        correct_target.set(None);
                                        correction_error.set(None);
                                        needs_recheck.set(false);
                                    },
                                    "取消"
                                }
                                button {
                                    class: "primary-button",
                                    r#type: "button",
                                    disabled: correcting_value || read_only,
                                    onclick: move |_| {
                                        if correcting() || read_only {
                                            return;
                                        }
                                        let Some(target) = correct_target() else {
                                            return;
                                        };
                                        let kind = correction_kind();
                                        let draft = match memory_ui::validate_correction(
                                            kind,
                                            &correction_text(),
                                            &correction_end_time(),
                                            correction_time_unknown(),
                                            &target.time,
                                        ) {
                                            Ok(draft) => draft,
                                            Err(message) => {
                                                correction_error.set(Some(message));
                                                return;
                                            }
                                        };
                                        let snap = snapshot.peek();
                                        let token = active_token(view().as_ref(), &*snap);
                                        correcting.set(true);
                                        correction_error.set(None);
                                        announcement.set(None);
                                        needs_recheck.set(false);
                                        let entry_id = target.id.clone();
                                        let is_transfer_target =
                                            target.scope == MemoryScope::Transfer;
                                        let submitted_kind = kind;
                                        let action = correction_action(draft.kind);
                                        let rx = request_memory_correct(
                                            token,
                                            target.id.clone(),
                                            action,
                                            draft.new_text,
                                            draft.end_time,
                                        );
                                        spawn(async move {
                                            let outcome = match rx.await {
                                                Ok(outcome) => outcome,
                                                Err(_) => MemoryWriteOutcome::PendingVerification,
                                            };
                                            let effect = correction_save_effect(correction_result(outcome));
                                            correcting.set(false);
                                            if effect.close_panel {
                                                if effect.announcement.is_some() {
                                                    let focus = memory_ui::focus_after_correction_saved_scoped(
                                                        submitted_kind,
                                                        &entry_id,
                                                        is_transfer_target,
                                                    );
                                                    if focus == FocusTarget::CorrectedSection {
                                                        corrected_open.set(true);
                                                    }
                                                    if focus
                                                        == FocusTarget::TransferCorrectedSection
                                                    {
                                                        transfer_corrected_open.set(true);
                                                    }
                                                    pending_focus.set(None);
                                                    pending_focus_after_view.set(Some(focus));
                                                    suppress_title_focus.set(true);
                                                }
                                                step.set(PageStep::Main);
                                                correct_target.set(None);
                                            }
                                            if let Some(message) = effect.error {
                                                if effect.close_panel {
                                                    page_error.set(Some(message));
                                                } else {
                                                    correction_error.set(Some(message));
                                                }
                                            }
                                            if effect.refresh {
                                                refresh.set(refresh() + 1);
                                            }
                                            if let Some(message) = effect.announcement {
                                                announcement
                                                    .set(Some(message.to_string()));
                                            }
                                            if effect.needs_recheck {
                                                needs_recheck.set(true);
                                            }
                                        });
                                    },
                                    if correcting_value { "正在保存…" } else { "保存更正" }
                                }
                            }
                        }
                    }
                } else if step_value == PageStep::Confirm {
                    if preview_value.is_some() {
                        div {
                            class: "memory-panel memory-confirm-panel",
                            h2 { class: "memory-panel-title", "整理{role_name}的记忆？" }
                            p { class: "memory-panel-text", "将发送一次独立的模型请求，不写入聊天记录；结束后只生成提案。" }
                            div { class: "memory-service-box",
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "发给" }
                                    span { class: "memory-service-value", "{preview_base}" }
                                }
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "模型" }
                                    span { class: "memory-service-value", "{preview_model}（当前角色保存的模型）" }
                                }
                            }
                            h3 { class: "memory-section-title", "本次将发送" }
                            p { class: "memory-panel-hint", "{preview_range}" }
                            ul { class: "memory-compose-list",
                                {preview_composition.into_iter().map(|line| rsx! { li { "{line}" } })}
                            }
                            button {
                                class: "memory-expand",
                                r#type: "button",
                                aria_expanded: if preview_show_body { "true" } else { "false" },
                                onclick: move |_| show_request_body.set(!show_request_body()),
                                if preview_show_body { "收起将发送的全文" } else { "展开查看将发送的全文" }
                            }
                            if preview_show_body {
                                pre { class: "memory-request-body", "{preview_request_body}" }
                            }
                            ul { class: "memory-compose-list",
                                li { "不发送：其他角色、个人档案、API Key、失败残文、未完成轮次。" }
                            }
                            p { class: "memory-panel-hint", "发送后无法撤回外部服务已收到的内容；结果先作为提案，保存前不改变现有记忆。" }
                            if let Some(message) = page_error() {
                                div { class: "settings-error memory-error", role: "alert", aria_live: "assertive", "{message}" }
                                if needs_recheck() {
                                    {recheck_button(recheck_token, false)}
                                }
                            }
                            div { class: "memory-actions-row",
                                button {
                                    class: "secondary-button",
                                    r#type: "button",
                                    disabled: starting_value || preview_loading_value,
                                    onmounted: move |event| focus_element(event.data()),
                                    onclick: move |_| {
                                        if starting() {
                                            return;
                                        }
                                        pending_focus.set(Some(
                                            memory_ui::focus_after_confirm_closed(
                                                confirm_trigger(),
                                            ),
                                        ));
                                        suppress_title_focus.set(true);
                                        step.set(PageStep::Main);
                                        preview.set(None);
                                        page_error.set(None);
                                        show_request_body.set(false);
                                    },
                                    "取消"
                                }
                                button {
                                    class: "primary-button",
                                    r#type: "button",
                                    disabled: starting_value || preview_loading_value || read_only || preview_loading(),
                                    onclick: move |_| {
                                        if starting() || preview_loading() || read_only {
                                            return;
                                        }
                                        let snap = snapshot.peek();
                                        let token = active_token(view().as_ref(), &*snap);
                                        starting.set(true);
                                        page_error.set(None);
                                        announcement.set(None);
                                        needs_recheck.set(false);
                                        let rx = request_memory_organize_start(token, preview_id);
                                        let blur_window = save_blur_window.clone();
                                        spawn(async move {
                                            let outcome = match rx.await {
                                                Ok(outcome) => outcome,
                                                Err(_) => MemoryOrganizeStartOutcome::Rejected(
                                                    MemoryOrganizeStartRejection::Internal,
                                                ),
                                            };
                                            let effect = start_effect(start_result(outcome));
                                            starting.set(false);
                                            if effect.enter_progress {
                                                after_organize.set(true);
                                                step.set(PageStep::Progress);
                                                preview.set(None);
                                                refresh.set(refresh() + 1);
                                            }
                                            if let Some(message) = effect.error {
                                                page_error.set(Some(message));
                                                let _ = blur_window.webview.evaluate_script(BLUR_INPUT_JS);
                                            }
                                            if effect.refresh {
                                                refresh.set(refresh() + 1);
                                            }
                                        });
                                    },
                                    "发送并整理"
                                }
                            }
                        }
                    }
                } else if step_value == PageStep::Progress {
                    div { class: "memory-state memory-progress", role: "status", aria_live: "polite",
                        p { class: "memory-state-title", "{memory_ui::organize_progress_text(&role_name)}" }
                        p { class: "memory-state-text", "{memory_ui::ORGANIZE_PROGRESS_EXPLANATION}" }
                    }
                } else if step_value == PageStep::Proposal {
                    if let Some(proposal_value_ref) = proposal_value.as_ref() {
                        div {
                            class: "memory-panel memory-proposal",
                            h2 { class: "memory-panel-title", "整理结果 · 待你确认" }
                            p { class: "memory-panel-hint", "{proposal_range}" }
                            if organizing_any {
                                p { class: "memory-disabled-reason", "正在整理{organizer_name}的记忆；整理期间只能查看，不能保存或放弃提案。" }
                            }
                            div { class: "memory-select-row",
                                p { class: "memory-panel-hint", "逐项确认要写入记忆的内容" }
                                button {
                                    class: "memory-select-button",
                                    r#type: "button",
                                    disabled: proposal_saving_value || read_only,
                                    onclick: move |_| {
                                        if proposal_saving() || read_only {
                                            return;
                                        }
                                        let count = proposal().map(|view| view.items.len()).unwrap_or(0);
                                        if memory_ui::all_items_selected(&selection.peek(), count) {
                                            selection.set(memory_ui::clear_selection());
                                        } else {
                                            selection.set(memory_ui::select_all(count));
                                        }
                                    },
                                    "{proposal_select_label}"
                                }
                            }
                            div { class: "memory-proposal-list", role: "group", aria_label: "整理提案",
                                {
                                    proposal_value_ref.items.iter().map(|item| {
                                        let index = item.index;
                                        let checked = selected.contains(&index);
                                        let class = if checked { "memory-proposal-item memory-proposal-item-selected" } else { "memory-proposal-item" };
                                        let op_label = match item.op {
                                            MemoryProposalItemOp::Add => "新增",
                                            MemoryProposalItemOp::Change => "变化",
                                        };
                                        let entry = &item.entry;
                                        let kind_label = entry.kind.label();
                                        let title = entry.title.clone();
                                        let body = entry.body.clone();
                                        let time = entry.time.clone();
                                        let participants = entry.participants.join("、");
                                        let source_text = memory_ui::source_turns_text(&entry.source_turns);
                                        let old_line = item.old_entry.as_ref().map(|old| {
                                            format!("「{}」→ 过去（{}）", old.title, old.time)
                                        });
                                        rsx! {
                                            label { key: "{index}", class: "{class}",
                                                input {
                                                    class: "memory-proposal-checkbox",
                                                    r#type: "checkbox",
                                                    checked: checked,
                                                    disabled: proposal_saving_value || read_only,
                                                    onchange: move |event| {
                                                        if proposal_saving() || read_only {
                                                            return;
                                                        }
                                                        let current = selection();
                                                        if event.checked() == current.contains(&index) {
                                                            return;
                                                        }
                                                        selection.set(memory_ui::toggle_selected(
                                                            &current,
                                                            index,
                                                            proposal_items_count,
                                                        ));
                                                    },
                                                }
                                                span { class: "memory-proposal-content",
                                                    span { class: "memory-proposal-head",
                                                        span { "{op_label} · {kind_label}" }
                                                    }
                                                    if let Some(old_line) = old_line {
                                                        span { class: "memory-proposal-old", "{old_line}" }
                                                    }
                                                    span { class: "memory-proposal-title", "{title}" }
                                                    div { class: "memory-badges",
                                                        span { class: "memory-badge memory-badge-kind", "{kind_label}" }
                                                        span { class: "memory-badge memory-badge-state", "现在" }
                                                    }
                                                    span { class: "memory-meta", "时间：{time}" }
                                                    if !participants.is_empty() {
                                                        span { class: "memory-meta", "参与者：{participants}" }
                                                    }
                                                    span { class: "memory-meta", "{source_text}" }
                                                    span { class: "memory-body", "{body}" }
                                                }
                                            }
                                        }
                                    })
                                }
                            }
                            button {
                                class: "memory-expand",
                                r#type: "button",
                                aria_expanded: if proposal_show_body_value { "true" } else { "false" },
                                onclick: move |_| proposal_show_body.set(!proposal_show_body()),
                                if proposal_show_body_value { "收起本次发送内容" } else { "展开查看本次发送内容" }
                            }
                            if proposal_show_body_value {
                                pre { class: "memory-request-body", "{proposal_request_body}" }
                            }
                            p { class: "settings-hint", "{memory_ui::PROPOSAL_NOTE_TEXT}" }
                            if let Some(message) = proposal_error_value {
                                div { class: "settings-error memory-error", role: "alert", aria_live: "assertive", "{message}" }
                                if needs_recheck() {
                                    {recheck_button(recheck_token, false)}
                                }
                            }
                            div { class: "memory-actions-row",
                                button {
                                    class: "secondary-button",
                                    r#type: "button",
                                    disabled: proposal_saving_value || read_only,
                                    onclick: move |_| {
                                        if proposal_saving() || read_only {
                                            return;
                                        }
                                        let Some(proposal_value) = proposal() else {
                                            return;
                                        };
                                        proposal_saving.set(true);
                                        proposal_error.set(None);
                                        announcement.set(None);
                                        needs_recheck.set(false);
                                        let rx = request_memory_proposal_discard(proposal_value.token);
                                        spawn(async move {
                                            let outcome = match rx.await {
                                                Ok(outcome) => outcome,
                                                Err(_) => MemoryProposalDiscardOutcome::None,
                                            };
                                            let effect = discard_effect(discard_result(outcome));
                                            proposal_saving.set(false);
                                            if effect.close_proposal {
                                                proposal.set(None);
                                                selection.set(Vec::new());
                                                step.set(PageStep::Main);
                                            }
                                            if let Some(message) = effect.error {
                                                proposal_error.set(Some(message));
                                            }
                                            if effect.refresh {
                                                refresh.set(refresh() + 1);
                                            }
                                        });
                                    },
                                    "放弃"
                                }
                                button {
                                    class: "primary-button",
                                    r#type: "button",
                                    disabled: proposal_saving_value || read_only || selected.is_empty(),
                                    onclick: move |_| {
                                        if proposal_saving() || read_only {
                                            return;
                                        }
                                        let Some(proposal_value) = proposal() else {
                                            return;
                                        };
                                        let chosen = selection();
                                        if chosen.is_empty() {
                                            proposal_error.set(Some(memory_ui::PROPOSAL_NOTHING_SELECTED_TEXT));
                                            return;
                                        }
                                        proposal_saving.set(true);
                                        proposal_error.set(None);
                                        announcement.set(None);
                                        needs_recheck.set(false);
                                        let rx = request_memory_proposal_save(proposal_value.token, chosen);
                                        let blur_window = save_blur_window.clone();
                                        spawn(async move {
                                            let outcome = match rx.await {
                                                Ok(outcome) => outcome,
                                                Err(_) => MemoryProposalSaveOutcome::Busy,
                                            };
                                            let effect = proposal_save_effect(proposal_save_result(outcome));
                                            proposal_saving.set(false);
                                            if effect.close_proposal {
                                                proposal.set(None);
                                                selection.set(Vec::new());
                                                step.set(PageStep::Main);
                                            }
                                            if let Some(message) = effect.error {
                                                if effect.close_proposal {
                                                    page_error.set(Some(message));
                                                } else {
                                                    proposal_error.set(Some(message));
                                                }
                                            }
                                            if effect.refresh {
                                                refresh.set(refresh() + 1);
                                            }
                                            if let Some(message) = effect.announcement {
                                                announcement
                                                    .set(Some(message.to_string()));
                                                let _ = blur_window.webview.evaluate_script(BLUR_INPUT_JS);
                                            }
                                            if effect.needs_recheck {
                                                needs_recheck.set(true);
                                            }
                                        });
                                    },
                                    "{proposal_save_label}"
                                }
                            }
                        }
                    }
                } else if step_value == PageStep::TransferSelect {
                    div { class: "memory-panel memory-transfer-panel memory-transfer-select",
                        h2 { class: "memory-panel-title", "选择要交出的记忆" }
                        p { class: "settings-hint", "{memory_ui::TRANSFER_SELECT_NOTE_TEXT}" }
                        p { class: "memory-transfer-count", role: "status", aria_live: "polite", "{memory_ui::transfer_selection_label(transfer_selected_value.len())}" }
                        if transfer_candidates_loading && transfer_candidates_value.is_none() {
                            p { class: "memory-detail-state", role: "status", "正在读取可交出的记忆…" }
                        }
                        if let Some(message) = transfer_error_value.clone() {
                            div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                p { class: "memory-notice-text", "{message}" }
                                div { class: "memory-notice-actions",
                                    button {
                                        class: "secondary-button",
                                        r#type: "button",
                                        disabled: transfer_candidates_loading || transfer_writing_value || transfer_rechecking_value,
                                        onclick: move |_| {
                                            if ts.candidates_loading() || ts.writing() || ts.rechecking() {
                                                return;
                                            }
                                            ts.error.set(None);
                                            let snap = snapshot.peek();
                                            let token = snapshot_token(&snap);
                                            fetch_transfer_candidates(token, true, ts, step, refresh);
                                        },
                                        "重新读取"
                                    }
                                }
                            }
                        }
                        if transfer_candidates_value.is_none() && !transfer_candidates_loading && transfer_error_value.is_none() {
                            p { class: "memory-detail-state", "暂无可显示的记忆" }
                        }
                        if let Some(candidates) = transfer_candidates_value.as_ref() {
                            if candidates.is_empty() {
                                div { class: "memory-state", role: "status",
                                    p { class: "memory-state-title", "{memory_ui::TRANSFER_NO_MORE_TEXT}" }
                                }
                            } else {
                                div { class: "memory-select-row",
                                    p { class: "memory-panel-hint", "共 {candidates.len()} 条可交出；逐项确认要交出的记忆" }
                                    button {
                                        class: "memory-select-button",
                                        r#type: "button",
                                        disabled: transfer_candidates_loading || transfer_writing_value || transfer_rechecking_value,
                                        onclick: move |_| {
                                            if ts.candidates_loading() || ts.writing() || ts.rechecking() {
                                                return;
                                            }
                                            let Some(candidates) = (ts.candidates)() else {
                                                return;
                                            };
                                            let ids: Vec<String> = candidates
                                                .iter()
                                                .map(|candidate| candidate.entry.id.clone())
                                                .collect();
                                            let current = (ts.selected)();
                                            if memory_ui::transfer_all_selected(&current, candidates.len()) {
                                                ts.selected.set(memory_ui::transfer_clear_selection());
                                            } else {
                                                ts.selected.set(memory_ui::transfer_all_entry_ids(&ids));
                                            }
                                        },
                                        if memory_ui::transfer_all_selected(&transfer_selected_value, candidates.len()) { "全取消" } else { "全选" }
                                    }
                                }
                                div { class: "memory-transfer-candidates", role: "group", aria_label: "可交出的记忆",
                                    {
                                        candidates.iter().map(|candidate| {
                                            let id = candidate.entry.id.clone();
                                            let selected = transfer_selected_value.contains(&id);
                                            let title = candidate.entry.title.clone();
                                            let kind_label = candidate.entry.kind.label();
                                            let state_label = memory_ui::transfer_state_label(candidate.entry.state);
                                            let time = candidate.entry.time.clone();
                                            let participants = candidate.entry.participants.join("、");
                                            let source_verified = memory_ui::transfer_source_verified_text(candidate.entry.source_verified);
                                            let notices = memory_ui::transfer_source_notices(candidate.entry.source_verified, true);
                                            let origin = candidate.origin.clone();
                                            let class = if selected { "memory-transfer-candidate memory-transfer-candidate-selected" } else { "memory-transfer-candidate" };
                                            let toggle_id = id.clone();
                                            rsx! {
                                                label { key: "{id}", class: "{class}",
                                                    input {
                                                        class: "memory-proposal-checkbox",
                                                        r#type: "checkbox",
                                                        checked: selected,
                                                        disabled: transfer_candidates_loading || transfer_writing_value || transfer_rechecking_value,
                                                        onchange: move |event| {
                                                            if ts.writing() || ts.rechecking() {
                                                                return;
                                                            }
                                                            let current = (ts.selected)();
                                                            if event.checked() == current.contains(&toggle_id) {
                                                                return;
                                                            }
                                                            ts.selected.set(memory_ui::transfer_toggle_entry(&current, &toggle_id));
                                                        },
                                                    }
                                                    span { class: "memory-proposal-content",
                                                        span { class: "memory-proposal-title", "{title}" }
                                                        div { class: "memory-badges",
                                                            span { class: "memory-badge memory-badge-kind", "{kind_label}" }
                                                            span { class: "memory-badge memory-badge-state", "{state_label}" }
                                                        }
                                                        if !participants.is_empty() {
                                                            span { class: "memory-meta", "参与者：{participants}" }
                                                        }
                                                        span { class: "memory-meta", "时间：{time}" }
                                                        span { class: "memory-meta", "{source_verified}" }
                                                        if let Some(origin) = origin.as_ref() {
                                                            span { class: "memory-meta", "来源：{origin.label}" }
                                                            {memory_ui::transfer_origin_lines(origin).into_iter().map(|line| rsx! { span { class: "memory-meta memory-origin-line", "{line}" } })}
                                                        }
                                                        for notice in notices {
                                                            span { class: "memory-origin-notice", "{notice}" }
                                                        }
                                                    }
                                                }
                                            }
                                        })
                                    }
                                }
                            }
                        }
                        div { class: "memory-actions-row",
                            button {
                                class: "secondary-button",
                                r#type: "button",
                                disabled: transfer_writing_value || transfer_rechecking_value,
                                onclick: move |_| {
                                    if ts.writing() || ts.rechecking() {
                                        return;
                                    }
                                    cancel_transfer_flow(
                                        ts,
                                        step,
                                        pending_focus,
                                        suppress_title_focus,
                                        transfer_entry_enabled,
                                        snapshot,
                                    );
                                },
                                "取消"
                            }
                            button {
                                class: "primary-button",
                                r#type: "button",
                                disabled: !memory_ui::transfer_next_enabled(&transfer_selected_value, transfer_candidates_loading || transfer_writing_value || transfer_rechecking_value),
                                onclick: move |_| {
                                    if ts.candidates_loading() || ts.writing() || ts.rechecking() {
                                        return;
                                    }
                                    let selected = (ts.selected)();
                                    if selected.is_empty() {
                                        return;
                                    }
                                    let snap = snapshot.peek();
                                    let token = snapshot_token(&snap);
                                    ts.error.set(None);
                                    step.set(PageStep::TransferTarget);
                                    fetch_transfer_targets(token, selected, ts, step, refresh);
                                },
                                "下一步"
                            }
                        }
                    }
                } else if step_value == PageStep::TransferTarget {
                    div { class: "memory-panel memory-transfer-panel memory-transfer-target",
                        h2 { class: "memory-panel-title", "选择目标角色" }
                        p { class: "settings-hint", "{memory_ui::TRANSFER_TARGET_NOTE_TEXT}" }
                        p { class: "memory-transfer-count", role: "status", aria_live: "polite", "{memory_ui::transfer_selection_label(transfer_selected_value.len())}" }
                        p { class: "sr-only", role: "status", aria_live: "polite",
                            if let Some(target) = transfer_target_value.as_ref() {
                                "目标：{target.name}（{memory_ui::service_category_label(target.service_category)}）"
                            } else {
                                "尚未选择目标角色"
                            }
                        }
                        if transfer_targets_loading {
                            p { class: "memory-detail-state", role: "status", "正在读取可转交的角色…" }
                        }
                        if let Some(message) = transfer_error_value.clone() {
                            div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                p { class: "memory-notice-text", "{message}" }
                                div { class: "memory-notice-actions",
                                    button {
                                        class: "secondary-button",
                                        r#type: "button",
                                        disabled: transfer_targets_loading || transfer_writing_value || transfer_rechecking_value,
                                        onclick: move |_| {
                                            if ts.targets_loading() || ts.writing() || ts.rechecking() {
                                                return;
                                            }
                                            ts.error.set(None);
                                            let snap = snapshot.peek();
                                            let token = snapshot_token(&snap);
                                            fetch_transfer_targets(token, (ts.selected)(), ts, step, refresh);
                                        },
                                        "重新读取"
                                    }
                                }
                            }
                        }
                        if !transfer_targets_loading && transfer_error_value.is_none() && transfer_targets_value.is_empty() {
                            div { class: "memory-state", role: "status",
                                p { class: "memory-state-title", "{memory_ui::transfer_targets_empty_text(other_role_count)}" }
                            }
                        }
                        if !transfer_targets_value.is_empty() {
                            div { class: "memory-choice-list", role: "radiogroup", aria_label: "转交目标",
                                {
                                    transfer_targets_value.iter().map(|target| {
                                        let selected = transfer_target_value.as_ref().is_some_and(|value| value.role_id == target.role_id);
                                        let name = target.name.clone();
                                        let avatar = avatar_glyph(target.avatar);
                                        let service = memory_ui::service_category_label(target.service_category);
                                        let target_for_change = target.clone();
                                        let target_for_click = target.clone();
                                        let class = if selected { "memory-choice memory-choice-selected memory-target-choice" } else { "memory-choice memory-target-choice" };
                                        rsx! {
                                            label { key: "{target.role_id}", class: "{class}",
                                                input {
                                                    class: "sr-only settings-radio-input",
                                                    r#type: "radio",
                                                    name: "memory-transfer-target",
                                                    value: "{target.role_id}",
                                                    checked: selected,
                                                    disabled: transfer_targets_loading || transfer_writing_value || transfer_rechecking_value,
                                                    onchange: move |_| {
                                                        if ts.writing() || ts.rechecking() {
                                                            return;
                                                        }
                                                        ts.target.set(Some(target_for_change.clone()));
                                                        ts.error.set(None);
                                                    },
                                                    onclick: move |_| {
                                                        if ts.writing() || ts.rechecking() {
                                                            return;
                                                        }
                                                        ts.target.set(Some(target_for_click.clone()));
                                                        ts.error.set(None);
                                                    },
                                                }
                                                span { class: "settings-radio-mark", aria_hidden: "true" }
                                                span { class: "memory-target-avatar", aria_hidden: "true", "{avatar}" }
                                                span { class: "memory-choice-body",
                                                    span { class: "memory-choice-label", "{name}" }
                                                    span { class: "memory-choice-help", "{service}" }
                                                }
                                            }
                                        }
                                    })
                                }
                            }
                        }
                        div { class: "memory-actions-row",
                            button {
                                class: "secondary-button",
                                r#type: "button",
                                disabled: transfer_writing_value || transfer_rechecking_value,
                                onclick: move |_| {
                                    if ts.writing() || ts.rechecking() {
                                        return;
                                    }
                                    cancel_transfer_flow(
                                        ts,
                                        step,
                                        pending_focus,
                                        suppress_title_focus,
                                        transfer_entry_enabled,
                                        snapshot,
                                    );
                                },
                                "取消"
                            }
                            button {
                                class: "primary-button",
                                r#type: "button",
                                disabled: transfer_target_value.is_none() || !memory_ui::transfer_next_enabled(&transfer_selected_value, transfer_targets_loading || transfer_preview_loading || transfer_writing_value || transfer_rechecking_value),
                                onclick: move |_| {
                                    if ts.targets_loading() || ts.preview_loading() || ts.writing() || ts.rechecking() {
                                        return;
                                    }
                                    let Some(target) = (ts.target)() else {
                                        return;
                                    };
                                    let selected = (ts.selected)();
                                    if selected.is_empty() {
                                        return;
                                    }
                                    let snap = snapshot.peek();
                                    let token = snapshot_token(&snap);
                                    ts.error.set(None);
                                    fetch_transfer_preview(token, selected, target.role_id, ts, step, refresh);
                                },
                                if transfer_preview_loading { "正在生成预览…" } else { "下一步" }
                            }
                        }
                    }
                } else if step_value == PageStep::TransferPreview {
                    if let Some(preview) = transfer_preview_value.as_ref() {
                        div { class: "memory-panel memory-transfer-panel memory-transfer-preview",
                            h2 { class: "memory-panel-title", "确认交给{preview.target_role_name}这些记忆？" }
                            p { class: "sr-only", role: "status", aria_live: "polite", "来自{preview.source_role_name}的 {preview.items.len()} 条记忆，目标{preview.target_role_name}（{memory_ui::service_category_label(preview.target_service)}）" }
                            if transfer_writing_value {
                                p { class: "sr-only", role: "status", aria_live: "assertive", "{memory_ui::transfer_writing_text(&preview.target_role_name)}" }
                            }
                            div { class: "memory-service-box",
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "来源" }
                                    span { class: "memory-service-value", "{preview.source_role_name}" }
                                }
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "目标" }
                                    span { class: "memory-service-value", "{avatar_glyph(preview.target_avatar)} {preview.target_role_name}（{memory_ui::service_category_label(preview.target_service)}）" }
                                }
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "条目" }
                                    span { class: "memory-service-value", "共 {preview.items.len()} 条；新增 {preview.new_count} 条；已有相同副本 {preview.duplicate_count} 条" }
                                }
                                div { class: "memory-service-row",
                                    span { class: "memory-service-label", "转交时间" }
                                    span { class: "memory-service-value", "{preview.transferred_at}" }
                                }
                            }
                            if let Some(message) = transfer_error_value.clone() {
                                div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                    p { class: "memory-notice-text", "{message}" }
                                }
                            }
                            if preview.all_duplicates {
                                p { class: "memory-disabled-reason", "{memory_ui::transfer_all_duplicates_text(&preview.target_role_name)}" }
                            }
                            div { class: "memory-transfer-preview-items",
                                {
                                    preview.items.iter().enumerate().map(|(index, item)| {
                                        let unverified_notice = if item.source_verified { None } else { Some(memory_ui::TRANSFER_UNVERIFIED_NOTICE) };
                                        let duplicate_text = item.duplicate.as_ref().map(|duplicate| memory_ui::transfer_duplicate_text(&preview.target_role_name, duplicate.different_route));
                                        rsx! {
                                            div { key: "{index}", class: "memory-transfer-preview-item",
                                                h3 { class: "memory-section-title", "{item.source_title}" }
                                                p { class: "memory-meta", "{memory_ui::transfer_source_verified_text(item.source_verified)}" }
                                                if let Some(notice) = unverified_notice {
                                                    p { class: "memory-origin-notice", "{notice}" }
                                                }
                                                if let Some(duplicate) = duplicate_text {
                                                    p { class: "memory-origin-notice", "{duplicate}" }
                                                }
                                                pre { class: "memory-request-body", "{item.markdown}" }
                                            }
                                        }
                                    })
                                }
                            }
                            div { class: "memory-transfer-notes",
                                {
                                    memory_ui::transfer_confirm_notes(
                                        &preview.source_role_name,
                                        &preview.target_role_name,
                                        preview.items.len(),
                                        preview.target_service,
                                    )
                                    .into_iter()
                                    .map(|line| rsx! { p { class: "memory-panel-hint", "{line}" } })
                                }
                            }
                            div { class: "memory-actions-row",
                                if transfer_result_pending_value {
                                    button {
                                        class: "primary-button",
                                        r#type: "button",
                                        disabled: saving_value || transfer_writing_value || transfer_rechecking_value,
                                        onmounted: move |event| {
                                            if ts.result_pending() {
                                                focus_element(event.data());
                                            }
                                        },
                                        onclick: move |_| {
                                            if ts.writing() || ts.rechecking() {
                                                return;
                                            }
                                            let Some(preview) = (ts.preview)() else {
                                                return;
                                            };
                                            let snap = snapshot.peek();
                                            let token = snapshot_token(&snap);
                                            recheck_transfer_pending_result(
                                                token,
                                                preview.target_role_id,
                                                preview.preview_id,
                                                preview.source_role_name.clone(),
                                                preview.items.len(),
                                                ts,
                                                step,
                                                refresh,
                                                announcement,
                                                pending_focus_after_view,
                                                suppress_title_focus,
                                            );
                                        },
                                        if transfer_rechecking_value { "正在检查…" } else { "重新检查" }
                                    }
                                } else {
                                    button {
                                        class: "secondary-button",
                                        r#type: "button",
                                        disabled: transfer_writing_value || transfer_rechecking_value,
                                        onmounted: move |event| focus_element(event.data()),
                                        onclick: move |_| {
                                            if ts.writing() || ts.rechecking() {
                                                return;
                                            }
                                            cancel_transfer_flow(
                                                ts,
                                                step,
                                                pending_focus,
                                                suppress_title_focus,
                                                transfer_entry_enabled,
                                                snapshot,
                                            );
                                        },
                                        "取消"
                                    }
                                    button {
                                        class: "primary-button",
                                        r#type: "button",
                                        disabled: !memory_ui::transfer_confirm_enabled(preview.all_duplicates, transfer_writing_value) || transfer_rechecking_value || transfer_preview_loading,
                                        onclick: move |_| {
                                            if ts.writing() || ts.rechecking() || ts.preview_loading() {
                                                return;
                                            }
                                            let Some(preview) = (ts.preview)() else {
                                                return;
                                            };
                                            if !memory_ui::transfer_confirm_enabled(preview.all_duplicates, ts.writing()) {
                                                return;
                                            }
                                            ts.writing.set(true);
                                            ts.error.set(None);
                                            ts.banner_error.set(None);
                                            announcement.set(None);
                                            let epoch = ts.epoch();
                                            let preview_id = preview.preview_id;
                                            let token = preview.token;
                                            let source_name = preview.source_role_name.clone();
                                            let target_name = preview.target_role_name.clone();
                                            let target_role_id = preview.target_role_id;
                                            let item_count = preview.items.len();
                                            let rx = request_memory_transfer_confirm(token, preview_id);
                                            spawn(async move {
                                                let outcome = match rx.await {
                                                    Ok(outcome) => outcome,
                                                    Err(_) => TransferConfirmOutcome::PendingVerification {
                                                        target_role_id,
                                                        target_role_name: target_name.clone(),
                                                        count: item_count,
                                                    },
                                                };
                                                if !memory_ui::response_is_current(epoch, ts.epoch()) {
                                                    return;
                                                }
                                                ts.writing.set(false);
                                                match outcome {
                                                    TransferConfirmOutcome::Committed { target_role_name, count, .. } => {
                                                        discard_transfer_previews(
                                                            token,
                                                            Some(target_role_id),
                                                            Some(preview_id),
                                                        );
                                                        reset_transfer_flow(ts);
                                                        ts.banner_error.set(None);
                                                        step.set(PageStep::Main);
                                                        announcement.set(Some(memory_ui::transfer_success_text(&target_role_name, count)));
                                                        pending_focus_after_view.set(Some(FocusTarget::TransferEntry));
                                                        suppress_title_focus.set(true);
                                                        refresh.set(refresh() + 1);
                                                    }
                                                    TransferConfirmOutcome::PendingVerification { target_role_name, .. } => {
                                                        ts.result_pending.set(true);
                                                        ts.error.set(Some(memory_ui::transfer_pending_text(&target_role_name)));
                                                        refresh.set(refresh() + 1);
                                                    }
                                                    TransferConfirmOutcome::NotSaved { target_role_name, .. } => {
                                                        ts.result_pending.set(false);
                                                        ts.error.set(Some(memory_ui::transfer_not_saved_text(&source_name, &target_role_name)));
                                                    }
                                                    TransferConfirmOutcome::Rejected(rejection) => {
                                                        let effect = memory_ui::transfer_rejection_effect(rejection, &source_name, &target_name);
                                                        let action = effect.action;
                                                        let text = effect.text;
                                                        match action {
                                                            TransferRejectionAction::Stay => {
                                                                ts.error.set(Some(text));
                                                            }
                                                            TransferRejectionAction::BackToSelect => {
                                                                ts.targets.set(Vec::new());
                                                                ts.target.set(None);
                                                                ts.preview.set(None);
                                                                ts.result_pending.set(false);
                                                                ts.error.set(Some(text));
                                                                step.set(PageStep::TransferSelect);
                                                                let current_token = {
                                                                    let snap = snapshot.peek();
                                                                    snapshot_token(&snap)
                                                                };
                                                                discard_transfer_previews(
                                                                    current_token,
                                                                    Some(target_role_id),
                                                                    Some(preview_id),
                                                                );
                                                                ts.flow_token.set(Some(current_token));
                                                                fetch_transfer_candidates(current_token, true, ts, step, refresh);
                                                            }
                                                            TransferRejectionAction::BackToTarget => {
                                                                ts.target.set(None);
                                                                ts.preview.set(None);
                                                                ts.result_pending.set(false);
                                                                ts.error.set(Some(text));
                                                                step.set(PageStep::TransferTarget);
                                                                let (current_token, selected) = {
                                                                    let snap = snapshot.peek();
                                                                    (snapshot_token(&snap), (ts.selected)())
                                                                };
                                                                discard_transfer_previews(
                                                                    current_token,
                                                                    Some(target_role_id),
                                                                    Some(preview_id),
                                                                );
                                                                ts.flow_token.set(Some(current_token));
                                                                fetch_transfer_targets(current_token, selected, ts, step, refresh);
                                                            }
                                                            TransferRejectionAction::Repreview => {
                                                                ts.result_pending.set(false);
                                                                ts.error.set(Some(text));
                                                                let (current_token, selected) = {
                                                                    let snap = snapshot.peek();
                                                                    (snapshot_token(&snap), (ts.selected)())
                                                                };
                                                                discard_transfer_previews(
                                                                    current_token,
                                                                    Some(target_role_id),
                                                                    Some(preview_id),
                                                                );
                                                                ts.flow_token.set(Some(current_token));
                                                                fetch_transfer_preview(current_token, selected, target_role_id, ts, step, refresh);
                                                            }
                                                            TransferRejectionAction::ExitToMain => {
                                                                let current_token = {
                                                                    let snap = snapshot.peek();
                                                                    snapshot_token(&snap)
                                                                };
                                                                discard_transfer_previews(
                                                                    current_token,
                                                                    Some(target_role_id),
                                                                    Some(preview_id),
                                                                );
                                                                reset_transfer_flow(ts);
                                                                ts.banner_error.set(Some(text));
                                                                pending_focus_after_view.set(None);
                                                                suppress_title_focus.set(false);
                                                                step.set(PageStep::Main);
                                                                refresh.set(refresh() + 1);
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                        },
                                        if transfer_writing_value { "{memory_ui::transfer_writing_text(&preview.target_role_name)}" } else { "{memory_ui::transfer_confirm_label(&preview.target_role_name)}" }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "memory-panel memory-transfer-panel",
                            if let Some(message) = transfer_error_value.clone() {
                                div { class: "memory-notice memory-notice-error", role: "alert", aria_live: "assertive",
                                    p { class: "memory-notice-text", "{message}" }
                                }
                            } else {
                                p { class: "memory-detail-state", role: "status", "正在读取预览…" }
                            }
                            div { class: "memory-actions-row",
                                button {
                                    class: "secondary-button",
                                    r#type: "button",
                                    onclick: move |_| {
                                        cancel_transfer_flow(
                                            ts,
                                            step,
                                            pending_focus,
                                            suppress_title_focus,
                                            transfer_entry_enabled,
                                            snapshot,
                                        );
                                    },
                                    "返回"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

//! 单对话模块装配：规则、协议、存储、控制器常驻；界面与 JNI 只在 Android 目标编译。

pub mod controller;
pub mod conversation;
pub mod protocol;
pub mod store;

pub use self::controller::ChatSnapshot;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod ui;

#[cfg(target_os = "android")]
pub use ui::{ChatPage, SettingsPage};

#[cfg(target_os = "android")]
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "android")]
use tokio::sync::{mpsc, oneshot};

#[cfg(target_os = "android")]
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

#[cfg(target_os = "android")]
use self::controller::{
    ChatController, RetryOutcome, RetryRejection, SaveSettingsOutcome, SendOutcome, SendRejection,
};
#[cfg(target_os = "android")]
use self::protocol::{ReasoningEffortUpdate, RolePromptUpdate};
#[cfg(target_os = "android")]
use self::store::Store;

#[cfg(target_os = "android")]
enum Command {
    Send {
        text: String,
        reply: oneshot::Sender<SendOutcome>,
    },
    Retry {
        reply: oneshot::Sender<RetryOutcome>,
    },
    SaveSettings {
        base_url: String,
        model: String,
        api_key: String,
        stream_enabled: Option<bool>,
        reasoning_effort: ReasoningEffortUpdate,
        role_prompt: RolePromptUpdate,
        reply: oneshot::Sender<SaveSettingsOutcome>,
    },
    StreamData {
        attempt_id: u64,
        data: String,
    },
    FlushStream {
        attempt_id: u64,
    },
    Result {
        attempt_id: u64,
        result_json: String,
    },
    Expire {
        attempt_id: u64,
    },
}

#[cfg(target_os = "android")]
struct Runtime {
    cmd_tx: mpsc::UnboundedSender<Command>,
    ui_rx: Mutex<Option<mpsc::UnboundedReceiver<ChatSnapshot>>>,
}

#[cfg(target_os = "android")]
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// 首次进入对话页时启动进程内工作线程并读取本机对话与配置；只启动一次。
/// 冷启动直接进入对话主界面，因此启动时会读取本机配置摘要（不发起网络请求）。
#[cfg(target_os = "android")]
pub fn start() -> Option<mpsc::UnboundedReceiver<ChatSnapshot>> {
    let runtime = RUNTIME.get_or_init(|| {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let worker_cmd_tx = cmd_tx.clone();
        let store = Store::new(crate::platform::no_backup_dir().join("chat"));
        let _ = std::thread::Builder::new()
            .name("mina-chat".to_string())
            .spawn(move || worker_loop(store, cmd_rx, ui_tx, worker_cmd_tx));
        Runtime {
            cmd_tx,
            ui_rx: Mutex::new(Some(ui_rx)),
        }
    });
    runtime.ui_rx.lock().ok()?.take()
}

#[cfg(target_os = "android")]
fn worker_loop(
    store: Store,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    ui_tx: mpsc::UnboundedSender<ChatSnapshot>,
    cmd_tx: mpsc::UnboundedSender<Command>,
) {
    let mut controller = ChatController::new(
        store,
        Box::new(android::AndroidSettingsGateway),
        Box::new(android::AndroidTransportGateway),
    );
    let initial = controller.load();
    let _ = ui_tx.send(initial.clone());
    let mut last_sent = initial;
    let mut last_stream_emit: Option<Instant> = None;
    let mut flush_pending: Option<u64> = None;
    while let Some(command) = cmd_rx.blocking_recv() {
        match command {
            Command::Send { text, reply } => {
                let outcome = controller.send_message(&text);
                if let SendOutcome::Accepted { attempt_id } = outcome {
                    last_stream_emit = None;
                    flush_pending = None;
                    schedule_expiry(
                        cmd_tx.clone(),
                        attempt_id,
                        controller.pending_stream_enabled(),
                    );
                }
                publish_snapshot(&ui_tx, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::Retry { reply } => {
                let outcome = controller.retry();
                if let RetryOutcome::Accepted { attempt_id } = outcome {
                    last_stream_emit = None;
                    flush_pending = None;
                    schedule_expiry(
                        cmd_tx.clone(),
                        attempt_id,
                        controller.pending_stream_enabled(),
                    );
                }
                publish_snapshot(&ui_tx, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::SaveSettings {
                base_url,
                model,
                api_key,
                stream_enabled,
                reasoning_effort,
                role_prompt,
                reply,
            } => {
                let outcome = controller.save_settings_with_stream_and_effort_and_role(
                    &base_url,
                    &model,
                    &api_key,
                    stream_enabled,
                    reasoning_effort,
                    role_prompt,
                );
                publish_snapshot(&ui_tx, &mut last_sent, &controller);
                let _ = reply.send(outcome);
            }
            Command::StreamData { attempt_id, data } => {
                controller.on_stream_data(attempt_id, &data);
                let snapshot = controller.snapshot();
                if snapshot != last_sent {
                    let now = Instant::now();
                    let due = last_stream_emit.map_or(true, |last| {
                        now.duration_since(last) >= STREAM_FLUSH_INTERVAL
                    });
                    if due {
                        let _ = ui_tx.send(snapshot.clone());
                        last_sent = snapshot;
                        last_stream_emit = Some(now);
                        flush_pending = None;
                    } else if flush_pending != Some(attempt_id) {
                        schedule_flush(cmd_tx.clone(), attempt_id);
                        flush_pending = Some(attempt_id);
                    }
                }
            }
            Command::FlushStream { attempt_id } => {
                let due = last_stream_emit.map_or(true, |last| {
                    Instant::now().duration_since(last) >= STREAM_FLUSH_INTERVAL
                });
                if due && flush_pending == Some(attempt_id) {
                    flush_pending = None;
                    let snapshot = controller.snapshot();
                    if snapshot != last_sent {
                        let _ = ui_tx.send(snapshot.clone());
                        last_sent = snapshot;
                        last_stream_emit = Some(Instant::now());
                    }
                }
            }
            Command::Result {
                attempt_id,
                result_json,
            } => {
                controller.on_result(attempt_id, &result_json);
                if !controller.pending_stream_enabled() {
                    last_stream_emit = None;
                    flush_pending = None;
                }
                publish_snapshot(&ui_tx, &mut last_sent, &controller);
            }
            Command::Expire { attempt_id } => {
                if controller.expire_attempt(attempt_id) {
                    last_stream_emit = None;
                    flush_pending = None;
                    publish_snapshot(&ui_tx, &mut last_sent, &controller);
                }
            }
        }
    }
}

/// 兜底计时：非流式 100 秒（传输层 90 秒 + 余量）；流式 310 秒（总时限 300 秒 + 余量）。
#[cfg(target_os = "android")]
fn schedule_expiry(cmd_tx: mpsc::UnboundedSender<Command>, attempt_id: u64, streaming: bool) {
    let wait = if streaming { 310 } else { 100 };
    let _ = std::thread::Builder::new()
        .name("mina-chat-timer".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(wait));
            let _ = cmd_tx.send(Command::Expire { attempt_id });
        });
}

/// 合并高频流式增量：约 50ms 发一次刷新，首段与终态立即刷新。
#[cfg(target_os = "android")]
fn schedule_flush(cmd_tx: mpsc::UnboundedSender<Command>, attempt_id: u64) {
    let _ = std::thread::Builder::new()
        .name("mina-chat-flush".to_string())
        .spawn(move || {
            std::thread::sleep(STREAM_FLUSH_INTERVAL);
            let _ = cmd_tx.send(Command::FlushStream { attempt_id });
        });
}

#[cfg(target_os = "android")]
fn publish_snapshot(
    ui_tx: &mpsc::UnboundedSender<ChatSnapshot>,
    last_sent: &mut ChatSnapshot,
    controller: &ChatController,
) {
    let snapshot = controller.snapshot();
    let _ = ui_tx.send(snapshot.clone());
    *last_sent = snapshot;
}

#[cfg(target_os = "android")]
pub fn request_send(text: String) -> oneshot::Receiver<SendOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Send { text, reply });
        }
        None => {
            let _ = reply.send(SendOutcome::Rejected(SendRejection::Unavailable));
        }
    }
    rx
}

#[cfg(target_os = "android")]
pub fn request_retry() -> oneshot::Receiver<RetryOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::Retry { reply });
        }
        None => {
            let _ = reply.send(RetryOutcome::Rejected(RetryRejection::Unavailable));
        }
    }
    rx
}

#[cfg(target_os = "android")]
/// 旧界面保存入口：省略 reasoningEffort 与 rolePrompt。
pub fn request_save_settings(
    base_url: String,
    model: String,
    api_key: String,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_stream_and_effort_and_role(
        base_url,
        model,
        api_key,
        None,
        ReasoningEffortUpdate::Omitted,
        RolePromptUpdate::Omitted,
    )
}

#[cfg(target_os = "android")]
/// 界面显式提交流式开关；`None` 时请求省略 `streamEnabled`。
pub fn request_save_settings_with_stream(
    base_url: String,
    model: String,
    api_key: String,
    stream_enabled: Option<bool>,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_stream_and_effort_and_role(
        base_url,
        model,
        api_key,
        stream_enabled,
        ReasoningEffortUpdate::Omitted,
        RolePromptUpdate::Omitted,
    )
}

#[cfg(target_os = "android")]
/// 界面显式提交思考强度更新（值或 Clear）；旧调用保持缺省语义。
pub fn request_save_settings_with_effort(
    base_url: String,
    model: String,
    api_key: String,
    reasoning_effort: ReasoningEffortUpdate,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_stream_and_effort_and_role(
        base_url,
        model,
        api_key,
        None,
        reasoning_effort,
        RolePromptUpdate::Omitted,
    )
}

#[cfg(target_os = "android")]
/// 界面显式提交角色文本（空/全空白由保存校验转为清空）；旧调用保持缺省语义。
pub fn request_save_settings_with_role(
    base_url: String,
    model: String,
    api_key: String,
    role_prompt: RolePromptUpdate,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_stream_and_effort_and_role(
        base_url,
        model,
        api_key,
        None,
        ReasoningEffortUpdate::Omitted,
        role_prompt,
    )
}

#[cfg(target_os = "android")]
/// 组合保存：流式开关与思考强度一次提交，保留旧角色。
pub fn request_save_settings_with_stream_and_effort(
    base_url: String,
    model: String,
    api_key: String,
    stream_enabled: Option<bool>,
    reasoning_effort: ReasoningEffortUpdate,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_stream_and_effort_and_role(
        base_url,
        model,
        api_key,
        stream_enabled,
        reasoning_effort,
        RolePromptUpdate::Omitted,
    )
}

#[cfg(target_os = "android")]
/// 组合保存：流式开关、思考强度与角色一次提交，供设置页使用。
pub fn request_save_settings_with_stream_and_effort_and_role(
    base_url: String,
    model: String,
    api_key: String,
    stream_enabled: Option<bool>,
    reasoning_effort: ReasoningEffortUpdate,
    role_prompt: RolePromptUpdate,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::SaveSettings {
                base_url,
                model,
                api_key,
                stream_enabled,
                reasoning_effort,
                role_prompt,
                reply,
            });
        }
        None => {
            let _ = reply.send(SaveSettingsOutcome::Storage);
        }
    }
    rx
}

/// Kotlin 流式数据回调只快速入队；工作线程按顺序合并刷新。
#[cfg(target_os = "android")]
pub(super) fn enqueue_stream_data(attempt_id: u64, data: String) {
    if let Some(runtime) = RUNTIME.get() {
        let _ = runtime
            .cmd_tx
            .send(Command::StreamData { attempt_id, data });
    }
}

/// Kotlin 传输回调只快速入队；工作线程按顺序处理，不阻塞、不碰界面。
#[cfg(target_os = "android")]
pub(super) fn enqueue_result(attempt_id: u64, result_json: String) {
    if let Some(runtime) = RUNTIME.get() {
        let _ = runtime.cmd_tx.send(Command::Result {
            attempt_id,
            result_json,
        });
    }
}

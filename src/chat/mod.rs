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
use self::controller::{
    ChatController, RetryOutcome, RetryRejection, SaveSettingsOutcome, SendOutcome, SendRejection,
};
#[cfg(target_os = "android")]
use self::protocol::ReasoningEffortUpdate;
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
        reasoning_effort: ReasoningEffortUpdate,
        reply: oneshot::Sender<SaveSettingsOutcome>,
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
/// 首页不调用这里，因此不会在启动时访问密钥。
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
    controller.load();
    let _ = ui_tx.send(controller.snapshot());
    while let Some(command) = cmd_rx.blocking_recv() {
        match command {
            Command::Send { text, reply } => {
                let outcome = controller.send_message(&text);
                if let SendOutcome::Accepted { attempt_id } = outcome {
                    schedule_expiry(cmd_tx.clone(), attempt_id);
                }
                let _ = ui_tx.send(controller.snapshot());
                let _ = reply.send(outcome);
            }
            Command::Retry { reply } => {
                let outcome = controller.retry();
                if let RetryOutcome::Accepted { attempt_id } = outcome {
                    schedule_expiry(cmd_tx.clone(), attempt_id);
                }
                let _ = ui_tx.send(controller.snapshot());
                let _ = reply.send(outcome);
            }
            Command::SaveSettings {
                base_url,
                model,
                api_key,
                reasoning_effort,
                reply,
            } => {
                let outcome = controller.save_settings_with_effort(
                    &base_url,
                    &model,
                    &api_key,
                    reasoning_effort,
                );
                let _ = ui_tx.send(controller.snapshot());
                let _ = reply.send(outcome);
            }
            Command::Result {
                attempt_id,
                result_json,
            } => {
                controller.on_result(attempt_id, &result_json);
                let _ = ui_tx.send(controller.snapshot());
            }
            Command::Expire { attempt_id } => {
                if controller.expire_attempt(attempt_id) {
                    let _ = ui_tx.send(controller.snapshot());
                }
            }
        }
    }
}

/// 100 秒兜底计时：传输层应在 90 秒内断开并回调；只在回调丢失时标记超时。
#[cfg(target_os = "android")]
fn schedule_expiry(cmd_tx: mpsc::UnboundedSender<Command>, attempt_id: u64) {
    let _ = std::thread::Builder::new()
        .name("mina-chat-timer".to_string())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(100));
            let _ = cmd_tx.send(Command::Expire { attempt_id });
        });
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
/// 旧界面保存入口：省略 reasoningEffort。
pub fn request_save_settings(
    base_url: String,
    model: String,
    api_key: String,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    request_save_settings_with_effort(base_url, model, api_key, ReasoningEffortUpdate::Omitted)
}

#[cfg(target_os = "android")]
/// 界面显式提交思考强度更新（值或 Clear）；旧调用保持缺省语义。
pub fn request_save_settings_with_effort(
    base_url: String,
    model: String,
    api_key: String,
    reasoning_effort: ReasoningEffortUpdate,
) -> oneshot::Receiver<SaveSettingsOutcome> {
    let (reply, rx) = oneshot::channel();
    match RUNTIME.get() {
        Some(runtime) => {
            let _ = runtime.cmd_tx.send(Command::SaveSettings {
                base_url,
                model,
                api_key,
                reasoning_effort,
                reply,
            });
        }
        None => {
            let _ = reply.send(SaveSettingsOutcome::Storage);
        }
    }
    rx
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

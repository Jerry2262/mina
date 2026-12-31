//! 聊天 JNI 适配：注册 Kotlin `ChatBridge`、调用设置/传输方法、接收流式数据与异步结果并入队。
//! 只传 JSON、请求标识、尝试编号与固定阶段名；JNI 失败/异常映射为固定状态或错误，不记录正文。
//!
//! 与 Kotlin 侧一致的契约（包 `com.jerry.mina.chat`）：
//! - `MainActivity.nativeRegisterChatBridge(bridge: ChatBridge)`：Rust 保存全局引用。
//! - `ChatBridge.settingsSummary(): String`：设置 v2 摘要 JSON（§3.1）。
//! - `ChatBridge.saveSettings(requestJson: String): String`：原子保存 §3.2；响应
//!   `{ok:true, summary}` 或 `{ok:false, error}`；JNI 调用失败按 Unknown 处理（触发核实）。
//! - `ChatBridge.selectRole(roleId: Long, settingsVersion: Long): String`：只提交选中角色；
//!   响应同 save；JNI 调用失败按 Unknown 处理。
//! - `ChatBridge.recheckSettings(): String`：同步核实后返回摘要；JNI 失败按 unreadable。
//! - `ChatBridge.readProfile(): String`：读取共享个人档案；JNI 失败按 unreadable。
//! - `ChatBridge.saveProfile(requestJson: String): String`：原子保存个人档案；
//!   JNI 调用失败按 Unknown 处理（触发核实）。
//! - `ChatBridge.send(requestId, attemptId, clearGeneration, roleId, serviceId, credentialVersion,
//!   endpointUrl, requestBody): Unit`：异步发起并锁定角色/服务/凭据版本；之后恰好一次终态回调。
//! - `ChatBridge.revokeWrites(upToGeneration, roleIdsCsv, timeoutMs): Boolean`：只撤销/释放所列角色。
//! - Rust 导出 `ChatBridge.nativeOnStreamData(requestId: Long, data: String)` 与
//!   `ChatBridge.nativeOnResult(requestId: Long, resultJson: String)`：只快速入队。
//! - 阶段证据经 `nativeOnStage(requestId, stage)` 转发，阶段为 `pre_write`/`written`/`response`。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use jni::objects::{GlobalRef, JObject, JString, JValue};
use jni::sys::jlong;
use jni::{JNIEnv, JavaVM};

use super::controller::{SettingsGateway, TransportGateway};
use super::protocol::{self, ProfileRead, SaveProfileError, SaveSettingsError, SettingsState};

struct Bridge {
    vm: JavaVM,
    bridge: GlobalRef,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

pub(super) struct AndroidSettingsGateway;
pub(super) struct AndroidTransportGateway;

/// MainActivity.nativeRegisterChatBridge(bridge: ChatBridge)
/// 保存桥对象的全局引用；进程内只注册一次。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_MainActivity_nativeRegisterChatBridge(
    env: JNIEnv,
    _this: JObject,
    bridge: JObject,
) {
    let result = catch_unwind(AssertUnwindSafe(|| register_bridge(&env, &bridge)));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(())) | Err(_) => {
            let _ = env.exception_clear();
            eprintln!("mina: chat bridge registration failed");
        }
    }
}

fn register_bridge(env: &JNIEnv, bridge: &JObject) -> Result<(), ()> {
    if bridge.is_null() {
        return Err(());
    }
    let vm = env.get_java_vm().map_err(|_| ())?;
    let global = env.new_global_ref(bridge).map_err(|_| ())?;
    if env.exception_check().map_err(|_| ())? {
        let _ = env.exception_clear();
        return Err(());
    }
    let _ = BRIDGE.set(Bridge { vm, bridge: global });
    Ok(())
}

/// ChatBridge.nativeOnResult(requestId: Long, resultJson: String)
/// 只复制字符串并入队；跨 FFI 捕获 panic，不阻塞、不回调 Kotlin、不碰界面。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_chat_ChatBridge_nativeOnResult(
    mut env: JNIEnv,
    _this: JObject,
    request_id: jlong,
    result_json: JString,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if request_id <= 0 {
            return;
        }
        let json: String = match env.get_string(&result_json) {
            Ok(text) => text.into(),
            Err(_) => {
                let _ = env.exception_clear();
                r#"{"ok":false,"error":"internal"}"#.to_string()
            }
        };
        super::enqueue_result(request_id as u64, json);
    }));
    if result.is_err() {
        let _ = env.exception_clear();
    }
}

/// ChatBridge.nativeOnStreamData(requestId: Long, data: String)
/// 只复制字符串并入队；跨 FFI 捕获 panic，不阻塞、不回调 Kotlin、不碰界面、不记录正文。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_chat_ChatBridge_nativeOnStreamData(
    mut env: JNIEnv,
    _this: JObject,
    request_id: jlong,
    data: JString,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if request_id <= 0 {
            return;
        }
        let data: String = match env.get_string(&data) {
            Ok(text) => text.into(),
            Err(_) => {
                let _ = env.exception_clear();
                super::enqueue_result(
                    request_id as u64,
                    r#"{"ok":false,"error":"internal"}"#.to_string(),
                );
                return;
            }
        };
        super::enqueue_stream_data(request_id as u64, data);
    }));
    if result.is_err() {
        let _ = env.exception_clear();
    }
}

/// ChatBridge.nativeOnStage(requestId: Long, stage: String)
/// 只转发阶段名；阶段事实不携带正文、响应、请求头或密钥。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_chat_ChatBridge_nativeOnStage(
    mut env: JNIEnv,
    _this: JObject,
    request_id: jlong,
    stage: JString,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if request_id <= 0 {
            return;
        }
        let stage: String = match env.get_string(&stage) {
            Ok(text) => text.into(),
            Err(_) => {
                let _ = env.exception_clear();
                return;
            }
        };
        super::enqueue_stage(request_id as u64, stage);
    }));
    if result.is_err() {
        let _ = env.exception_clear();
    }
}

impl SettingsGateway for AndroidSettingsGateway {
    fn summary(&mut self) -> SettingsState {
        match call_string_method("settingsSummary", "()Ljava/lang/String;", &[]) {
            Some(json) => protocol::parse_settings_summary(&json),
            None => SettingsState::Unreadable,
        }
    }

    fn save(&mut self, request_json: &str) -> Result<SettingsState, SaveSettingsError> {
        let Some(json) = save_settings_string(request_json) else {
            // 发送/执行不确定：写入可能已替换，必须重新核实。
            return Err(SaveSettingsError::Unknown);
        };
        protocol::parse_save_settings_response(&json)
    }

    fn select_role(
        &mut self,
        role_id: u64,
        settings_version: u64,
    ) -> Result<SettingsState, SaveSettingsError> {
        let Some(json) = call_string_method(
            "selectRole",
            "(JJ)Ljava/lang/String;",
            &[
                JValue::Long(role_id as jlong),
                JValue::Long(settings_version as jlong),
            ],
        ) else {
            return Err(SaveSettingsError::Unknown);
        };
        protocol::parse_save_settings_response(&json)
    }

    fn recheck(&mut self) -> SettingsState {
        match call_string_method("recheckSettings", "()Ljava/lang/String;", &[]) {
            Some(json) => protocol::parse_settings_summary(&json),
            None => SettingsState::Unreadable,
        }
    }

    fn read_profile(&mut self) -> ProfileRead {
        match call_string_method("readProfile", "()Ljava/lang/String;", &[]) {
            Some(json) => protocol::parse_profile_read(&json),
            None => ProfileRead::Unreadable,
        }
    }

    fn save_profile(&mut self, profile: &str) -> Result<SettingsState, SaveProfileError> {
        let request_json = protocol::profile_save_request_json(profile);
        let Some(json) = call_string_with_arg("saveProfile", &request_json) else {
            return Err(SaveProfileError::Unknown);
        };
        protocol::parse_profile_save_response(&json)
    }
}

impl TransportGateway for AndroidTransportGateway {
    fn send(
        &mut self,
        request_id: u64,
        attempt_id: u64,
        clear_generation: u64,
        role_id: u64,
        service_id: u64,
        credential_version: u64,
        endpoint_url: &str,
        request_body: &str,
    ) -> Result<(), ()> {
        with_bridge_call(|env, bridge| {
            env.with_local_frame(16, |env| -> jni::errors::Result<Option<()>> {
                let endpoint = env.new_string(endpoint_url)?;
                let body = env.new_string(request_body)?;
                if env.exception_check()? {
                    let _ = env.exception_clear();
                    return Ok(None);
                }
                env.call_method(
                    bridge,
                    "send",
                    "(JJJJJJLjava/lang/String;Ljava/lang/String;)V",
                    &[
                        JValue::Long(request_id as jlong),
                        JValue::Long(attempt_id as jlong),
                        JValue::Long(clear_generation as jlong),
                        JValue::Long(role_id as jlong),
                        JValue::Long(service_id as jlong),
                        JValue::Long(credential_version as jlong),
                        JValue::Object(&endpoint),
                        JValue::Object(&body),
                    ],
                )?;
                if env.exception_check()? {
                    let _ = env.exception_clear();
                    return Ok(None);
                }
                Ok(Some(()))
            })
            .ok()
            .flatten()
        })
        .ok_or(())
    }

    fn revoke_writes(&mut self, up_to_generation: u64, targets: &[u64], timeout_ms: u64) -> bool {
        let csv = targets
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        with_bridge_call(|env, bridge| {
            env.with_local_frame(16, |env| -> jni::errors::Result<Option<bool>> {
                let role_ids = env.new_string(&csv)?;
                if env.exception_check()? {
                    let _ = env.exception_clear();
                    return Ok(None);
                }
                let value = env.call_method(
                    bridge,
                    "revokeWrites",
                    "(JLjava/lang/String;J)Z",
                    &[
                        JValue::Long(up_to_generation as jlong),
                        JValue::Object(&role_ids),
                        JValue::Long(timeout_ms as jlong),
                    ],
                )?;
                if env.exception_check()? {
                    let _ = env.exception_clear();
                    return Ok(None);
                }
                match value.z() {
                    Ok(result) => Ok(Some(result)),
                    Err(_) => {
                        let _ = env.exception_clear();
                        Ok(None)
                    }
                }
            })
            .ok()
            .flatten()
        })
        .unwrap_or(false)
    }
}

fn call_string_method(name: &str, signature: &str, args: &[JValue]) -> Option<String> {
    with_bridge_call(|env, bridge| {
        let outcome = env.with_local_frame(16, |env| -> jni::errors::Result<Option<String>> {
            let value = env.call_method(bridge, name, signature, args)?;
            if env.exception_check()? {
                let _ = env.exception_clear();
                return Ok(None);
            }
            let Ok(object) = value.l() else {
                return Ok(None);
            };
            if object.is_null() {
                return Ok(None);
            }
            let string = JString::from(object);
            let text = env.get_string(&string);
            let owned: Option<String> = match text {
                Ok(text) => Some(text.into()),
                Err(_) => {
                    let _ = env.exception_clear();
                    None
                }
            };
            Ok(owned)
        });
        outcome.ok().flatten()
    })
}

fn save_settings_string(request_json: &str) -> Option<String> {
    call_string_with_arg("saveSettings", request_json)
}

fn call_string_with_arg(method: &str, argument: &str) -> Option<String> {
    with_bridge_call(|env, bridge| {
        let outcome = env.with_local_frame(16, |env| -> jni::errors::Result<Option<String>> {
            let argument = env.new_string(argument)?;
            if env.exception_check()? {
                let _ = env.exception_clear();
                return Ok(None);
            }
            let value = env.call_method(
                bridge,
                method,
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&argument)],
            )?;
            if env.exception_check()? {
                let _ = env.exception_clear();
                return Ok(None);
            }
            let Ok(object) = value.l() else {
                return Ok(None);
            };
            if object.is_null() {
                return Ok(None);
            }
            let string = JString::from(object);
            let text = env.get_string(&string);
            let owned: Option<String> = match text {
                Ok(text) => Some(text.into()),
                Err(_) => {
                    let _ = env.exception_clear();
                    None
                }
            };
            Ok(owned)
        });
        outcome.ok().flatten()
    })
}

/// 从工作线程附着 JVM（长期线程只附着一次）并执行桥调用；失败时清理 Java 异常。
fn with_bridge_call<T>(call: impl FnOnce(&mut JNIEnv, &JObject) -> Option<T>) -> Option<T> {
    let bridge = BRIDGE.get()?;
    let mut env = bridge.vm.attach_current_thread_as_daemon().ok()?;
    let result = call(&mut env, bridge.bridge.as_obj());
    if result.is_none() {
        let _ = env.exception_clear();
    }
    result
}

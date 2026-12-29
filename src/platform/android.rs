//! 安卓 JNI 接口：供 com.jerry.mina.MainActivity 调用的 native 方法实现。
//! 所有 JNI 细节集中在此文件。

use std::path::PathBuf;
use std::sync::OnceLock;

use jni::objects::{JObject, JString, JValue, WeakRef};
use jni::sys::{jboolean, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};

use super::{handle_back, set_data_dir, set_no_backup_dir};

static ACTIVITY: OnceLock<(JavaVM, WeakRef)> = OnceLock::new();

/// 在 Wry 启动前注册。只保留弱引用；跨线程时重新获取当前线程的 JNIEnv。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_MainActivity_nativeInit(
    mut env: JNIEnv,
    this: JObject,
    data_dir: JString,
    no_backup_dir: JString,
) {
    match env.get_string(&data_dir) {
        Ok(s) => {
            let path: String = s.into();
            set_data_dir(PathBuf::from(path));
        }
        Err(e) => {
            eprintln!("mina: nativeInit failed to read path string: {e}");
        }
    }
    if let Ok(path) = env.get_string(&no_backup_dir) {
        let dir = PathBuf::from(String::from(path));
        set_no_backup_dir(dir.clone());
        let marker = dir.join("rust-panic");
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // 不在异常处理期间调用 JVM、联网或保存可能含隐私的 panic 文本。
            let _ = std::fs::write(&marker, []);
            previous(info);
        }));
    }
    if let (Ok(vm), Ok(Some(activity))) = (env.get_java_vm(), env.new_weak_ref(this)) {
        let _ = ACTIVITY.set((vm, activity));
    }
}

pub fn event(name: &'static str) {
    let Some((vm, weak)) = ACTIVITY.get() else {
        return;
    };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let result: jni::errors::Result<()> = env.with_local_frame(4, |env| {
        if let Some(activity) = weak.upgrade_local(env)? {
            let value = env.new_string(name)?;
            env.call_method(
                activity,
                "onMinaEvent",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&value)],
            )?;
        }
        Ok(())
    });
    if let Err(error) = result {
        let _ = env.exception_clear();
        eprintln!("mina: Android event {name} failed: {error}");
    }
}

/// MainActivity.nativeOnBack(): Boolean
/// 返回 true 表示 Rust UI 已处理返回；返回 false 则由 Kotlin 将根任务移到后台。
#[no_mangle]
pub extern "system" fn Java_com_jerry_mina_MainActivity_nativeOnBack(
    _env: JNIEnv,
    _this: JObject,
) -> jboolean {
    if handle_back() {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

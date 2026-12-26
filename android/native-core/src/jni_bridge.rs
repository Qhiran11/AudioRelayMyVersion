//! JNI Bridge connecting the ultra-thin Kotlin Android shell (`com.soundbridge.relay.NativeEngine`)
//! to the zero-GC native Rust audio engine & AAudio playback layer.

use std::sync::{Mutex, OnceLock};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jfloat, jint, jstring, JNI_TRUE};
use jni::JNIEnv;
use log::{info, LevelFilter};

use crate::audio_out::AAudioOutput;
use crate::engine::{
    derive_device_id_hex, generate_identity_seed_hex, pair_with_server, probe_server,
    ConnectConfig, EngineStats, ReceiverSession,
};

struct ActiveRuntime {
    session: ReceiverSession,
    audio: AAudioOutput,
}

static RUNTIME: OnceLock<Mutex<Option<ActiveRuntime>>> = OnceLock::new();
static LOGGER_INIT: OnceLock<()> = OnceLock::new();

fn runtime_lock() -> &'static Mutex<Option<ActiveRuntime>> {
    RUNTIME.get_or_init(|| Mutex::new(None))
}

fn init_logger_once() {
    LOGGER_INIT.get_or_init(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(LevelFilter::Info)
                .with_tag("SoundBridgeCore"),
        );
    });
}

fn get_str(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s)
        .map(|js| js.into())
        .unwrap_or_default()
}

fn make_jstring(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|js| js.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeGenerateSeed(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    init_logger_once();
    let seed = generate_identity_seed_hex();
    make_jstring(&env, &seed)
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeDeriveDeviceId(
    mut env: JNIEnv,
    _class: JClass,
    seed_hex: JString,
) -> jstring {
    init_logger_once();
    let seed = get_str(&mut env, &seed_hex);
    let id = derive_device_id_hex(&seed);
    make_jstring(&env, &id)
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeProbeServer(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    port: jint,
    client_seed_hex: JString,
    timeout_ms: jint,
) -> jstring {
    init_logger_once();
    let host_s = get_str(&mut env, &host);
    let seed_s = get_str(&mut env, &client_seed_hex);
    let json = match probe_server(&host_s, port as u16, &seed_s, timeout_ms.max(50) as u64) {
        Some(res) => serde_json::to_string(&res).unwrap_or_else(|_| "null".to_string()),
        None => "null".to_string(),
    };
    make_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativePairServer(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    port: jint,
    pin: JString,
    expected_server_pk: JString,
    client_seed_hex: JString,
    client_name: JString,
) -> jstring {
    init_logger_once();
    let host_s = get_str(&mut env, &host);
    let pin_s = get_str(&mut env, &pin);
    let pk_s = get_str(&mut env, &expected_server_pk);
    let seed_s = get_str(&mut env, &client_seed_hex);
    let name_s = get_str(&mut env, &client_name);

    let pk_opt = if pk_s.trim().is_empty() {
        None
    } else {
        Some(pk_s.as_str())
    };
    let result = pair_with_server(&host_s, port as u16, &pin_s, pk_opt, &seed_s, &name_s);
    let json = serde_json::to_string(&result).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
    make_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeStartStream(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    port: jint,
    client_seed_hex: JString,
    server_pk_hex: JString,
    is_usb: jboolean,
    prefer_pcm_on_usb: jboolean,
    min_buffer_ms: jfloat,
    soft_limiter: jboolean,
) {
    init_logger_once();
    let cfg = ConnectConfig {
        host: get_str(&mut env, &host),
        port: port as u16,
        client_seed_hex: get_str(&mut env, &client_seed_hex),
        server_public_key_hex: get_str(&mut env, &server_pk_hex),
        is_usb: is_usb == JNI_TRUE,
        prefer_pcm_on_usb: prefer_pcm_on_usb == JNI_TRUE,
        min_buffer_ms,
        soft_limiter_enabled: soft_limiter == JNI_TRUE,
    };

    let mut guard = runtime_lock().lock().unwrap();
    // Cleanly tear down any previous session before starting the new one
    if let Some(mut prev) = guard.take() {
        prev.audio.stop();
        prev.session.stop();
    }

    info!(
        "Starting native SoundBridge stream -> {}:{} (usb={})",
        cfg.host, cfg.port, cfg.is_usb
    );
    let (session, consumer) = ReceiverSession::start(cfg);
    let audio = AAudioOutput::start(consumer);
    *guard = Some(ActiveRuntime { session, audio });
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeStopStream(
    _env: JNIEnv,
    _class: JClass,
) {
    let mut guard = runtime_lock().lock().unwrap();
    if let Some(mut rt) = guard.take() {
        info!("Stopping native SoundBridge stream");
        rt.audio.stop();
        rt.session.stop();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeRestartAudio(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Ok(guard) = runtime_lock().lock() {
        if let Some(ref rt) = *guard {
            info!("Restarting AAudio stream due to Android 10 route change");
            rt.audio.request_restart();
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeSetVolume(
    _env: JNIEnv,
    _class: JClass,
    gain: jfloat,
) {
    if let Ok(guard) = runtime_lock().lock() {
        if let Some(ref rt) = *guard {
            rt.session.set_volume(gain);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeSetMuted(
    _env: JNIEnv,
    _class: JClass,
    muted: jboolean,
) {
    if let Ok(guard) = runtime_lock().lock() {
        if let Some(ref rt) = *guard {
            rt.session.set_muted(muted == JNI_TRUE);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeSetMinBufferMs(
    _env: JNIEnv,
    _class: JClass,
    ms: jfloat,
) {
    if let Ok(guard) = runtime_lock().lock() {
        if let Some(ref rt) = *guard {
            rt.session.set_min_buffer_ms(ms);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_soundbridge_relay_NativeEngine_nativeGetStatsJson(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let stats = if let Ok(guard) = runtime_lock().lock() {
        if let Some(ref rt) = *guard {
            rt.session.stats_snapshot()
        } else {
            EngineStats {
                state: "Idle".to_string(),
                ..Default::default()
            }
        }
    } else {
        EngineStats::default()
    };
    let json = serde_json::to_string(&stats).unwrap_or_else(|_| "{}".to_string());
    make_jstring(&env, &json)
}

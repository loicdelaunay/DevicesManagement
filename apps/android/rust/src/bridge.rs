//! Pont JNI avec la classe Kotlin `dev.relais.android.RelaisNative`.
//!
//! Appels descendants (Kotlin → Rust) : fonctions `Java_dev_relais_android_RelaisNative_*`.
//! Appels montants (Rust → Kotlin) : méthodes statiques de `RelaisNative`
//! (`onCommand`, `onConnectionChanged`, `onEvent`, `query`, `permissionsJson`,
//! `openSettings`, `ring`),
//! via une référence globale à la classe capturée lors de `nativeInit` : depuis un
//! fil natif, `FindClass` ne verrait pas les classes de l'application.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use jni::objects::{JByteArray, JClass, JString};
use jni::refs::Global;
use jni::sys::{jboolean, jint};
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str};

use relais_core::FramePush;
use relais_proto::codec;

use crate::core::{self, PlatformSink};

static NATIVE_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

type JniResult<T> = std::result::Result<T, jni::errors::Error>;

fn to_jboolean(value: bool) -> jboolean {
    jboolean::from(value)
}

/// Appelle `RelaisNative.<name>(String…)` sans valeur de retour.
fn call_void(env: &mut Env<'_>, name: &'static str, args: &[&str]) -> JniResult<()> {
    let Some(class) = NATIVE_CLASS.get() else {
        return Ok(());
    };
    let strings = args
        .iter()
        .map(|a| env.new_string(a))
        .collect::<JniResult<Vec<_>>>()?;
    let values: Vec<JValue> = strings.iter().map(JValue::from).collect();
    match name {
        "onCommand" => env.call_static_method(
            class,
            jni_str!("onCommand"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
            &values,
        )?,
        "onEvent" => env.call_static_method(
            class,
            jni_str!("onEvent"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
            &values,
        )?,
        "onConnectionChanged" => env.call_static_method(
            class,
            jni_str!("onConnectionChanged"),
            jni_sig!("(Ljava/lang/String;)V"),
            &values,
        )?,
        "openSettings" => env.call_static_method(
            class,
            jni_str!("openSettings"),
            jni_sig!("(Ljava/lang/String;)V"),
            &values,
        )?,
        "ring" => env.call_static_method(class, jni_str!("ring"), jni_sig!("()V"), &[])?,
        "restartUi" => {
            env.call_static_method(class, jni_str!("restartUi"), jni_sig!("()V"), &[])?
        }
        _ => return Ok(()),
    };
    Ok(())
}

/// Appel montant depuis n'importe quel fil (attaché à la JVM le temps de l'appel).
pub fn upcall(name: &'static str, args: &[&str]) {
    let Ok(vm) = JavaVM::singleton() else {
        tracing::warn!("JVM indisponible pour {name}");
        return;
    };
    let result: JniResult<()> = vm.attach_current_thread(|env| {
        let r = call_void(env, name, args);
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        r
    });
    if let Err(e) = result {
        tracing::warn!("appel Kotlin {name} : {e}");
    }
}

/// `RelaisNative.permissionsJson()` : état des autorisations Android.
pub fn permissions_json() -> String {
    query("permissions", "").unwrap_or_else(|| "[]".into())
}

/// `RelaisNative.query(kind, arg)` : valeur fournie par Kotlin (`None` en cas d'erreur).
pub fn query(kind: &str, arg: &str) -> Option<String> {
    let vm = JavaVM::singleton().ok()?;
    let result: JniResult<Option<String>> = vm.attach_current_thread(|env| {
        let Some(class) = NATIVE_CLASS.get() else {
            return Ok(None);
        };
        let kind_j = env.new_string(kind)?;
        let arg_j = env.new_string(arg)?;
        let value = env.call_static_method(
            class,
            jni_str!("query"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::from(&kind_j), JValue::from(&arg_j)],
        );
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        let obj = value?.l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let text = env.cast_local::<JString>(obj)?;
        text.try_to_string(env).map(Some)
    });
    result.unwrap_or_else(|e| {
        tracing::warn!("requête Kotlin {kind} : {e}");
        None
    })
}

struct JniSink;

impl PlatformSink for JniSink {
    fn on_command(&self, id: &str, kind: &str, json: &str) {
        upcall("onCommand", &[id, kind, json]);
    }

    fn on_connection(&self, state: &str) {
        upcall("onConnectionChanged", &[state]);
    }

    fn on_event(&self, kind: &str, json: &str) {
        upcall("onEvent", &[kind, json]);
    }
}

/// Initialise le cœur pour un dossier de données (utilisé aussi par l'interface).
pub fn init_core(data_dir: PathBuf) -> &'static core::Core {
    core::init(data_dir, Arc::new(JniSink))
}

fn log_err<T: Default>(what: &str, r: anyhow::Result<T>) -> T {
    r.unwrap_or_else(|e| {
        tracing::warn!("{what} : {e:#}");
        T::default()
    })
}

#[cfg(target_os = "android")]
fn init_logging() {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("Relais"),
    );
}

#[cfg(not(target_os = "android"))]
fn init_logging() {}

/// `nativeInit(dataDir)` : initialise le cœur et démarre le client si appairé.
/// Renvoie `true` si l'appareil est appairé.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_nativeInit<'c>(
    mut unowned: EnvUnowned<'c>,
    class: JClass<'c>,
    data_dir: JString<'c>,
) -> jboolean {
    unowned
        .with_env(|env| -> JniResult<jboolean> {
            init_logging();
            if NATIVE_CLASS.get().is_none() {
                let global = env.new_global_ref(&class)?;
                let _ = NATIVE_CLASS.set(global);
            }
            let dir = PathBuf::from(data_dir.try_to_string(env)?);
            let core = init_core(dir);
            log_err("démarrage du client", core.ensure_started().map(|_| ()));
            Ok(to_jboolean(core.is_paired()))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `pair(link, name)` : appaire le téléphone. Renvoie `"OK:<code>"` ou `"ERR:<message>"`.
/// Bloquant : à appeler depuis un fil d'arrière-plan.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_pair<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    link: JString<'c>,
    name: JString<'c>,
) -> JString<'c> {
    unowned
        .with_env(|env| -> JniResult<JString<'c>> {
            let link = link.try_to_string(env)?;
            let name = name.try_to_string(env)?;
            let reply = match core::get() {
                None => "ERR:cœur non initialisé".to_owned(),
                Some(core) => match core.pair_blocking(&link, &name) {
                    Ok(code) => format!("OK:{code}"),
                    Err(e) => format!("ERR:{e:#}"),
                },
            };
            JString::from_str(env, reply)
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `isPaired()`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_isPaired<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
) -> jboolean {
    unowned
        .with_env(|_env| -> JniResult<jboolean> {
            Ok(to_jboolean(core::get().is_some_and(|c| c.is_paired())))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `publish(kind, json)` : notification, SMS ou appel du téléphone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_publish<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    kind: JString<'c>,
    json: JString<'c>,
) -> jboolean {
    unowned
        .with_env(|env| -> JniResult<jboolean> {
            let kind = kind.try_to_string(env)?;
            let json = json.try_to_string(env)?;
            let published = core::get()
                .map(|c| log_err("publication", c.publish(&kind, &json)))
                .unwrap_or(false);
            Ok(to_jboolean(published))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `reportResult(commandId, ok, error)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_reportResult<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    command_id: JString<'c>,
    ok: jboolean,
    error: JString<'c>,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let id = command_id.try_to_string(env)?;
            let error = error.try_to_string(env)?;
            if let Some(core) = core::get() {
                log_err(
                    "résultat de commande",
                    core.report_result(&id, ok == to_jboolean(true), &error),
                );
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `updateStatus(json)` : batterie, réseau, stockage.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_updateStatus<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    json: JString<'c>,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let json = json.try_to_string(env)?;
            if let Some(core) = core::get() {
                log_err("état de l'appareil", core.update_status(&json));
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `wake()` : reconnexion immédiate.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_wake<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
) {
    unowned
        .with_env(|_env| -> JniResult<()> {
            if let Some(core) = core::get() {
                core.wake();
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `connectionState()`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_connectionState<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
) -> JString<'c> {
    unowned
        .with_env(|env| -> JniResult<JString<'c>> {
            let state = core::get()
                .map(|c| c.connection_state())
                .unwrap_or("offline");
            JString::from_str(env, state)
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `configureFiles(shared, inbox)` : dossier partagé (vide : aucun) et de réception.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_configureFiles<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    shared: JString<'c>,
    inbox: JString<'c>,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let shared = shared.try_to_string(env)?;
            let inbox = inbox.try_to_string(env)?;
            if let Some(core) = core::get() {
                let shared = (!shared.is_empty()).then(|| PathBuf::from(shared));
                core.configure_files(shared, PathBuf::from(inbox));
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `devicesJson()` : appareils en ligne vers lesquels envoyer un fichier.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_devicesJson<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
) -> JString<'c> {
    unowned
        .with_env(|env| -> JniResult<JString<'c>> {
            let json = core::get()
                .map(|c| c.devices_json())
                .unwrap_or_else(|| "[]".into());
            JString::from_str(env, json)
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `sendFile(target, path)` : envoie un fichier (bloquant). Renvoie `"OK:<nom>"` ou `"ERR:<message>"`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_sendFile<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    target: JString<'c>,
    path: JString<'c>,
) -> JString<'c> {
    unowned
        .with_env(|env| -> JniResult<JString<'c>> {
            let target = target.try_to_string(env)?;
            let path = PathBuf::from(path.try_to_string(env)?);
            let reply = match core::get() {
                None => "ERR:cœur non initialisé".to_owned(),
                Some(core) => match core.send_file_blocking(&target, &path) {
                    Ok(name) => format!("OK:{name}"),
                    Err(e) => format!("ERR:{e:#}"),
                },
            };
            JString::from_str(env, reply)
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `pushScreenFrame(sessionId, jpeg, width, height)` : `false` si la session est terminée.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_pushScreenFrame<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    session_id: JString<'c>,
    jpeg: JByteArray<'c>,
    width: jint,
    height: jint,
) -> jboolean {
    unowned
        .with_env(|env| -> JniResult<jboolean> {
            let id = session_id.try_to_string(env)?;
            let bytes = env.convert_byte_array(&jpeg)?;
            let size = (width.max(0) as u32, height.max(0) as u32);
            let outcome = core::get().map_or(FramePush::Closed, |c| {
                c.push_screen_frame(&id, bytes, size, codec::JPEG, true)
            });
            Ok(to_jboolean(outcome != FramePush::Closed))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `pushScreenVideo(sessionId, data, width, height, codec, keyframe)` : unité
/// vidéo encodée (`h264` ou `av1`). Renvoie 0 (envoyée), 1 (abandonnée,
/// réseau en retard), 2 (abandonnée : produire une image clé) ou -1 (session
/// terminée).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_pushScreenVideo<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    session_id: JString<'c>,
    data: JByteArray<'c>,
    width: jint,
    height: jint,
    codec_name: JString<'c>,
    keyframe: jboolean,
) -> jint {
    unowned
        .with_env(|env| -> JniResult<jint> {
            let id = session_id.try_to_string(env)?;
            let format = codec_name.try_to_string(env)?;
            let bytes = env.convert_byte_array(&data)?;
            let size = (width.max(0) as u32, height.max(0) as u32);
            let outcome = core::get().map_or(FramePush::Closed, |c| {
                c.push_screen_frame(&id, bytes, size, &format, keyframe)
            });
            Ok(match outcome {
                FramePush::Sent => 0,
                FramePush::Dropped => 1,
                FramePush::KeyframeNeeded => 2,
                FramePush::Closed => -1,
            })
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `rejectScreen(sessionId, reason)` : refuse ou interrompt une session d'écran.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_rejectScreen<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    session_id: JString<'c>,
    reason: JString<'c>,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let id = session_id.try_to_string(env)?;
            let reason = reason.try_to_string(env)?;
            if let Some(core) = core::get() {
                core.reject_screen(&id, &reason);
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `stopScreen(sessionId)` : termine une session d'écran.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_stopScreen<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    session_id: JString<'c>,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let id = session_id.try_to_string(env)?;
            if let Some(core) = core::get() {
                core.stop_screen(&id);
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `sendClipboard(text)` : copie un texte sur les ordinateurs en ligne ; renvoie leur nombre.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_sendClipboard<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    text: JString<'c>,
) -> jint {
    unowned
        .with_env(|env| -> JniResult<jint> {
            let text = text.try_to_string(env)?;
            let count = core::get().map(|c| c.send_clipboard(&text)).unwrap_or(0);
            Ok(count as jint)
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `uiResumed()` : l'activité revient au premier plan.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_uiResumed<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
) {
    unowned
        .with_env(|_env| -> JniResult<()> {
            #[cfg(feature = "ui")]
            crate::ui::resumed();
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `featureEnabled(name)` : fonction de synchronisation active ?
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_featureEnabled<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    name: JString<'c>,
) -> jboolean {
    unowned
        .with_env(|env| -> JniResult<jboolean> {
            let name = name.try_to_string(env)?;
            Ok(to_jboolean(
                core::get().is_none_or(|c| c.feature_enabled(&name)),
            ))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

/// `setFeature(name, enabled)` : active ou coupe une fonction de synchronisation.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_relais_android_RelaisNative_setFeature<'c>(
    mut unowned: EnvUnowned<'c>,
    _class: JClass<'c>,
    name: JString<'c>,
    enabled: jboolean,
) {
    unowned
        .with_env(|env| -> JniResult<()> {
            let name = name.try_to_string(env)?;
            if let Some(core) = core::get() {
                log_err(
                    "fonction de synchronisation",
                    core.set_feature(&name, enabled == to_jboolean(true)),
                );
            }
            Ok(())
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

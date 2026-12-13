//! Pont JNI avec la classe Kotlin `dev.relais.android.RelaisNative`.
//!
//! Appels descendants (Kotlin → Rust) : fonctions `Java_dev_relais_android_RelaisNative_*`.
//! Appels montants (Rust → Kotlin) : méthodes statiques de `RelaisNative`
//! (`onCommand`, `onConnectionChanged`, `permissionsJson`, `openSettings`, `ring`),
//! via une référence globale à la classe capturée lors de `nativeInit` : depuis un
//! fil natif, `FindClass` ne verrait pas les classes de l'application.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use jni::objects::{JClass, JString};
use jni::refs::Global;
use jni::sys::jboolean;
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str};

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
    let Ok(vm) = JavaVM::singleton() else {
        return "[]".into();
    };
    let result: JniResult<String> = vm.attach_current_thread(|env| {
        let Some(class) = NATIVE_CLASS.get() else {
            return Ok("[]".into());
        };
        let value = env.call_static_method(
            class,
            jni_str!("permissionsJson"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        );
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        let obj = value?.l()?;
        let text = env.cast_local::<JString>(obj)?;
        text.try_to_string(env)
    });
    result.unwrap_or_else(|e| {
        tracing::warn!("autorisations : {e}");
        "[]".into()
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

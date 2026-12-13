//! Bibliothèque native de l'application Android Relais (`librelais_android.so`).
//!
//! - [`core`] : cœur partagé (runtime, client) entre le service Kotlin et l'interface.
//! - [`bridge`] : fonctions JNI appelées par `dev.relais.android.RelaisNative`.
//! - [`model`] : conversions JSON ↔ protocole.
//! - `ui` (Android, fonctionnalité `ui`) : point d'entrée `android_main` de l'interface Slint.

pub mod bridge;
pub mod core;
pub mod model;

#[cfg(feature = "ui")]
pub mod ui;

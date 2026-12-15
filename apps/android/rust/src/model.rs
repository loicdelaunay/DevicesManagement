//! Conversions entre le JSON échangé avec le code Kotlin et le protocole Relais.
//!
//! Le JSON (clés en camelCase) garde l'interface JNI minimale : quelques
//! fonctions qui prennent ou rendent des chaînes.

use anyhow::{Result, bail};
use relais_proto::{
    CallAction, CallEvent, CallState, Command, DeviceStatus, GlobalAction, InputEvent,
    NotificationAction, NotificationPosted, NotificationRemoved, SmsMessage, TouchAction, command,
    event, input_event,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct ActionJson {
    id: String,
    title: String,
    is_reply: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NotificationJson {
    key: String,
    package: String,
    app_name: String,
    title: String,
    text: String,
    posted_ms: i64,
    actions: Vec<ActionJson>,
    ongoing: bool,
    silent: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct KeyJson {
    key: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SmsJson {
    id: String,
    thread_id: String,
    address: String,
    contact_name: String,
    body: String,
    outgoing: bool,
    date_ms: i64,
    read: bool,
    sim_slot: i32,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CallJson {
    call_id: String,
    number: String,
    contact_name: String,
    state: String,
    started_ms: i64,
    duration_secs: i64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct StatusJson {
    battery: Option<i32>,
    charging: bool,
    network: String,
    signal: Option<i32>,
    storage_total: u64,
    storage_free: u64,
}

/// Construit un événement à partir de son type et de son JSON.
pub fn event_from_json(kind: &str, json: &str) -> Result<event::Body> {
    Ok(match kind {
        "notification_posted" => {
            let n: NotificationJson = serde_json::from_str(json)?;
            if n.key.is_empty() {
                bail!("notification sans clé");
            }
            event::Body::NotificationPosted(NotificationPosted {
                key: n.key,
                app_package: n.package,
                app_name: n.app_name,
                title: n.title,
                text: n.text,
                posted_ms: n.posted_ms,
                actions: n
                    .actions
                    .into_iter()
                    .map(|a| NotificationAction {
                        id: a.id,
                        title: a.title,
                        is_reply: a.is_reply,
                    })
                    .collect(),
                icon_png: Vec::new(),
                ongoing: n.ongoing,
                silent: n.silent,
            })
        }
        "notification_removed" => {
            let k: KeyJson = serde_json::from_str(json)?;
            event::Body::NotificationRemoved(NotificationRemoved { key: k.key })
        }
        "sms" => {
            let m: SmsJson = serde_json::from_str(json)?;
            event::Body::Sms(SmsMessage {
                id: m.id,
                thread_id: m.thread_id,
                address: m.address,
                contact_name: m.contact_name,
                body: m.body,
                outgoing: m.outgoing,
                date_ms: m.date_ms,
                read: m.read,
                sim_slot: m.sim_slot,
            })
        }
        "call" => {
            let c: CallJson = serde_json::from_str(json)?;
            let state = match c.state.as_str() {
                "ringing" => CallState::Ringing,
                "active" => CallState::Active,
                "ended" => CallState::Ended,
                "missed" => CallState::Missed,
                "outgoing" => CallState::Outgoing,
                "rejected" => CallState::Rejected,
                other => bail!("état d'appel inconnu : {other}"),
            };
            event::Body::Call(CallEvent {
                call_id: c.call_id,
                number: c.number,
                contact_name: c.contact_name,
                state: state as i32,
                started_ms: c.started_ms,
                duration_secs: c.duration_secs,
            })
        }
        other => bail!("type d'événement inconnu : {other}"),
    })
}

/// État de l'appareil (batterie, réseau, stockage).
pub fn status_from_json(json: &str) -> Result<DeviceStatus> {
    let s: StatusJson = serde_json::from_str(json)?;
    Ok(DeviceStatus {
        battery_percent: s.battery,
        charging: s.charging,
        network: s.network,
        signal_level: s.signal,
        storage_total_bytes: s.storage_total,
        storage_free_bytes: s.storage_free,
        ..Default::default()
    })
}

/// Commande à exécuter côté Kotlin : `(type, JSON)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlatformCommand {
    pub kind: &'static str,
    pub json: String,
}

/// Traduit une commande reçue pour le code Kotlin. `None` si elle est vide.
pub fn command_to_platform(cmd: &Command) -> Option<PlatformCommand> {
    let (kind, value) = match cmd.body.as_ref()? {
        command::Body::SendSms(s) => (
            "send_sms",
            json!({ "address": s.address, "body": s.body, "simSlot": s.sim_slot, "threadId": s.thread_id }),
        ),
        command::Body::DismissNotification(d) => ("dismiss_notification", json!({ "key": d.key })),
        command::Body::NotificationAction(a) => (
            "notification_action",
            json!({ "key": a.key, "actionId": a.action_id }),
        ),
        command::Body::ReplyNotification(r) => (
            "reply_notification",
            json!({ "key": r.key, "actionId": r.action_id, "text": r.text }),
        ),
        command::Body::CallControl(c) => {
            let action = match CallAction::try_from(c.action).unwrap_or(CallAction::Unspecified) {
                CallAction::Answer => "answer",
                CallAction::Reject => "reject",
                CallAction::HangUp => "hangup",
                CallAction::Mute => "mute",
                CallAction::Unspecified => "unknown",
            };
            ("call_control", json!({ "action": action }))
        }
        command::Body::Dial(d) => ("dial", json!({ "number": d.number, "simSlot": d.sim_slot })),
        command::Body::Ring(_) => ("ring", json!({})),
        command::Body::SetClipboard(c) => ("set_clipboard", json!({ "text": c.text })),
    };
    Some(PlatformCommand {
        kind,
        json: value.to_string(),
    })
}

/// Geste ou saisie reçu du PC, pour le service d'accessibilité.
/// Coordonnées normalisées entre 0 et 1 (relatives à l'écran capturé).
pub fn input_to_json(input: &InputEvent) -> Option<String> {
    let value = match input.kind.as_ref()? {
        input_event::Kind::Tap(t) => json!({ "type": "tap", "x": t.x, "y": t.y }),
        input_event::Kind::LongPress(t) => json!({ "type": "long_press", "x": t.x, "y": t.y }),
        input_event::Kind::Swipe(s) => json!({
            "type": "swipe", "x1": s.x1, "y1": s.y1, "x2": s.x2, "y2": s.y2,
            "durationMs": s.duration_ms,
        }),
        input_event::Kind::Global(g) => {
            let action = match GlobalAction::try_from(*g).ok()? {
                GlobalAction::Back => "back",
                GlobalAction::Home => "home",
                GlobalAction::Recents => "recents",
                GlobalAction::Notifications => "notifications",
                GlobalAction::LockScreen => "lock_screen",
                GlobalAction::Unspecified => return None,
            };
            json!({ "type": "global", "action": action })
        }
        input_event::Kind::Text(text) => json!({ "type": "text", "text": text }),
        input_event::Kind::Touch(t) => {
            let action = match TouchAction::try_from(t.action).ok()? {
                TouchAction::TouchDown => "down",
                TouchAction::TouchMove => "move",
                TouchAction::TouchUp => "up",
                TouchAction::Unspecified => return None,
            };
            json!({ "type": "touch", "action": action, "x": t.x, "y": t.y })
        }
    };
    Some(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use relais_proto::{CallControl, ReplyNotification, SendSms};

    #[test]
    fn notification_json() {
        let body = event_from_json(
            "notification_posted",
            r#"{"key":"0|com.whatsapp|1|null|10001","package":"com.whatsapp","appName":"WhatsApp",
                "title":"Alice","text":"Salut","postedMs":42,
                "actions":[{"id":"0","title":"Répondre","isReply":true}],"ongoing":false,"silent":false,
                "champInconnu":1}"#,
        )
        .unwrap();
        let event::Body::NotificationPosted(n) = body else {
            panic!()
        };
        assert_eq!(n.app_name, "WhatsApp");
        assert_eq!(n.actions.len(), 1);
        assert!(n.actions[0].is_reply);
        assert!(event_from_json("notification_posted", r#"{"title":"x"}"#).is_err());
    }

    #[test]
    fn sms_and_call_json() {
        let body = event_from_json(
            "sms",
            r#"{"id":"sms:12","threadId":"4","address":"+33600000000","body":"Coucou","outgoing":true,"dateMs":5}"#,
        )
        .unwrap();
        assert!(matches!(body, event::Body::Sms(ref m) if m.outgoing && m.thread_id == "4"));

        let body = event_from_json(
            "call",
            r#"{"callId":"c1","number":"+336","state":"missed","startedMs":7}"#,
        )
        .unwrap();
        assert!(matches!(body, event::Body::Call(ref c) if c.state == CallState::Missed as i32));
        assert!(event_from_json("call", r#"{"state":"bizarre"}"#).is_err());
        assert!(event_from_json("inconnu", "{}").is_err());
    }

    #[test]
    fn input_json() {
        use relais_proto::{Swipe, Tap};
        let tap = InputEvent {
            kind: Some(input_event::Kind::Tap(Tap { x: 0.5, y: 0.25 })),
        };
        let v: serde_json::Value = serde_json::from_str(&input_to_json(&tap).unwrap()).unwrap();
        assert_eq!(v["type"], "tap");
        assert_eq!(v["y"], 0.25);
        let swipe = InputEvent {
            kind: Some(input_event::Kind::Swipe(Swipe {
                x1: 0.1,
                y1: 0.9,
                x2: 0.1,
                y2: 0.2,
                duration_ms: 300,
            })),
        };
        assert!(
            input_to_json(&swipe)
                .unwrap()
                .contains("\"durationMs\":300")
        );
        let back = InputEvent {
            kind: Some(input_event::Kind::Global(GlobalAction::Back as i32)),
        };
        assert!(input_to_json(&back).unwrap().contains("\"back\""));
        assert!(input_to_json(&InputEvent { kind: None }).is_none());
        let touch = InputEvent {
            kind: Some(input_event::Kind::Touch(relais_proto::Touch {
                action: TouchAction::TouchMove as i32,
                x: 0.25,
                y: 0.75,
            })),
        };
        let v: serde_json::Value = serde_json::from_str(&input_to_json(&touch).unwrap()).unwrap();
        assert_eq!(v["type"], "touch");
        assert_eq!(v["action"], "move");
    }

    #[test]
    fn status_json() {
        let s = status_from_json(r#"{"battery":81,"charging":true,"network":"wifi","storageTotal":100,"storageFree":40}"#)
            .unwrap();
        assert_eq!(s.battery_percent, Some(81));
        assert!(s.charging);
        assert_eq!(s.storage_free_bytes, 40);
    }

    #[test]
    fn commands_for_kotlin() {
        let cmd = |body| Command {
            id: "c".into(),
            body: Some(body),
            ..Default::default()
        };
        let c = command_to_platform(&cmd(command::Body::SendSms(SendSms {
            address: "+336".into(),
            body: "J'arrive".into(),
            ..Default::default()
        })))
        .unwrap();
        assert_eq!(c.kind, "send_sms");
        let v: serde_json::Value = serde_json::from_str(&c.json).unwrap();
        assert_eq!(v["body"], "J'arrive");

        let c = command_to_platform(&cmd(command::Body::CallControl(CallControl {
            action: CallAction::Answer as i32,
        })))
        .unwrap();
        assert_eq!(c.json, r#"{"action":"answer"}"#);

        let c = command_to_platform(&cmd(command::Body::ReplyNotification(ReplyNotification {
            key: "k".into(),
            action_id: "0".into(),
            text: "Oui".into(),
        })))
        .unwrap();
        assert_eq!(c.kind, "reply_notification");
        assert!(command_to_platform(&Command::default()).is_none());
    }
}

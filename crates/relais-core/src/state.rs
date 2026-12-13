//! État dérivé des événements synchronisés : ce que l'interface affiche.

use std::collections::{BTreeMap, HashMap};

use relais_proto::{
    CallEvent, CallState, DeviceInfo, Event, NotificationPosted, SmsMessage, event,
};

/// Notification affichée, rattachée à son appareil d'origine.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub origin: String,
    pub seq: u64,
    pub data: NotificationPosted,
}

/// Fil de discussion SMS/MMS d'un appareil.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    pub origin: String,
    pub thread_id: String,
    pub address: String,
    pub contact_name: String,
    /// Messages triés par date.
    pub messages: Vec<SmsMessage>,
}

impl Conversation {
    pub fn last_message(&self) -> Option<&SmsMessage> {
        self.messages.last()
    }

    pub fn unread_count(&self) -> usize {
        self.messages
            .iter()
            .filter(|m| !m.read && !m.outgoing)
            .count()
    }

    /// Nom à afficher : contact, sinon numéro.
    pub fn display_name(&self) -> &str {
        if self.contact_name.is_empty() {
            &self.address
        } else {
            &self.contact_name
        }
    }
}

/// Dernier état connu d'un appel.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub origin: String,
    pub data: CallEvent,
}

impl Call {
    pub fn state(&self) -> CallState {
        CallState::try_from(self.data.state).unwrap_or(CallState::Unspecified)
    }

    pub fn is_ringing(&self) -> bool {
        self.state() == CallState::Ringing
    }
}

/// État complet côté client.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// Identifiant de cet appareil.
    pub device_id: String,
    pub devices: Vec<DeviceInfo>,
    /// Clé : (appareil d'origine, clé de notification).
    pub notifications: BTreeMap<(String, String), Notification>,
    /// Clé : (appareil d'origine, identifiant de fil).
    pub conversations: HashMap<(String, String), Conversation>,
    /// Clé : (appareil d'origine, identifiant d'appel).
    pub calls: HashMap<(String, String), Call>,
}

impl State {
    /// Applique un événement. Renvoie `true` si l'état a changé.
    pub fn apply(&mut self, event: &Event) -> bool {
        let origin = event.origin.clone();
        match &event.body {
            Some(event::Body::NotificationPosted(n)) => {
                self.notifications.insert(
                    (origin.clone(), n.key.clone()),
                    Notification {
                        origin,
                        seq: event.seq,
                        data: n.clone(),
                    },
                );
                true
            }
            Some(event::Body::NotificationRemoved(n)) => self
                .notifications
                .remove(&(origin, n.key.clone()))
                .is_some(),
            Some(event::Body::Sms(sms)) => {
                let conv = self
                    .conversations
                    .entry((origin.clone(), sms.thread_id.clone()))
                    .or_insert_with(|| Conversation {
                        origin,
                        thread_id: sms.thread_id.clone(),
                        ..Default::default()
                    });
                if conv.address.is_empty() || !sms.address.is_empty() {
                    conv.address = sms.address.clone();
                }
                if !sms.contact_name.is_empty() {
                    conv.contact_name = sms.contact_name.clone();
                }
                match conv.messages.iter_mut().find(|m| m.id == sms.id) {
                    Some(existing) => *existing = sms.clone(),
                    None => {
                        let pos = conv.messages.partition_point(|m| m.date_ms <= sms.date_ms);
                        conv.messages.insert(pos, sms.clone());
                    }
                }
                true
            }
            Some(event::Body::Call(call)) => {
                self.calls.insert(
                    (origin.clone(), call.call_id.clone()),
                    Call {
                        origin,
                        data: call.clone(),
                    },
                );
                true
            }
            None => false,
        }
    }

    /// Notifications, de la plus récente à la plus ancienne.
    pub fn notifications_sorted(&self) -> Vec<&Notification> {
        let mut list: Vec<_> = self.notifications.values().collect();
        list.sort_by(|a, b| {
            b.data
                .posted_ms
                .cmp(&a.data.posted_ms)
                .then(b.seq.cmp(&a.seq))
        });
        list
    }

    /// Conversations, de la plus récente à la plus ancienne.
    pub fn conversations_sorted(&self) -> Vec<&Conversation> {
        let mut list: Vec<_> = self.conversations.values().collect();
        list.sort_by_key(|c| std::cmp::Reverse(c.last_message().map(|m| m.date_ms).unwrap_or(0)));
        list
    }

    /// Journal d'appels, du plus récent au plus ancien.
    pub fn calls_sorted(&self) -> Vec<&Call> {
        let mut list: Vec<_> = self.calls.values().collect();
        list.sort_by_key(|c| std::cmp::Reverse(c.data.started_ms));
        list
    }

    /// Appel en train de sonner, s'il y en a un.
    pub fn ringing_call(&self) -> Option<&Call> {
        self.calls.values().find(|c| c.is_ringing())
    }

    pub fn device(&self, id: &str) -> Option<&DeviceInfo> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// Nom d'un appareil (ou son identifiant s'il est inconnu).
    pub fn device_name<'a>(&'a self, id: &'a str) -> &'a str {
        self.device(id).map(|d| d.name.as_str()).unwrap_or(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relais_proto::NotificationRemoved;

    fn ev(seq: u64, body: event::Body) -> Event {
        Event {
            id: format!("e{seq}"),
            origin: "phone".into(),
            timestamp_ms: seq as i64,
            seq,
            body: Some(body),
        }
    }

    #[test]
    fn notifications_posted_and_removed() {
        let mut s = State::default();
        let posted = NotificationPosted {
            key: "k".into(),
            title: "Salut".into(),
            posted_ms: 5,
            ..Default::default()
        };
        assert!(s.apply(&ev(1, event::Body::NotificationPosted(posted.clone()))));
        assert_eq!(s.notifications_sorted().len(), 1);
        assert!(s.apply(&ev(
            2,
            event::Body::NotificationRemoved(NotificationRemoved { key: "k".into() })
        )));
        assert!(s.notifications.is_empty());
        assert!(!s.apply(&ev(
            3,
            event::Body::NotificationRemoved(NotificationRemoved { key: "k".into() })
        )));
    }

    #[test]
    fn sms_threads_sorted_and_deduplicated() {
        let mut s = State::default();
        let msg = |id: &str, date: i64| SmsMessage {
            id: id.into(),
            thread_id: "t".into(),
            address: "+33600000000".into(),
            body: id.into(),
            date_ms: date,
            ..Default::default()
        };
        s.apply(&ev(1, event::Body::Sms(msg("b", 20))));
        s.apply(&ev(2, event::Body::Sms(msg("a", 10))));
        s.apply(&ev(3, event::Body::Sms(msg("b", 20))));
        let conv = s.conversations_sorted()[0];
        assert_eq!(
            conv.messages
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(conv.unread_count(), 2);
        assert_eq!(conv.display_name(), "+33600000000");
    }

    #[test]
    fn call_transitions() {
        let mut s = State::default();
        let call = |state: CallState| CallEvent {
            call_id: "c".into(),
            number: "+33611111111".into(),
            state: state as i32,
            ..Default::default()
        };
        s.apply(&ev(1, event::Body::Call(call(CallState::Ringing))));
        assert!(s.ringing_call().is_some());
        s.apply(&ev(2, event::Body::Call(call(CallState::Missed))));
        assert!(s.ringing_call().is_none());
        assert_eq!(s.calls_sorted().len(), 1);
    }
}

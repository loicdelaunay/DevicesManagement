//! Données de démonstration publiées comme par un téléphone.

use anyhow::Result;
use relais_core::Client;
use relais_proto::{
    CallEvent, CallState, DeviceStatus, NotificationAction, NotificationPosted, SmsMessage, event,
    now_ms,
};

const MIN: i64 = 60_000;

#[allow(clippy::too_many_arguments)]
fn sms(
    id: &str,
    thread: &str,
    address: &str,
    name: &str,
    body: &str,
    outgoing: bool,
    ago_min: i64,
    read: bool,
) -> event::Body {
    event::Body::Sms(SmsMessage {
        id: id.into(),
        thread_id: thread.into(),
        address: address.into(),
        contact_name: name.into(),
        body: body.into(),
        outgoing,
        date_ms: now_ms() - ago_min * MIN,
        read,
        sim_slot: 0,
    })
}

fn call(
    id: &str,
    number: &str,
    name: &str,
    state: CallState,
    ago_min: i64,
    duration: i64,
) -> event::Body {
    event::Body::Call(CallEvent {
        call_id: id.into(),
        number: number.into(),
        contact_name: name.into(),
        state: state as i32,
        started_ms: now_ms() - ago_min * MIN,
        duration_secs: duration,
    })
}

fn notification(
    key: &str,
    package: &str,
    app: &str,
    title: &str,
    text: &str,
    ago_min: i64,
    reply: bool,
) -> event::Body {
    event::Body::NotificationPosted(NotificationPosted {
        key: key.into(),
        app_package: package.into(),
        app_name: app.into(),
        title: title.into(),
        text: text.into(),
        posted_ms: now_ms() - ago_min * MIN,
        actions: if reply {
            vec![NotificationAction {
                id: "reply".into(),
                title: "Répondre".into(),
                is_reply: true,
            }]
        } else {
            Vec::new()
        },
        ..Default::default()
    })
}

/// Publie les données ; renvoie les identifiants des événements.
pub fn publish(client: &Client, ringing: bool) -> Result<Vec<String>> {
    client.update_status(DeviceStatus {
        battery_percent: Some(78),
        charging: false,
        network: "wifi".into(),
        signal_level: Some(4),
        storage_total_bytes: 128 * 1_073_741_824,
        storage_free_bytes: 41 * 1_073_741_824,
        ..Default::default()
    });
    let alice = "+33612345678";
    let bob = "+33698765432";
    let bodies = vec![
        sms(
            "d1",
            "t-alice",
            alice,
            "Alice Martin",
            "Salut ! Tu es dispo ce soir ?",
            false,
            180,
            true,
        ),
        sms(
            "d2",
            "t-alice",
            alice,
            "Alice Martin",
            "Oui, vers 19 h ça te va ?",
            true,
            175,
            true,
        ),
        sms(
            "d3",
            "t-alice",
            alice,
            "Alice Martin",
            "Parfait, on se retrouve au café du port.",
            false,
            170,
            true,
        ),
        sms(
            "d4",
            "t-alice",
            alice,
            "Alice Martin",
            "J'ai réservé une table en terrasse 🌞",
            false,
            12,
            false,
        ),
        sms(
            "d5",
            "t-bob",
            bob,
            "Bob Durand",
            "Le colis est arrivé, je te le dépose demain.",
            false,
            60 * 26,
            true,
        ),
        sms(
            "d6",
            "t-bob",
            bob,
            "Bob Durand",
            "Merci beaucoup !",
            true,
            60 * 25,
            true,
        ),
        sms(
            "d7",
            "t-bank",
            "38015",
            "",
            "Votre code de confirmation est 482913.",
            false,
            45,
            false,
        ),
        call("c1", bob, "Bob Durand", CallState::Missed, 35, 0),
        call("c2", alice, "Alice Martin", CallState::Ended, 60 * 5, 312),
        call("c3", "+33140000000", "", CallState::Outgoing, 60 * 30, 95),
        notification(
            "n1",
            "com.whatsapp",
            "WhatsApp",
            "Famille",
            "Maman : Vous venez dimanche ?",
            8,
            true,
        ),
        notification(
            "n2",
            "com.google.android.gm",
            "Gmail",
            "Facture d'électricité",
            "Votre facture de décembre est disponible.",
            95,
            false,
        ),
        notification(
            "n3",
            "org.thoughtcrime.securesms",
            "Signal",
            "Claire",
            "Tu as vu le match hier ?",
            20,
            true,
        ),
        notification(
            "n4",
            "com.google.android.calendar",
            "Agenda",
            "Réunion d'équipe",
            "Demain à 10:00 · Salle 3",
            140,
            false,
        ),
    ];
    let mut ids = Vec::new();
    for body in bodies {
        ids.push(client.publish(body)?);
    }
    if ringing {
        ids.push(client.publish(call("c4", alice, "Alice Martin", CallState::Ringing, 0, 0))?);
    }
    Ok(ids)
}

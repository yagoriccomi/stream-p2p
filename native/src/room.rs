//! Slice 6b: chat, apelido, passar a vez e moderação, com as mensagens do servidor sem mudança
//! (server/index.js 'chat' | 'rename' | 'passTurn' | 'mod'). O filho (main.rs) é dono do WS:
//!   stdin  `{"cmd":"chat","text"}` | `{"cmd":"rename","name"}` | `{"cmd":"passTurn","id"}`
//!          | `{"cmd":"mod","action":"muteForAll"|"kick"|"ban","id"}`
//!   stdout `Evento: {mensagem do servidor}` (session ganha "me"); o prefixo não começa com `{`,
//!          então os harnesses que leem `{"stats":..}` não mudam.
//! A janela (ui.rs) monta a lista de pessoas com a mesma matriz CAN de server/session.js.
use serde_json::{json, Value};

use crate::ui::Person;

const MAX_CHAT: usize = 500; // server/session.js MAX_CHAT

/// stdin command → WS message; None when it is not one of ours or is malformed.
pub fn to_ws(v: &Value) -> Option<Value> {
    let s = |k: &str| v[k].as_str();
    match v["cmd"].as_str()? {
        "chat" => {
            let text = s("text")?.trim();
            (!text.is_empty()).then(|| json!({"type": "chat", "text": text.chars().take(MAX_CHAT).collect::<String>()}))
        }
        // The server validates (empty, 24 chars, taken) and answers an error the window shows.
        "rename" => Some(json!({"type": "rename", "name": s("name")?.trim()})),
        "passTurn" => Some(json!({"type": "passTurn", "id": s("id")?})),
        "mod" => {
            // ponytail: promote/demote/transferOwner (owner-only, rare) stay on the web for now.
            let (action, id) = (s("action")?, s("id")?);
            ["muteForAll", "kick", "ban"].contains(&action).then(|| json!({"type": "mod", "action": action, "id": id}))
        }
        _ => None,
    }
}

/// Server message → the stdout event line for the window, or None when the window needn't know.
pub fn event(m: &Value, me: &str) -> Option<String> {
    match m["type"].as_str()? {
        "session" => {
            let mut m = m.clone();
            m["me"] = json!(me);
            Some(format!("Evento: {m}"))
        }
        "chat" | "error" | "notice" | "forceMute" | "ended" => Some(format!("Evento: {m}")),
        _ => None,
    }
}

/// People panel rows, with what this user may do to each (server/session.js CAN, same rules).
/// `vol` keeps the slider the user already moved (id → 0..2).
pub fn people(s: &Value, me: &str, vol: impl Fn(&str) -> f32) -> Vec<Person> {
    let members = s["members"].as_array().cloned().unwrap_or_default();
    let role = |m: &Value| m["role"].as_str().unwrap_or("member").to_string();
    let a = members.iter().find(|m| m["id"] == me).map(&role).unwrap_or_default();
    let presenter = s["presenterId"].as_str().unwrap_or_default();
    let staff = a == "owner" || a == "mod";
    let pass = staff || (s["settings"]["presenterCanPass"].as_bool().unwrap_or(false) && presenter == me);
    members
        .iter()
        .map(|m| {
            let (id, t) = (m["id"].as_str().unwrap_or_default(), role(m));
            let other = id != me;
            let outranks = other && (a == "owner" || (a == "mod" && t == "member"));
            let mic = m["mic"].as_bool().unwrap_or(false);
            Person {
                id: id.into(),
                name: m["name"].as_str().unwrap_or_default().into(),
                you: !other,
                mic,
                role: match t.as_str() { "owner" => "dono(a)", "mod" => "moderador(a)", _ => "" }.into(),
                live: id == presenter,
                vol: vol(id),
                can_mute: mic && outranks,
                can_pass: other && pass && id != presenter,
                can_kick: outranks,
                can_ban: other && a == "owner",
            }
        })
        .collect()
}

/// One line of the chat log. ponytail: no HH:MM like the web (needs the local time zone).
pub fn chat_line(m: &Value) -> String {
    format!("{}: {}", m["name"].as_str().unwrap_or_default(), m["text"].as_str().unwrap_or_default())
}

/// Status line for errors and notices, in the web's words (web/app.js).
pub fn status(m: &Value) -> Option<String> {
    let reason = m["reason"].as_str().unwrap_or_default();
    Some(match m["type"].as_str()? {
        "error" if m["op"] == "rename" => format!("Não deu para trocar o apelido: {reason}"),
        "error" | "notice" | "ended" => reason.to_string(),
        "forceMute" => format!("{} silenciou seu microfone para todos. Você pode ligar de novo quando quiser.", m["by"].as_str().unwrap_or("?")),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_server_messages() {
        assert_eq!(to_ws(&json!({"cmd": "chat", "text": "  oi  "})), Some(json!({"type": "chat", "text": "oi"})));
        assert_eq!(to_ws(&json!({"cmd": "chat", "text": "   "})), None);
        let long = "é".repeat(600);
        assert_eq!(to_ws(&json!({"cmd": "chat", "text": long})).unwrap()["text"].as_str().unwrap().chars().count(), 500);
        assert_eq!(to_ws(&json!({"cmd": "rename", "name": " Ana "})), Some(json!({"type": "rename", "name": "Ana"})));
        assert_eq!(to_ws(&json!({"cmd": "passTurn", "id": "x"})), Some(json!({"type": "passTurn", "id": "x"})));
        assert_eq!(to_ws(&json!({"cmd": "mod", "action": "ban", "id": "x"})), Some(json!({"type": "mod", "action": "ban", "id": "x"})));
        assert_eq!(to_ws(&json!({"cmd": "mod", "action": "transferOwner", "id": "x"})), None);
        assert_eq!(to_ws(&json!({"cmd": "mod", "action": "kick"})), None);
        assert_eq!(to_ws(&json!({"cmd": "stats"})), None);
    }

    #[test]
    fn forwards_only_window_events() {
        let e = event(&json!({"type": "session", "session": {"code": "abcd-ef"}}), "me1").unwrap();
        let v: Value = serde_json::from_str(e.strip_prefix("Evento: ").unwrap()).unwrap();
        assert_eq!((v["me"].as_str(), v["session"]["code"].as_str()), (Some("me1"), Some("abcd-ef")));
        assert!(event(&json!({"type": "chat", "name": "A", "text": "oi"}), "").is_some());
        assert!(event(&json!({"type": "signal"}), "").is_none());
        assert_eq!(chat_line(&json!({"type": "chat", "name": "A", "text": "oi"})), "A: oi");
    }

    #[test]
    fn can_matrix_matches_server() {
        let s = json!({"presenterId": "own", "settings": {"presenterCanPass": true}, "members": [
            {"id": "own", "name": "Dono", "role": "owner", "mic": true},
            {"id": "mod", "name": "Mod", "role": "mod", "mic": true},
            {"id": "mem", "name": "Web", "role": "member", "mic": false},
        ]});
        let flags = |me: &str| people(&s, me, |_| 1.0).iter().map(|p| (p.can_mute, p.can_pass, p.can_kick, p.can_ban)).collect::<Vec<_>>();
        // owner: everyone else; mic off means nothing to mute
        assert_eq!(flags("own"), [(false, false, false, false), (true, true, true, true), (false, true, true, true)]);
        // mod: only members, never ban; passes the turn (staff) to anyone but the presenter
        assert_eq!(flags("mod"), [(false, false, false, false), (false, false, false, false), (false, true, true, false)]);
        // member: nothing
        assert_eq!(flags("mem"), [(false, false, false, false); 3]);
        let p = &people(&s, "own", |id| if id == "mem" { 0.5 } else { 1.0 })[2];
        assert_eq!((p.name.as_str(), p.you, p.live, p.vol), ("Web", false, false, 0.5));
        assert_eq!(people(&s, "own", |_| 1.0)[0].role.as_str(), "dono(a)");
    }

    #[test]
    fn status_texts() {
        assert_eq!(status(&json!({"type": "error", "op": "rename", "reason": "x"})).unwrap(), "Não deu para trocar o apelido: x");
        assert!(status(&json!({"type": "forceMute", "by": "Ana"})).unwrap().starts_with("Ana silenciou"));
        assert_eq!(status(&json!({"type": "session"})), None);
    }
}

//! Slice 6b: chat, apelido, passar a vez e moderação, com as mensagens do servidor sem mudança
//! (server/index.js 'chat' | 'rename' | 'passTurn' | 'mod'). O filho (main.rs) é dono do WS:
//!   stdin  `{"cmd":"chat","text"}` | `{"cmd":"rename","name"}` | `{"cmd":"passTurn","id"}`
//!          | `{"cmd":"mod","action":"muteForAll"|"kick"|"ban","id"}`
//!          | `{"cmd":"requestTurn"|"cancelRequest"}` | `{"cmd":"declineRequest","id"}` (slice 15b)
//!          | `{"cmd":"pause","paused"}` | `{"cmd":"startStream"}` (main.rs: they touch the encoder)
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
        "requestTurn" | "cancelRequest" => Some(json!({"type": v["cmd"]})),
        "declineRequest" => Some(json!({"type": "declineRequest", "id": s("id")?})),
        "mod" => {
            let (action, id) = (s("action")?, s("id")?);
            ["muteForAll", "kick", "ban", "promote", "demote", "transferOwner"].contains(&action).then(|| json!({"type": "mod", "action": action, "id": id}))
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
        "chat" | "error" | "notice" | "forceMute" | "ended" | "yourTurn" | "_closed" | "hello" => Some(format!("Evento: {m}")),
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

/// The turn controls of the web footer and request banner (web/app.js renderFooter/renderRequest).
#[derive(Debug, Default, PartialEq)]
pub struct Turn {
    /// Footer button: "" (hidden: I am presenting) | "Transmitir" | "Transmitir agora" | "Pedir a vez" | "Cancelar pedido".
    pub label: &'static str,
    /// Its command: "startStream" | "requestTurn" | "cancelRequest".
    pub action: &'static str,
    pub presenting: bool,
    pub paused: bool,
    /// "Ana pediu a vez (+1 na fila)." for who may approve, else "".
    pub banner: String,
    pub next: String,
}

pub fn turn(s: &Value, me: &str, now_ms: u64) -> Turn {
    let presenter = s["presenterId"].as_str();
    let grant = s["grant"]["id"].as_str().filter(|_| s["grant"]["until"].as_u64().unwrap_or(0) > now_ms);
    let queue: Vec<&str> = s["queue"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let presenting = presenter == Some(me);
    let (label, action) = if presenting {
        ("", "")
    } else if presenter.is_none() && grant.is_none_or(|g| g == me) {
        (if grant == Some(me) { "Transmitir agora" } else { "Transmitir" }, "startStream")
    } else if queue.contains(&me) {
        ("Cancelar pedido", "cancelRequest")
    } else {
        ("Pedir a vez", "requestTurn")
    };
    // CAN.approveRequest = CAN.passTurn (server/session.js): staff, or the presenter when allowed.
    let role = s["members"].as_array().into_iter().flatten().find(|m| m["id"] == me).and_then(|m| m["role"].as_str());
    let may = matches!(role, Some("owner" | "mod")) || (presenting && s["settings"]["presenterCanPass"].as_bool().unwrap_or(false));
    let next = queue.iter().find(|&&q| q != me).map(|q| q.to_string()).unwrap_or_default();
    let banner = if next.is_empty() || !may {
        String::new()
    } else {
        let name = s["members"].as_array().into_iter().flatten().find(|m| m["id"] == next.as_str()).and_then(|m| m["name"].as_str()).unwrap_or("Alguém");
        let more = if queue.len() > 1 { format!(" (+{} na fila)", queue.len() - 1) } else { String::new() };
        format!("{name} pediu a vez{more}.")
    };
    Turn { label, action, presenting, paused: presenting && s["presenterState"]["paused"].as_bool().unwrap_or(false), banner, next }
}

/// One line of the chat log, "HH:MM name: text" like the web. `bias_min` = UTC minus local time.
pub fn chat_line(m: &Value, bias_min: i64) -> String {
    let (name, text) = (m["name"].as_str().unwrap_or_default(), m["text"].as_str().unwrap_or_default());
    match m["at"].as_i64() {
        Some(at) => {
            let min = (at / 60_000 - bias_min).rem_euclid(24 * 60);
            format!("{:02}:{:02} {name}: {text}", min / 60, min % 60)
        }
        None => format!("{name}: {text}"),
    }
}

/// Current local time zone bias in minutes (UTC = local + bias), daylight saving included.
pub fn tz_bias() -> i64 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tz = TIME_ZONE_INFORMATION::default();
    let r = unsafe { GetTimeZoneInformation(&mut tz) };
    (tz.Bias + if r == 2 { tz.DaylightBias } else { tz.StandardBias }) as i64
}

/// Connection banner text (web/app.js #conn): Some("") hides it, None leaves it alone.
pub fn conn_banner(m: &Value, in_session: bool) -> Option<&'static str> {
    match m["type"].as_str()? {
        "_closed" => Some(if in_session { "Reconectando à sessão…" } else { "Reconectando ao servidor…" }),
        "hello" | "session" | "ended" => Some(""),
        _ => None,
    }
}

/// Rejoin rejected by the server (web/app.js onError op === 'join' && pending === 'rejoin').
pub fn rejoin_failed(m: &Value, in_session: bool) -> Option<String> {
    if in_session && m["type"] == "error" && m["op"] == "join" {
        Some(format!("Não deu para voltar à sessão. {}", m["reason"].as_str().unwrap_or_default()))
    } else {
        None
    }
}

/// Status line for errors and notices, in the web's words (web/app.js).
pub fn status(m: &Value) -> Option<String> {
    let reason = m["reason"].as_str().unwrap_or_default();
    Some(match m["type"].as_str()? {
        "error" if m["op"] == "rename" => format!("Não deu para trocar o apelido: {reason}"),
        "error" | "notice" | "ended" => reason.to_string(),
        "yourTurn" => "Sua vez de transmitir. Você tem 1 minuto para começar.".into(),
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
        assert_eq!(to_ws(&json!({"cmd": "mod", "action": "transferOwner", "id": "x"})), Some(json!({"type": "mod", "action": "transferOwner", "id": "x"})));
        assert_eq!(to_ws(&json!({"cmd": "mod", "action": "nuke", "id": "x"})), None);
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
        assert_eq!(chat_line(&json!({"type": "chat", "name": "A", "text": "oi"}), 0), "A: oi");
        // 1970-01-01 01:05 UTC shown in UTC-3 is 22:05.
        assert_eq!(chat_line(&json!({"name": "A", "text": "oi", "at": 3_900_000}), 180), "22:05 A: oi");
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
    fn server_feedback_survives_the_event_pipe() {
        for (kind, code, reason) in [("error", 400, "Digite um apelido."), ("notice", 409, "Você pode pedir de novo.")] {
            let message = json!({"type": kind, "op": "create", "code": code, "reason": reason});
            let line = event(&message, "").unwrap();
            let decoded = serde_json::from_str(line.strip_prefix("Evento: ").unwrap()).unwrap();
            assert_eq!(decoded, message);
            assert_eq!(status(&decoded).as_deref(), Some(reason));
        }
    }

    #[test]
    fn status_texts() {
        assert_eq!(status(&json!({"type": "error", "op": "rename", "reason": "x"})).unwrap(), "Não deu para trocar o apelido: x");
        assert!(status(&json!({"type": "forceMute", "by": "Ana"})).unwrap().starts_with("Ana silenciou"));
        assert_eq!(status(&json!({"type": "session"})), None);
        assert!(status(&json!({"type": "yourTurn"})).unwrap().starts_with("Sua vez de transmitir"));
    }

    #[test]
    fn turn_matches_web_footer_and_banner() {
        assert_eq!(to_ws(&json!({"cmd": "requestTurn"})), Some(json!({"type": "requestTurn"})));
        assert_eq!(to_ws(&json!({"cmd": "cancelRequest"})), Some(json!({"type": "cancelRequest"})));
        assert_eq!(to_ws(&json!({"cmd": "declineRequest", "id": "x"})), Some(json!({"type": "declineRequest", "id": "x"})));
        let members = json!([{"id": "own", "name": "Dono", "role": "owner"}, {"id": "a", "name": "Ana", "role": "member"}, {"id": "b", "name": "Bia", "role": "member"}]);
        let s = |p: Value, q: Value, g: Value| json!({"presenterId": p, "queue": q, "grant": g, "members": members, "settings": {"presenterCanPass": true}, "presenterState": {"paused": true}});
        // someone else live: ask; asked: cancel; the owner sees the banner with the queue size
        let live = s(json!("a"), json!(["b", "own"]), Value::Null);
        assert_eq!((turn(&live, "b", 0).label, turn(&live, "b", 0).action), ("Cancelar pedido", "cancelRequest"));
        let o = turn(&live, "own", 0);
        assert_eq!((o.label, o.banner.as_str(), o.next.as_str()), ("Cancelar pedido", "Bia pediu a vez (+1 na fila).", "b"));
        let p = turn(&live, "a", 0);
        assert_eq!((p.label, p.presenting, p.paused, p.banner.as_str()), ("", true, true, "Bia pediu a vez (+1 na fila)."));
        assert_eq!(turn(&s(json!("a"), json!([]), Value::Null), "b", 0).label, "Pedir a vez");
        assert_eq!(turn(&s(json!("a"), json!(["own"]), Value::Null), "b", 0).banner, "", "members don't approve");
        // nobody live: start; a live grant to someone else means ask; mine means start now; expired is free
        let g = |id: &str, until: u64| s(Value::Null, json!([]), json!({"id": id, "until": until}));
        assert_eq!(turn(&g("a", 10), "b", 5).label, "Pedir a vez");
        assert_eq!(turn(&g("b", 10), "b", 5).label, "Transmitir agora");
        assert_eq!(turn(&g("a", 10), "b", 50).label, "Transmitir");
        assert!(!turn(&g("a", 10), "b", 50).paused);
    }

    #[test]
    fn reconnect_banner_and_rejoin_error() {
        assert!(event(&json!({"type": "_closed", "reason": "eof"}), "").is_some());
        assert!(event(&json!({"type": "hello", "id": "p1"}), "").is_some());
        assert_eq!(conn_banner(&json!({"type": "_closed"}), true), Some("Reconectando à sessão…"));
        assert_eq!(conn_banner(&json!({"type": "_closed"}), false), Some("Reconectando ao servidor…"));
        assert_eq!(conn_banner(&json!({"type": "hello"}), true), Some(""));
        assert_eq!(conn_banner(&json!({"type": "session"}), true), Some(""));
        assert_eq!(conn_banner(&json!({"type": "ended"}), true), Some(""));
        assert_eq!(conn_banner(&json!({"type": "chat"}), true), None);
        assert_eq!(
            rejoin_failed(&json!({"type": "error", "op": "join", "reason": "A sessão terminou."}), true).as_deref(),
            Some("Não deu para voltar à sessão. A sessão terminou.")
        );
        assert_eq!(rejoin_failed(&json!({"type": "error", "op": "join", "reason": "x"}), false), None);
        assert_eq!(rejoin_failed(&json!({"type": "error", "op": "rename", "reason": "x"}), true), None);
    }
}

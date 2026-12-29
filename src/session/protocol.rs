//! Messages exchanged with the RCC companion script.
//!
//! This is RCC's own format, carried over documented Open Cloud APIs. It is
//! **not** a Roblox network protocol. `companion/RccCompanion.server.luau` is
//! the other half; change `VERSION` in both when changing the format.

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;

pub const VERSION: u32 = 1;
pub const TOPIC: &str = "rcc-command";
pub const STATE_MAP: &str = "rcc-state";
/// MessagingService limit.
pub const MAX_MESSAGE: usize = 1024;

/// An instruction for one server. All servers of the universe receive it and
/// ignore it unless `job` matches.
#[derive(Debug, Serialize)]
pub struct Envelope<'a> {
    pub v: u32,
    pub job: &'a str,
    pub sid: &'a str,
    pub id: u64,
    #[serde(flatten)]
    pub action: &'a Action,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Action {
    /// Opens the session, or keeps it alive.
    Attach {
        name: String,
    },
    Detach,
    Spawn,
    Despawn,
    Move {
        x: f64,
        y: f64,
        z: f64,
    },
    Jump,
    Say {
        text: String,
    },
    Whisper {
        to: String,
        text: String,
    },
    Do {
        name: String,
        args: Vec<String>,
    },
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Attach { .. } => "attach",
            Self::Detach => "detach",
            Self::Spawn => "spawn",
            Self::Despawn => "despawn",
            Self::Move { .. } => "move",
            Self::Jump => "jump",
            Self::Say { .. } => "chat",
            Self::Whisper { .. } => "whisper",
            Self::Do { .. } => "action",
        }
    }
}

/// State a server publishes about itself.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Snapshot {
    #[serde(deserialize_with = "whole")]
    pub v: u64,
    #[serde(deserialize_with = "whole")]
    pub place: u64,
    /// Increases with every write, so a frozen server can be told from a live one.
    #[serde(deserialize_with = "whole")]
    pub seq: u64,
    #[serde(deserialize_with = "whole")]
    pub count: u64,
    #[serde(deserialize_with = "whole")]
    pub max: u64,
    /// Only filled while a session is attached.
    #[serde(default, deserialize_with = "list")]
    pub players: Vec<Player>,
    #[serde(default, deserialize_with = "list")]
    pub sessions: Vec<Attachment>,
    #[serde(default, deserialize_with = "list")]
    pub rejected: Vec<Rejection>,
    #[serde(default, deserialize_with = "list")]
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Player {
    #[serde(deserialize_with = "whole")]
    pub id: u64,
    pub name: String,
    /// Missing while the character is not spawned.
    pub pos: Option<[f64; 3]>,
    pub hp: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Attachment {
    pub sid: String,
    #[serde(default, deserialize_with = "list")]
    pub acks: Vec<Ack>,
    pub avatar: Option<Avatar>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Ack {
    #[serde(deserialize_with = "whole")]
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub msg: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Avatar {
    pub pos: [f64; 3],
    pub hp: f64,
    pub maxhp: f64,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Rejection {
    pub sid: String,
    pub msg: String,
}

/// Luau has one number type, so accept `5.0` where a whole number is meant.
fn whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let number = f64::deserialize(deserializer)?;
    if number >= 0.0 && number.fract() == 0.0 && number < 9_007_199_254_740_992.0 {
        Ok(number as u64)
    } else {
        Err(serde::de::Error::custom(format!("expected a whole number, found {number}")))
    }
}

/// Luau cannot tell an empty list from an empty map, so `{}` may mean either.
fn list<'de, D: Deserializer<'de>, T: DeserializeOwned>(deserializer: D) -> Result<Vec<T>, D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        other => serde_json::from_value(other).map_err(serde::de::Error::custom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_is_flat() {
        let action = Action::Move { x: 1.0, y: 2.5, z: -3.0 };
        let envelope = Envelope { v: VERSION, job: "J", sid: "S", id: 7, action: &action };
        assert_eq!(
            serde_json::to_value(&envelope).unwrap(),
            serde_json::json!({"v":1,"job":"J","sid":"S","id":7,"op":"move","x":1.0,"y":2.5,"z":-3.0})
        );
        let detach = Envelope { action: &Action::Detach, ..envelope };
        assert_eq!(serde_json::to_value(&detach).unwrap()["op"], "detach");
    }

    #[test]
    fn snapshot_accepts_luau_numbers_and_missing_parts() {
        let snapshot: Snapshot = serde_json::from_str(
            r#"{"v":1.0,"place":5,"seq":2,"count":1,"max":10,"rejected":{},"sessions":[],
                "players":[{"id":156.0,"name":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(snapshot.players[0].id, 156);
        assert_eq!(snapshot.players[0].pos, None);
        assert!(
            serde_json::from_str::<Snapshot>(r#"{"v":1.5,"place":5,"seq":2,"count":1,"max":1}"#).is_err()
        );
    }
}

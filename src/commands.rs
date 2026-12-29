//! Command table, parsing and completion.
//!
//! The table is the single source for /help, aliases and completion. A command
//! belongs in it only if it works.

use crate::discovery::ServerFilter;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Help,
    Search(String),
    Place(u64),
    Servers { place: u64, filter: ServerFilter },
    More,
    Connect(u64),
    Server { job: String, place: Option<u64> },
    Leave,
    Reconnect,
    Status,
    Players,
    Position,
    Spawn,
    Despawn,
    Move { x: f64, y: f64, z: f64 },
    Jump,
    Chat(String),
    Whisper { to: String, text: String },
    Actions,
    Do { name: String, args: Vec<String> },
    Accounts,
    Switch(String),
    Sessions,
    ApiKey(Option<String>),
    Login(Option<String>),
    Whoami,
    Logout(Option<String>),
    Performance,
    Config,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Discover,
    Connection,
    /// Needs a connected session.
    InServer,
    Accounts,
    System,
}

impl Group {
    pub const ALL: [Self; 5] =
        [Self::Discover, Self::Connection, Self::InServer, Self::Accounts, Self::System];
    pub fn title(self) -> &'static str {
        match self {
            Self::Discover => "Discover (any experience)",
            Self::Connection => "Connection (experiences you control)",
            Self::InServer => "In a server (needs a connected session)",
            Self::Accounts => "Accounts",
            Self::System => "System",
        }
    }
}

pub struct Spec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub help: &'static str,
    pub group: Group,
}

const fn spec(
    name: &'static str,
    aliases: &'static [&'static str],
    usage: &'static str,
    help: &'static str,
    group: Group,
) -> Spec {
    Spec { name, aliases, usage, help, group }
}

pub const COMMANDS: &[Spec] = &[
    spec("search", &["find"], "<text>", "Search for experiences", Group::Discover),
    spec("place", &["info"], "<place_id>", "Show details of an experience", Group::Discover),
    spec(
        "servers",
        &["list"],
        "<place_id> [min=N] [max=N] [free=N] [order=asc|desc]",
        "List public servers",
        Group::Discover,
    ),
    spec("more", &["next"], "", "Next page of /servers", Group::Discover),
    spec("connect", &["join"], "<place_id>", "Open a session with the fullest server", Group::Connection),
    spec("server", &[], "<job_id> [place_id]", "Open a session with one server", Group::Connection),
    spec("leave", &["disconnect"], "", "End the session", Group::Connection),
    spec("reconnect", &["rc"], "", "Connect to the previous server again", Group::Connection),
    spec("status", &["st"], "", "Show the connection", Group::Connection),
    spec("players", &["who"], "", "List players in the server", Group::InServer),
    spec("position", &["pos"], "", "Show the avatar's position and health", Group::InServer),
    spec("spawn", &["respawn"], "", "Spawn your avatar (an NPC), or replace it", Group::InServer),
    spec("despawn", &[], "", "Remove your avatar", Group::InServer),
    spec("move", &["walk"], "<x> <y> <z>", "Walk the avatar to a position", Group::InServer),
    spec("jump", &[], "", "Make the avatar jump", Group::InServer),
    spec("chat", &["say"], "<message>", "Show a message to everyone in the server", Group::InServer),
    spec("whisper", &["w", "msg"], "<username> <message>", "Show a message to one player", Group::InServer),
    spec("actions", &[], "", "List actions this experience offers", Group::InServer),
    spec("do", &["run"], "<action> [arguments]", "Run an action this experience offers", Group::InServer),
    spec("accounts", &[], "", "List accounts", Group::Accounts),
    spec("switch", &["use"], "<account>", "Change the active account", Group::Accounts),
    spec("sessions", &[], "", "List the sessions of all accounts", Group::Accounts),
    spec("apikey", &[], "[account]", "Store an Open Cloud API key (asked for privately)", Group::Accounts),
    spec("login", &[], "[account]", "Sign in with Roblox in your browser", Group::Accounts),
    spec("whoami", &[], "", "Check that the sign-in is still valid", Group::Accounts),
    spec("logout", &[], "[account]", "Delete the stored credentials", Group::Accounts),
    spec("performance", &["perf"], "", "Show CPU and memory use", Group::System),
    spec("config", &[], "", "Show the configuration", Group::System),
    spec("help", &["?"], "", "Show this list", Group::System),
    spec("quit", &["exit", "q"], "", "Disconnect everything and exit", Group::System),
];

pub fn lookup(word: &str) -> Option<&'static Spec> {
    let word = word.to_lowercase();
    COMMANDS.iter().find(|s| s.name == word || s.aliases.contains(&word.as_str()))
}

/// Parses one line. The leading slash is required, so that a mistyped message
/// or a pasted secret is never treated as a command and echoed back.
pub fn parse(line: &str) -> Result<Command, String> {
    let Some(line) = line.trim().strip_prefix('/') else {
        return Err("Commands start with '/'. Try /help.".into());
    };
    let (word, rest) = split_word(line);
    let Some(spec) = lookup(word) else {
        return Err("Unknown command. Try /help.".into());
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    build(spec.name, rest, &words)
        .ok_or_else(|| format!("Usage: /{} {}", spec.name, spec.usage).trim_end().to_owned())
}

/// `None` means the arguments do not fit the usage.
fn build(name: &str, rest: &str, words: &[&str]) -> Option<Command> {
    let text = || (!rest.is_empty()).then(|| rest.to_owned());
    let optional = || match words {
        [] => Some(None),
        [one] => Some(Some((*one).to_owned())),
        _ => None,
    };
    let bare = |command: Command| words.is_empty().then_some(command);
    match name {
        "search" => text().map(Command::Search),
        "chat" => text().map(Command::Chat),
        "whisper" => {
            let (to, text) = split_word(rest);
            (!to.is_empty() && !text.is_empty())
                .then(|| Command::Whisper { to: to.into(), text: text.into() })
        }
        "place" => one(words).map(Command::Place),
        "connect" => one(words).map(Command::Connect),
        "servers" => {
            let (place, options) = words.split_first()?;
            Some(Command::Servers { place: place.parse().ok()?, filter: filter(options)? })
        }
        "server" => match words {
            [job] if is_job_id(job) => Some(Command::Server { job: (*job).into(), place: None }),
            [job, place] if is_job_id(job) => {
                Some(Command::Server { job: (*job).into(), place: Some(place.parse().ok()?) })
            }
            _ => None,
        },
        "move" => {
            let [x, y, z] = words else { return None };
            let coordinate = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite());
            Some(Command::Move { x: coordinate(x)?, y: coordinate(y)?, z: coordinate(z)? })
        }
        "do" => {
            let (name, args) = words.split_first()?;
            Some(Command::Do { name: (*name).into(), args: args.iter().map(|s| (*s).to_owned()).collect() })
        }
        "switch" => one(words).map(Command::Switch),
        "apikey" => optional().map(Command::ApiKey),
        "login" => optional().map(Command::Login),
        "logout" => optional().map(Command::Logout),
        "more" => bare(Command::More),
        "leave" => bare(Command::Leave),
        "reconnect" => bare(Command::Reconnect),
        "status" => bare(Command::Status),
        "players" => bare(Command::Players),
        "position" => bare(Command::Position),
        "spawn" => bare(Command::Spawn),
        "despawn" => bare(Command::Despawn),
        "jump" => bare(Command::Jump),
        "actions" => bare(Command::Actions),
        "accounts" => bare(Command::Accounts),
        "sessions" => bare(Command::Sessions),
        "whoami" => bare(Command::Whoami),
        "performance" => bare(Command::Performance),
        "config" => bare(Command::Config),
        "help" => bare(Command::Help),
        "quit" => bare(Command::Quit),
        _ => unreachable!("command {name} has no parser"),
    }
}

fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    text.split_once(char::is_whitespace).map_or((text, ""), |(a, b)| (a, b.trim()))
}

fn one<T: std::str::FromStr>(words: &[&str]) -> Option<T> {
    match words {
        [word] => word.parse().ok(),
        _ => None,
    }
}

fn filter(options: &[&str]) -> Option<ServerFilter> {
    let mut filter = ServerFilter::default();
    for option in options {
        match option.split_once('=')? {
            ("min", n) => filter.min_players = Some(n.parse().ok()?),
            ("max", n) => filter.max_players = Some(n.parse().ok()?),
            ("free", n) => filter.min_free = Some(n.parse().ok()?),
            ("order", "asc") => filter.ascending = true,
            ("order", "desc") => filter.ascending = false,
            _ => return None,
        }
    }
    Some(filter)
}

/// Job IDs end up in a URL path, so only accept what they really look like.
fn is_job_id(text: &str) -> bool {
    text.len() == 36 && text.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// What Tab may insert that is not a fixed command name.
#[derive(Debug, Default, Clone)]
pub struct Hints {
    pub accounts: Vec<String>,
    pub servers: Vec<String>,
    pub players: Vec<String>,
    pub actions: Vec<String>,
}

/// Returns where the completed word starts, and the candidates for it.
pub fn complete(line: &str, hints: &Hints) -> (usize, Vec<String>) {
    let Some(rest) = line.strip_prefix('/') else { return (0, vec![]) };
    let start = line.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let partial = line[start..].to_lowercase();
    if start == 0 {
        let names = COMMANDS.iter().map(|s| s.name).filter(|n| n.starts_with(&partial[1..]));
        return (0, names.map(|n| format!("/{n} ")).collect());
    }
    let first_argument = line[..start].split_whitespace().count() == 1;
    let candidates = match lookup(split_word(rest).0).map(|s| s.name) {
        Some("switch" | "apikey" | "login" | "logout") if first_argument => &hints.accounts,
        Some("server") if first_argument => &hints.servers,
        Some("whisper") if first_argument => &hints.players,
        Some("do") if first_argument => &hints.actions,
        _ => return (start, vec![]),
    };
    (start, candidates.iter().filter(|c| c.to_lowercase().starts_with(&partial)).cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_command_has_a_parser_and_unique_names() {
        let mut seen = std::collections::HashSet::new();
        for spec in COMMANDS {
            let _ = build(spec.name, "", &[]); // panics if it is missing
            for name in std::iter::once(&spec.name).chain(spec.aliases) {
                assert!(seen.insert(*name), "{name} is used twice");
            }
        }
    }

    #[test]
    fn parses_arguments() {
        assert_eq!(parse("/connect 42"), Ok(Command::Connect(42)));
        assert_eq!(parse("  /JOIN 42 "), Ok(Command::Connect(42)));
        assert_eq!(parse("/move 1 -2.5 3"), Ok(Command::Move { x: 1.0, y: -2.5, z: 3.0 }));
        assert_eq!(parse("/chat hi   there"), Ok(Command::Chat("hi   there".into())));
        assert_eq!(
            parse("/w Bob hi there"),
            Ok(Command::Whisper { to: "Bob".into(), text: "hi there".into() })
        );
        assert_eq!(
            parse("/servers 7 min=2 free=1 order=asc"),
            Ok(Command::Servers {
                place: 7,
                filter: ServerFilter {
                    min_players: Some(2),
                    min_free: Some(1),
                    ascending: true,
                    max_players: None
                }
            })
        );
    }

    #[test]
    fn rejects_bad_input_with_usage() {
        for bad in [
            "/connect",
            "/connect x",
            "/connect 1 2",
            "/move 1 2",
            "/move 1 NaN 2",
            "/chat",
            "/whisper Bob",
            "/servers 1 min=x",
            "/leave now",
            "/server ../../x",
        ] {
            assert!(parse(bad).unwrap_err().starts_with("Usage: /"), "{bad}");
        }
        assert!(parse("hello").unwrap_err().contains("start with"));
        assert!(!parse("/hunter2").unwrap_err().contains("hunter2"), "input must not be echoed");
    }

    #[test]
    fn completes_commands_and_arguments() {
        let hints = Hints { accounts: vec!["Main".into(), "Alt".into()], ..Hints::default() };
        assert_eq!(complete("/conn", &hints), (0, vec!["/connect ".into()]));
        assert_eq!(complete("/switch m", &hints), (8, vec!["Main".into()]));
        assert_eq!(complete("/use ", &hints).1.len(), 2);
        assert!(complete("/chat m", &hints).1.is_empty());
        assert!(complete("mai", &hints).1.is_empty());
    }
}

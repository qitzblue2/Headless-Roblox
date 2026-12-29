//! A stand-in for Open Cloud with a companion script behind it.
//! It keeps state, so tests exercise whole conversations.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rcc::auth::Secret;
use rcc::http::Http;
use rcc::opencloud::OpenCloud;
use rcc::session::{Manager, State, Status, Target, Tuning};
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub const UNIVERSE: u64 = 1000;
pub const PLACE: u64 = 2000;

#[derive(Default)]
pub struct Game {
    pub place: u64,
    pub seq: u64,
    pub players: Vec<Value>,
    pub sessions: BTreeMap<String, Vec<Value>>,
    pub rejected: Vec<Value>,
}

#[derive(Default)]
pub struct World {
    /// Running servers by job ID.
    pub games: BTreeMap<String, Game>,
    /// API key to the universe it may use. Empty accepts any key.
    pub keys: HashMap<String, u64>,
    /// Commands received: (API key, message).
    pub log: Vec<(String, Value)>,
    pub ignore_attach: bool,
    pub reject_attach: bool,
    /// Accept commands but never answer them.
    pub mute: bool,
    /// Stop writing state, as a hung server would.
    pub frozen: bool,
    pub fail_with: Option<u16>,
}

#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<World>>);

impl Fake {
    pub fn add_game(&self, job: &str, players: usize) {
        let players = (0..players).map(|i| json!({"id": i + 1, "name": format!("P{}", i + 1)})).collect();
        self.0.lock().unwrap().games.insert(job.into(), Game { place: PLACE, players, ..Game::default() });
    }

    pub fn ops(&self) -> Vec<String> {
        self.0.lock().unwrap().log.iter().map(|(_, m)| m["op"].as_str().unwrap().to_owned()).collect()
    }
}

fn state(game: &mut Game, frozen: bool) -> Value {
    if !frozen {
        game.seq += 1;
    }
    let sessions: Vec<Value> =
        game.sessions.iter().map(|(sid, acks)| json!({"sid": sid, "acks": acks})).collect();
    json!({
        "v": 1, "place": game.place, "seq": game.seq, "count": game.players.len(), "max": 50,
        "players": if sessions.is_empty() { vec![] } else { game.players.clone() },
        "sessions": sessions, "rejected": game.rejected, "actions": ["open-door"],
    })
}

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut world = self.0.lock().unwrap();
        if let Some(status) = world.fail_with {
            return ResponseTemplate::new(status).insert_header("retry-after", "0");
        }
        let key = request.headers.get("x-api-key").map_or("", |v| v.to_str().unwrap()).to_owned();
        let path = request.url.path().to_owned();
        let universe: u64 = path
            .trim_start_matches("/cloud/v2/universes/")
            .split([':', '/'])
            .next()
            .unwrap()
            .parse()
            .unwrap();
        if !world.keys.is_empty() {
            match world.keys.get(&key) {
                None => return ResponseTemplate::new(401),
                Some(allowed) if *allowed != universe => return ResponseTemplate::new(403),
                Some(_) => {}
            }
        }
        if path.ends_with(":publishMessage") {
            let body: Value = request.body_json().unwrap();
            assert_eq!(body["topic"], "rcc-command");
            let message: Value = serde_json::from_str(body["message"].as_str().unwrap()).unwrap();
            world.log.push((key, message.clone()));
            let (ignore, reject, mute) = (world.ignore_attach, world.reject_attach, world.mute);
            if let Some(game) = world.games.get_mut(message["job"].as_str().unwrap()) {
                let sid = message["sid"].as_str().unwrap().to_owned();
                match message["op"].as_str().unwrap() {
                    "attach" if ignore => {}
                    "attach" if reject => game.rejected.push(json!({"sid": sid, "msg": "full"})),
                    "attach" => drop(game.sessions.entry(sid).or_default()),
                    "detach" => drop(game.sessions.remove(&sid)),
                    op if !mute => {
                        let ack = json!({"id": message["id"], "ok": op != "jump", "msg": "note"});
                        game.sessions.get_mut(&sid).unwrap().push(ack);
                    }
                    _ => {}
                }
            }
            return ResponseTemplate::new(200).set_body_json(json!({}));
        }
        let frozen = world.frozen;
        let (_, item) = path.split_once("/items").unwrap();
        if let Some(job) = item.strip_prefix('/') {
            return match world.games.get_mut(job) {
                Some(game) => {
                    ResponseTemplate::new(200).set_body_json(json!({"id": job, "value": state(game, frozen)}))
                }
                None => ResponseTemplate::new(404),
            };
        }
        let mut items: Vec<Value> =
            world.games.iter_mut().map(|(job, g)| json!({"id": job, "value": state(g, frozen)})).collect();
        // Something else may be stored in the map; it must be skipped.
        items.push(json!({"id": "junk", "value": 5}));
        ResponseTemplate::new(200).set_body_json(json!({"items": items, "nextPageToken": ""}))
    }
}

pub async fn start() -> (MockServer, Fake) {
    let server = MockServer::start().await;
    let fake = Fake::default();
    Mock::given(any()).respond_with(fake.clone()).mount(&server).await;
    (server, fake)
}

pub fn tuning() -> Tuning {
    let ms = Duration::from_millis;
    Tuning {
        attach_timeout: ms(400),
        fast_poll: ms(20),
        poll: ms(30),
        renew: ms(150),
        stale: ms(400),
        ack_timeout: ms(200),
        attempts: 3,
        backoff: ms(30),
        stable: ms(60_000),
    }
}

pub fn target(job: Option<&str>) -> Target {
    Target { place: PLACE, universe: UNIVERSE, experience: "Test".into(), job: job.map(Into::into) }
}

pub fn cloud(server: &MockServer, key: &str) -> OpenCloud {
    OpenCloud::new(Http::new(Duration::from_secs(2)).unwrap(), &server.uri(), Secret::new(key))
}

/// Waits for a condition, and shows the last status if it never holds.
pub async fn wait(manager: &Manager, account: &str, what: impl Fn(&Status) -> bool) -> Status {
    for _ in 0..500 {
        let status = manager.status(account).unwrap();
        if what(&status) {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never held; last status: {:?}", manager.status(account));
}

pub async fn wait_state(manager: &Manager, account: &str, state: &State) -> Status {
    wait(manager, account, |s| s.state == *state).await
}

pub async fn wait_failed(manager: &Manager, account: &str) -> String {
    match wait(manager, account, |s| matches!(s.state, State::Failed(_))).await.state {
        State::Failed(reason) => reason,
        _ => unreachable!(),
    }
}

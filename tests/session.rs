//! Session behaviour: connecting, commands, loss, reconnection and isolation.

mod common;

use std::time::Duration;

use common::*;
use rcc::session::protocol::Action;
use rcc::session::{Manager, SessionError, State, Tuning};

#[tokio::test]
async fn connects_to_the_fullest_server_and_leaves_cleanly() {
    let (server, fake) = start().await;
    fake.add_game("quiet", 1);
    fake.add_game("busy", 4);
    let mut manager = Manager::new(5);
    manager.connect("A", cloud(&server, "k"), target(None), tuning()).unwrap();
    let status = wait_state(&manager, "A", &State::Connected).await;
    assert_eq!(status.job.as_deref(), Some("busy"));
    assert_eq!(wait(&manager, "A", |s| s.snapshot.players.len() == 4).await.snapshot.max, 50);

    manager.leave("A").await.unwrap();
    assert_eq!(manager.status("A").unwrap().state, State::Disconnected);
    assert_eq!(fake.ops().last().unwrap(), "detach");
    assert_eq!(manager.act("A", Action::Jump), Err(SessionError::NotConnected));
}

#[tokio::test]
async fn never_reports_connected_without_an_acknowledgement() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    fake.0.lock().unwrap().ignore_attach = true;
    let mut manager = Manager::new(5);
    let quick = Tuning { attempts: 0, ..tuning() };
    manager.connect("A", cloud(&server, "k"), target(None), quick).unwrap();
    for _ in 0..30 {
        assert_ne!(manager.status("A").unwrap().state, State::Connected);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(wait_failed(&manager, "A").await.contains("did not answer"));
}

#[tokio::test]
async fn permanent_failures_are_not_retried() {
    let (server, fake) = start().await;
    let mut manager = Manager::new(9);
    manager.connect("empty", cloud(&server, "good"), target(None), tuning()).unwrap();
    assert!(wait_failed(&manager, "empty").await.contains("no running server"));

    fake.add_game("job", 1);
    fake.0.lock().unwrap().keys.extend([("good".to_owned(), UNIVERSE), ("other".to_owned(), 7)]);
    manager.connect("badkey", cloud(&server, "bad"), target(None), tuning()).unwrap();
    assert!(wait_failed(&manager, "badkey").await.contains("401"));
    manager.connect("notmine", cloud(&server, "other"), target(None), tuning()).unwrap();
    assert!(wait_failed(&manager, "notmine").await.contains("experiences you control"));
    manager.connect("nojob", cloud(&server, "good"), target(Some("gone")), tuning()).unwrap();
    assert!(wait_failed(&manager, "nojob").await.contains("gone"));
    fake.0.lock().unwrap().reject_attach = true;
    manager.connect("full", cloud(&server, "good"), target(None), tuning()).unwrap();
    assert!(wait_failed(&manager, "full").await.contains("full"));
}

#[tokio::test]
async fn moves_to_another_server_when_one_shuts_down() {
    let (server, fake) = start().await;
    fake.add_game("first", 5);
    let mut manager = Manager::new(5);
    manager.connect("A", cloud(&server, "k"), target(Some("first")), tuning()).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    fake.0.lock().unwrap().games.clear();
    wait(&manager, "A", |s| matches!(s.state, State::Reconnecting { .. })).await;
    fake.add_game("second", 1);
    let status = wait_state(&manager, "A", &State::Connected).await;
    assert_eq!(status.job.as_deref(), Some("second"));
}

#[tokio::test]
async fn gives_up_after_the_configured_attempts() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    let mut manager = Manager::new(5);
    manager.connect("A", cloud(&server, "k"), target(None), tuning()).unwrap();
    let off = Tuning { attempts: 0, ..tuning() };
    manager.connect("B", cloud(&server, "k"), target(None), off).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    wait_state(&manager, "B", &State::Connected).await;
    fake.0.lock().unwrap().games.clear();
    assert!(wait_failed(&manager, "B").await.contains("shut down"), "B must not reconnect");
    wait(&manager, "A", |s| s.state == State::Reconnecting { attempt: 3 }).await;
    assert!(wait_failed(&manager, "A").await.contains("no running server"));
}

#[tokio::test]
async fn notices_a_frozen_server_and_a_dropped_session() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    let mut manager = Manager::new(5);
    let once = Tuning { attempts: 0, ..tuning() };
    manager.connect("A", cloud(&server, "k"), target(None), once.clone()).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    fake.0.lock().unwrap().frozen = true;
    assert!(wait_failed(&manager, "A").await.contains("stopped sending"));

    fake.0.lock().unwrap().frozen = false;
    // Without renewals, or the fake would simply re-create the session.
    let once = Tuning { renew: Duration::from_secs(60), ..once };
    manager.connect("A", cloud(&server, "k"), target(None), once).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    fake.0.lock().unwrap().games.get_mut("job").unwrap().sessions.clear();
    assert!(wait_failed(&manager, "A").await.contains("ended the session"));
}

#[tokio::test]
async fn survives_a_short_outage_without_reconnecting() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    let mut manager = Manager::new(5);
    let patient = Tuning { stale: Duration::from_secs(20), ..tuning() };
    manager.connect("A", cloud(&server, "k"), target(None), patient).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    fake.0.lock().unwrap().fail_with = Some(503);
    tokio::time::sleep(Duration::from_millis(150)).await;
    fake.0.lock().unwrap().fail_with = None;
    let seq = manager.status("A").unwrap().snapshot.seq;
    wait(&manager, "A", |s| s.snapshot.seq > seq + 1).await;
    assert_eq!(manager.status("A").unwrap().state, State::Connected);
}

#[tokio::test]
async fn leaving_works_while_reconnecting() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    let mut manager = Manager::new(5);
    let slow = Tuning { backoff: Duration::from_secs(60), ..tuning() };
    manager.connect("A", cloud(&server, "k"), target(None), slow).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    fake.0.lock().unwrap().games.clear();
    wait(&manager, "A", |s| matches!(s.state, State::Reconnecting { .. })).await;
    tokio::time::timeout(Duration::from_secs(1), manager.leave("A")).await.unwrap().unwrap();
    assert_eq!(manager.status("A").unwrap().state, State::Disconnected);
}

#[tokio::test]
async fn accounts_are_isolated() {
    let (server, fake) = start().await;
    fake.add_game("job", 2);
    let mut manager = Manager::new(2);
    manager.connect("A", cloud(&server, "key-a"), target(None), tuning()).unwrap();
    manager.connect("B", cloud(&server, "key-b"), target(None), tuning()).unwrap();
    let again = manager.connect("A", cloud(&server, "key-a"), target(None), tuning());
    assert_eq!(again, Err(SessionError::AlreadyActive("A".into())));
    let third = manager.connect("C", cloud(&server, "key-c"), target(None), tuning());
    assert_eq!(third, Err(SessionError::TooMany(2)));
    wait_state(&manager, "A", &State::Connected).await;
    wait_state(&manager, "B", &State::Connected).await;

    manager.act("A", Action::Say { text: "from A".into() }).unwrap();
    manager.leave("A").await.unwrap();
    assert_eq!(manager.status("B").unwrap().state, State::Connected, "B must be unaffected");
    manager.leave_all().await;

    let world = fake.0.lock().unwrap();
    let mut owner = std::collections::HashMap::new();
    for (key, message) in &world.log {
        // Each session ID is used with exactly one key.
        assert_eq!(owner.entry(message["sid"].to_string()).or_insert(key), &key);
        if message["op"] == "say" {
            assert_eq!(key, "key-a");
        }
    }
    assert_eq!(owner.len(), 2);
    assert!(world.games["job"].sessions.is_empty(), "both sessions must have detached");
}

#[tokio::test]
async fn sessions_are_renewed() {
    let (server, fake) = start().await;
    fake.add_game("job", 1);
    let mut manager = Manager::new(1);
    manager.connect("A", cloud(&server, "k"), target(None), tuning()).unwrap();
    wait_state(&manager, "A", &State::Connected).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fake.ops().iter().filter(|o| *o == "attach").count() >= 3);
}

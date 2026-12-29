//! The task that owns one session: connect, serve, notice loss, reconnect.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, sleep_until};
use tracing::{debug, error, info, warn};

use super::protocol::{Action, Attachment, Envelope, Snapshot, VERSION};
use super::{Request, State, Status, Tuning};
use crate::clean;
use crate::http::ApiError;
use crate::opencloud::{OpenCloud, PublishError};

/// Longest wait for a goodbye message, so /leave and /quit stay quick.
const DETACH_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

pub(super) struct Actor {
    account: String,
    cloud: OpenCloud,
    tuning: Tuning,
    inbox: mpsc::Receiver<Request>,
    status: watch::Sender<Status>,
}

/// A server that has acknowledged us.
struct Link {
    job: String,
    sid: String,
    next_id: u64,
}

enum End {
    Left,
    Lost(String),
    /// Retrying cannot help.
    Fatal(String),
}

impl From<ApiError> for End {
    fn from(error: ApiError) -> Self {
        if error.is_transient() {
            return Self::Lost(error.to_string());
        }
        Self::Fatal(match error {
            ApiError::Unauthorized => "the API key was rejected as invalid or expired (HTTP 401)".into(),
            ApiError::Forbidden => "this API key has no access to that experience (HTTP 403). RCC can only \
                connect to experiences you control; see docs/FEASIBILITY.md"
                .into(),
            other => other.to_string(),
        })
    }
}

impl From<PublishError> for End {
    fn from(error: PublishError) -> Self {
        match error {
            PublishError::Api(e) => e.into(),
            e @ PublishError::TooLong(_) => Self::Fatal(e.to_string()),
        }
    }
}

impl Actor {
    pub(super) fn new(
        account: String,
        cloud: OpenCloud,
        tuning: Tuning,
        inbox: mpsc::Receiver<Request>,
        status: watch::Sender<Status>,
    ) -> Self {
        Self { account, cloud, tuning, inbox, status }
    }

    pub(super) async fn run(mut self) {
        let mut attempt = 0;
        let mut ever_connected = false;
        loop {
            let started = Instant::now();
            let mut connected = false;
            let end = self.attempt(ever_connected, &mut connected).await;
            ever_connected |= connected;
            if connected && started.elapsed() >= self.tuning.stable {
                attempt = 0;
            }
            let reason = match end {
                End::Left => {
                    info!("[{}] Disconnected.", self.account);
                    return self.finish(State::Disconnected);
                }
                End::Fatal(reason) => {
                    error!("[{}] Connection failed: {reason}", self.account);
                    return self.finish(State::Failed(reason));
                }
                End::Lost(reason) => reason,
            };
            if attempt >= self.tuning.attempts {
                error!("[{}] Connection lost: {reason}. Not reconnecting.", self.account);
                return self.finish(State::Failed(reason));
            }
            attempt += 1;
            let wait = self.backoff(attempt);
            warn!(
                "[{}] Connection lost: {reason}. Reconnecting in {:.0}s (attempt {attempt} of {}).",
                self.account,
                wait.as_secs_f64(),
                self.tuning.attempts
            );
            self.set_state(State::Reconnecting { attempt });
            tokio::select! {
                () = sleep(wait) => {}
                () = wait_for_leave(&mut self.inbox) => {
                    info!("[{}] Reconnection cancelled. Disconnected.", self.account);
                    return self.finish(State::Disconnected);
                }
            }
        }
    }

    /// Exponential, with jitter so that many sessions do not retry in step.
    fn backoff(&self, attempt: u32) -> Duration {
        let base = self.tuning.backoff * 2u32.saturating_pow(attempt - 1).min(1 << 10);
        let jitter = f64::from(rand::random::<u8>()) / 255.0 * 0.25;
        base.min(MAX_BACKOFF).mul_f64(1.0 + jitter)
    }

    async fn attempt(&mut self, reconnecting: bool, connected: &mut bool) -> End {
        let sid = format!("{:016x}", rand::random::<u64>());
        let establish = establish(&self.account, &self.cloud, &self.tuning, &self.status, sid, reconnecting);
        let result = tokio::select! {
            result = establish => result,
            () = wait_for_leave(&mut self.inbox) => return End::Left,
        };
        let (mut link, snapshot) = match result {
            Ok(link) => link,
            Err(end) => return end,
        };
        *connected = true;
        info!(
            "[{}] Session established with server {} ({} players).",
            self.account, link.job, snapshot.count
        );
        self.status.send_modify(|s| {
            s.state = State::Connected;
            s.job = Some(link.job.clone());
            s.since = Some(Instant::now());
        });
        let end = self.serve(&mut link, snapshot).await;
        if let End::Left = end {
            let universe = self.status.borrow().target.universe;
            let goodbye = send(&self.cloud, universe, &mut link, &Action::Detach);
            match tokio::time::timeout(DETACH_TIMEOUT, goodbye).await {
                Ok(Ok(_)) => {}
                _ => {
                    debug!("[{}] The server was not told; it will drop the session by itself.", self.account)
                }
            }
        }
        end
    }

    async fn serve(&mut self, link: &mut Link, first: Snapshot) -> End {
        let universe = self.status.borrow().target.universe;
        let mut pending: BTreeMap<u64, (&'static str, Instant)> = BTreeMap::new();
        let mut last_fresh = Instant::now();
        let mut seq = first.seq;
        self.publish_snapshot(first, link, true);
        let mut next_poll = tokio::time::Instant::now() + self.tuning.poll;
        let mut next_renew = tokio::time::Instant::now() + self.tuning.renew;
        loop {
            tokio::select! {
                request = self.inbox.recv() => match request {
                    None | Some(Request::Leave) => return End::Left,
                    Some(Request::Act(action)) => {
                        match send(&self.cloud, universe, link, &action).await {
                            Ok(id) => {
                                pending.insert(id, (action.label(), Instant::now()));
                                next_poll = next_poll.min(tokio::time::Instant::now() + self.tuning.fast_poll);
                            }
                            Err(e) => error!("[{}] {} was not sent: {e}", self.account, action.label()),
                        }
                    }
                },
                () = sleep_until(next_renew) => {
                    next_renew += self.tuning.renew;
                    let attach = Action::Attach { name: self.account.clone() };
                    if let Err(e) = send(&self.cloud, universe, link, &attach).await {
                        warn!("[{}] Could not renew the session: {e}", self.account);
                    }
                }
                () = sleep_until(next_poll) => {
                    match self.cloud.server(universe, &link.job).await {
                        Ok(snapshot) => {
                            if snapshot.seq != seq {
                                seq = snapshot.seq;
                                last_fresh = Instant::now();
                            }
                            let Some(ours) = find(&snapshot, &link.sid) else {
                                return End::Lost("the server ended the session".into());
                            };
                            for ack in &ours.acks {
                                let Some((label, _)) = pending.remove(&ack.id) else { continue };
                                let detail = if ack.msg.is_empty() { String::new() } else { format!(": {}", clean(&ack.msg)) };
                                if ack.ok {
                                    info!("[{}] {label} done{detail}", self.account);
                                } else {
                                    warn!("[{}] {label} refused by the server{detail}", self.account);
                                }
                            }
                            self.publish_snapshot(snapshot, link, false);
                        }
                        Err(ApiError::NotFound) => return End::Lost("the server has shut down".into()),
                        Err(e) if e.is_transient() => debug!("[{}] State read failed: {e}", self.account),
                        Err(e) => return e.into(),
                    }
                    if last_fresh.elapsed() >= self.tuning.stale {
                        return End::Lost("the server stopped sending state".into());
                    }
                    pending.retain(|_, (label, sent)| {
                        let waiting = sent.elapsed() < self.tuning.ack_timeout;
                        if !waiting {
                            warn!("[{}] {label}: no answer from the server; it may not have happened.", self.account);
                        }
                        waiting
                    });
                    let wait = if pending.is_empty() { self.tuning.poll } else { self.tuning.fast_poll };
                    next_poll = tokio::time::Instant::now() + wait;
                }
            }
        }
    }

    fn publish_snapshot(&self, snapshot: Snapshot, link: &Link, first: bool) {
        let avatar = find(&snapshot, &link.sid).and_then(|a| a.avatar.clone());
        self.status.send_modify(|status| {
            if !first {
                let before: HashSet<u64> = status.snapshot.players.iter().map(|p| p.id).collect();
                let now: HashSet<u64> = snapshot.players.iter().map(|p| p.id).collect();
                for p in snapshot.players.iter().filter(|p| !before.contains(&p.id)) {
                    info!("[{}] {} joined the server.", self.account, clean(&p.name));
                }
                for p in status.snapshot.players.iter().filter(|p| !now.contains(&p.id)) {
                    info!("[{}] {} left the server.", self.account, clean(&p.name));
                }
                match (&status.avatar, &avatar) {
                    (None, Some(_)) => info!("[{}] Avatar spawned.", self.account),
                    (Some(_), None) => info!("[{}] Avatar is gone.", self.account),
                    _ => {}
                }
            }
            status.avatar = avatar;
            status.snapshot = snapshot;
        });
    }

    fn set_state(&self, state: State) {
        self.status.send_modify(|s| {
            s.state = state;
            s.since = None;
            s.avatar = None;
            s.snapshot = Snapshot::default();
        });
    }

    fn finish(self, state: State) {
        self.set_state(state);
    }
}

async fn establish(
    account: &str,
    cloud: &OpenCloud,
    tuning: &Tuning,
    status: &watch::Sender<Status>,
    sid: String,
    reconnecting: bool,
) -> Result<(Link, Snapshot), End> {
    let target = status.borrow().target.clone();
    info!("[{account}] Looking for a server with the companion script...");
    let mut servers = cloud.live_servers(target.universe).await?;
    servers.retain(|(_, s)| s.place == target.place);
    // While reconnecting, any server will do if the requested one is gone.
    let chosen = target.job.as_ref().and_then(|job| servers.iter().position(|(id, _)| id == job));
    let chosen = match (chosen, &target.job) {
        (Some(index), _) => Some(index),
        (None, Some(job)) if !reconnecting => {
            return Err(End::Fatal(format!(
                "server {job} is not running the companion script, or has shut down"
            )));
        }
        _ => (0..servers.len()).max_by_key(|&i| servers[i].1.count),
    };
    let Some(index) = chosen else {
        let reason = "no running server has the companion script".to_owned();
        return Err(if reconnecting {
            End::Lost(reason)
        } else {
            End::Fatal(format!("{reason}. Install it (see README.md) and make sure someone is playing"))
        });
    };
    let (job, _) = servers.swap_remove(index);

    info!("[{account}] Requesting a session on server {job}...");
    let mut link = Link { job, sid, next_id: 1 };
    let attach = Action::Attach { name: account.to_owned() };
    send(cloud, target.universe, &mut link, &attach).await?;
    let deadline = Instant::now() + tuning.attach_timeout;
    while Instant::now() < deadline {
        sleep(tuning.fast_poll).await;
        let snapshot = match cloud.server(target.universe, &link.job).await {
            Ok(snapshot) => snapshot,
            Err(e) if e.is_transient() => continue,
            Err(ApiError::NotFound) => return Err(End::Lost("the server has shut down".into())),
            Err(e) => return Err(e.into()),
        };
        if let Some(rejection) = snapshot.rejected.iter().find(|r| r.sid == link.sid) {
            return Err(End::Fatal(format!("the server refused the session: {}", clean(&rejection.msg))));
        }
        if find(&snapshot, &link.sid).is_some() {
            return Ok((link, snapshot));
        }
    }
    Err(End::Lost("the server did not answer in time".into()))
}

fn find<'a>(snapshot: &'a Snapshot, sid: &str) -> Option<&'a Attachment> {
    snapshot.sessions.iter().find(|s| s.sid == sid)
}

async fn send(
    cloud: &OpenCloud,
    universe: u64,
    link: &mut Link,
    action: &Action,
) -> Result<u64, PublishError> {
    let id = link.next_id;
    link.next_id += 1;
    let envelope = Envelope { v: VERSION, job: &link.job, sid: &link.sid, id, action };
    cloud.publish(universe, &envelope).await?;
    Ok(id)
}

/// Resolves when the user leaves. Actions sent meanwhile cannot be carried out.
async fn wait_for_leave(inbox: &mut mpsc::Receiver<Request>) {
    while let Some(Request::Act(action)) = inbox.recv().await {
        warn!("{} was dropped: not connected.", action.label());
    }
}

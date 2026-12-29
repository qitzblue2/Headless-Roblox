//! Live sessions with game servers.

mod actor;
pub mod protocol;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::opencloud::OpenCloud;
use protocol::{Action, Snapshot};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Connecting,
    /// The game server has acknowledged this session.
    Connected,
    Reconnecting {
        attempt: u32,
    },
    Disconnected,
    Failed(String),
}

impl State {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Connecting | Self::Connected | Self::Reconnecting { .. })
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Connecting => "CONNECTING",
            Self::Connected => "CONNECTED",
            Self::Reconnecting { .. } => "RECONNECTING",
            Self::Disconnected => "DISCONNECTED",
            Self::Failed(_) => "FAILED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub place: u64,
    pub universe: u64,
    pub experience: String,
    /// A specific server, or the fullest one if `None`.
    pub job: Option<String>,
}

/// What is currently known about a session.
#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    pub target: Target,
    pub job: Option<String>,
    pub since: Option<Instant>,
    pub avatar: Option<protocol::Avatar>,
    pub snapshot: Snapshot,
}

/// Timings. Tests shorten these; everything else uses `from_config`.
#[derive(Debug, Clone)]
pub struct Tuning {
    pub attach_timeout: Duration,
    /// Read interval while waiting for a server to answer.
    pub fast_poll: Duration,
    pub poll: Duration,
    pub renew: Duration,
    /// Without fresh state for this long, the server is considered lost.
    pub stale: Duration,
    pub ack_timeout: Duration,
    /// Zero disables reconnection.
    pub attempts: u32,
    pub backoff: Duration,
    /// A connection must last this long before the attempt counter resets.
    pub stable: Duration,
}

impl Tuning {
    pub fn from_config(config: &Config, automatic_reconnect: bool) -> Self {
        Self {
            attach_timeout: Duration::from_secs(config.network.connection_timeout),
            fast_poll: Duration::from_secs(1),
            poll: Duration::from_secs(config.performance.poll_interval),
            renew: Duration::from_secs(30),
            stale: Duration::from_secs(30.max(config.performance.poll_interval * 5)),
            ack_timeout: Duration::from_secs(15),
            attempts: if automatic_reconnect { config.network.reconnect_attempts } else { 0 },
            backoff: Duration::from_secs(2),
            stable: Duration::from_secs(60),
        }
    }
}

enum Request {
    Act(Action),
    Leave,
}

struct Session {
    requests: mpsc::Sender<Request>,
    status: watch::Receiver<Status>,
    task: JoinHandle<()>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("not connected")]
    NotConnected,
    #[error("{0} is already connected; use /leave first")]
    AlreadyActive(String),
    #[error("the limit of {0} sessions is reached (performance.max_sessions)")]
    TooMany(usize),
    #[error("too many commands are waiting; try again shortly")]
    Busy,
}

/// At most one session per account. Sessions share no state.
pub struct Manager {
    sessions: BTreeMap<String, Session>,
    limit: usize,
}

impl Manager {
    pub fn new(limit: usize) -> Self {
        Self { sessions: BTreeMap::new(), limit }
    }

    pub fn connect(
        &mut self,
        account: &str,
        cloud: OpenCloud,
        target: Target,
        tuning: Tuning,
    ) -> Result<(), SessionError> {
        let is_active = |s: &Session| s.status.borrow().state.is_active();
        if self.sessions.get(account).is_some_and(is_active) {
            return Err(SessionError::AlreadyActive(account.into()));
        }
        if self.sessions.values().filter(|s| is_active(s)).count() >= self.limit {
            return Err(SessionError::TooMany(self.limit));
        }
        let (requests, inbox) = mpsc::channel(16);
        let (publisher, status) = watch::channel(Status {
            state: State::Connecting,
            target,
            job: None,
            since: None,
            avatar: None,
            snapshot: Snapshot::default(),
        });
        let actor = actor::Actor::new(account.to_owned(), cloud, tuning, inbox, publisher);
        let task = tokio::spawn(actor.run());
        self.sessions.insert(account.to_owned(), Session { requests, status, task });
        Ok(())
    }

    /// Status of the account's current or most recent session.
    pub fn status(&self, account: &str) -> Option<Status> {
        self.sessions.get(account).map(|s| s.status.borrow().clone())
    }

    pub fn all(&self) -> impl Iterator<Item = (&str, Status)> {
        self.sessions.iter().map(|(name, s)| (name.as_str(), s.status.borrow().clone()))
    }

    /// Queues an action. The outcome is logged once the server answers.
    pub fn act(&self, account: &str, action: Action) -> Result<(), SessionError> {
        let session = self.sessions.get(account).ok_or(SessionError::NotConnected)?;
        if session.status.borrow().state != State::Connected {
            return Err(SessionError::NotConnected);
        }
        session.requests.try_send(Request::Act(action)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SessionError::Busy,
            mpsc::error::TrySendError::Closed(_) => SessionError::NotConnected,
        })
    }

    /// Ends the session and waits until it has told the server.
    pub async fn leave(&mut self, account: &str) -> Result<(), SessionError> {
        let session = self.sessions.get_mut(account).ok_or(SessionError::NotConnected)?;
        if !session.status.borrow().state.is_active() {
            return Err(SessionError::NotConnected);
        }
        let _ = session.requests.send(Request::Leave).await;
        let _ = (&mut session.task).await;
        Ok(())
    }

    pub async fn leave_all(&mut self) {
        let active: Vec<_> =
            self.all().filter(|(_, s)| s.state.is_active()).map(|(n, _)| n.to_owned()).collect();
        // Signal everyone first so that shutdown does not take one timeout per session.
        for name in &active {
            let _ = self.sessions[name].requests.try_send(Request::Leave);
        }
        for name in &active {
            if let Some(session) = self.sessions.get_mut(name) {
                let _ = tokio::time::timeout(Duration::from_secs(5), &mut session.task).await;
            }
        }
    }
}

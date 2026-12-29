//! The two documented Open Cloud features that carry a live session:
//! MessagingService (RCC to server) and MemoryStore sorted maps (server to RCC).

use serde::Deserialize;
use tracing::warn;

use crate::auth::Secret;
use crate::clean;
use crate::http::{ApiError, Http};
use crate::session::protocol::{Envelope, MAX_MESSAGE, STATE_MAP, Snapshot, TOPIC, VERSION};

/// Bound to one account's API key.
#[derive(Clone)]
pub struct OpenCloud {
    http: Http,
    apis: String,
    key: Secret,
}

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("the message is too long ({0} bytes; the limit is {MAX_MESSAGE})")]
    TooLong(usize),
    #[error(transparent)]
    Api(#[from] ApiError),
}

#[derive(Deserialize)]
struct Item {
    id: String,
    value: serde_json::Value,
}

impl OpenCloud {
    pub fn new(http: Http, apis: &str, key: Secret) -> Self {
        Self { http, apis: apis.into(), key }
    }

    fn items(&self, universe: u64) -> String {
        format!("{}/cloud/v2/universes/{universe}/memory-store/sorted-maps/{STATE_MAP}/items", self.apis)
    }

    pub async fn publish(&self, universe: u64, envelope: &Envelope<'_>) -> Result<(), PublishError> {
        let message = serde_json::to_string(envelope).expect("envelopes always serialize");
        if message.len() > MAX_MESSAGE {
            return Err(PublishError::TooLong(message.len()));
        }
        let request = self
            .http
            .client()
            .post(format!("{}/cloud/v2/universes/{universe}:publishMessage", self.apis))
            .header("x-api-key", self.key.expose())
            .json(&serde_json::json!({ "topic": TOPIC, "message": message }));
        // Safe to repeat: the companion ignores IDs it has already handled.
        self.http.send(request, true).await?;
        Ok(())
    }

    /// Live servers running a compatible companion script, as (job ID, state).
    pub async fn live_servers(&self, universe: u64) -> Result<Vec<(String, Snapshot)>, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            #[serde(default)]
            items: Vec<Item>,
            next_page_token: Option<String>,
        }
        let mut servers = Vec::new();
        let mut token: Option<String> = None;
        // At most 1,000 servers; more than enough to choose one from.
        for _ in 0..5 {
            let mut request = self
                .http
                .client()
                .get(self.items(universe))
                .header("x-api-key", self.key.expose())
                .query(&[("maxPageSize", 200)]);
            if let Some(token) = &token {
                request = request.query(&[("pageToken", token)]);
            }
            let page: Page = self.http.json(request).await?;
            servers.extend(page.items.into_iter().filter_map(|item| {
                match serde_json::from_value::<Snapshot>(item.value) {
                    Ok(snapshot) if snapshot.v == u64::from(VERSION) => return Some((item.id, snapshot)),
                    Ok(snapshot) => warn!(
                        "Server {} runs companion version {}, but this RCC needs {VERSION}.",
                        clean(&item.id),
                        snapshot.v
                    ),
                    Err(e) => warn!("Server {} published unreadable state: {e}", clean(&item.id)),
                }
                None
            }));
            token = page.next_page_token.filter(|t| !t.is_empty());
            if token.is_none() {
                break;
            }
        }
        Ok(servers)
    }

    pub async fn server(&self, universe: u64, job: &str) -> Result<Snapshot, ApiError> {
        let request = self
            .http
            .client()
            .get(format!("{}/{job}", self.items(universe)))
            .header("x-api-key", self.key.expose());
        let item: Item = self.http.json(request).await?;
        serde_json::from_value(item.value).map_err(|e| ApiError::Format(e.to_string()))
    }
}

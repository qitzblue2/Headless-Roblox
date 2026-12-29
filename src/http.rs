//! HTTP client shared by all accounts.
//!
//! It has no cookie store, so nothing can leak between accounts: credentials
//! are attached to individual requests only.

use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response, StatusCode, header::RETRY_AFTER, redirect::Policy};
use serde::de::DeserializeOwned;
use tracing::debug;

const ATTEMPTS: u32 = 3;
const MAX_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, thiserror::Error)]
pub enum ApiError {
    #[error("the credential was rejected as invalid or expired (HTTP 401)")]
    Unauthorized,
    #[error("the credential does not have permission for this (HTTP 403)")]
    Forbidden,
    #[error("not found (HTTP 404)")]
    NotFound,
    #[error("rate limited by Roblox (HTTP 429); try again shortly")]
    RateLimited,
    #[error("Roblox returned HTTP {status}: {message}")]
    Status { status: u16, message: String },
    #[error("the request timed out")]
    Timeout,
    #[error("network error: {0}")]
    Network(String),
    #[error("unexpected response format: {0}")]
    Format(String),
}

impl ApiError {
    /// Whether trying again later could help without the user changing anything.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::RateLimited | Self::Timeout | Self::Network(_) => true,
            Self::Status { status, .. } => *status >= 500,
            _ => false,
        }
    }
}

impl From<reqwest::Error> for ApiError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self::Timeout;
        }
        let error = error.without_url();
        // The useful part (DNS, TLS, refused) is at the end of the source chain.
        let mut text = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(inner) = source {
            text = inner.to_string();
            source = inner.source();
        }
        if error.is_decode() { Self::Format(text) } else { Self::Network(text) }
    }
}

#[derive(Clone)]
pub struct Http {
    client: Client,
}

impl Http {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        let client = Client::builder()
            .user_agent(concat!("RCC-RobloxConsoleClient/", env!("CARGO_PKG_VERSION")))
            .timeout(timeout)
            // A redirect to another host would carry x-api-key along.
            .redirect(Policy::none())
            .pool_max_idle_per_host(2)
            .build()?;
        Ok(Self { client })
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Sends a request, retrying rate limits, and server errors if `idempotent`.
    pub async fn send(&self, request: RequestBuilder, idempotent: bool) -> Result<Response, ApiError> {
        let mut attempt = 1;
        loop {
            let this_try = request.try_clone().expect("requests have in-memory bodies");
            let response = this_try.send().await?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let retryable =
                status == StatusCode::TOO_MANY_REQUESTS || (idempotent && status.is_server_error());
            if retryable && attempt < ATTEMPTS {
                let wait = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()?.parse().ok())
                    .map_or(Duration::from_secs(1 << (attempt - 1)), Duration::from_secs);
                if wait <= MAX_WAIT {
                    debug!("HTTP {status}, retrying in {}s", wait.as_secs());
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                    continue;
                }
            }
            return Err(classify(status, response).await);
        }
    }

    pub async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, ApiError> {
        let body = self.send(request, true).await?.bytes().await?;
        serde_json::from_slice(&body).map_err(|e| ApiError::Format(e.to_string()))
    }
}

async fn classify(status: StatusCode, response: Response) -> ApiError {
    match status.as_u16() {
        401 => ApiError::Unauthorized,
        403 => ApiError::Forbidden,
        404 => ApiError::NotFound,
        429 => ApiError::RateLimited,
        status => {
            let body = response.text().await.unwrap_or_default();
            let message = error_message(&body).unwrap_or_else(|| "no details given".into());
            ApiError::Status { status, message: crate::clean(&message) }
        }
    }
}

/// Roblox uses three error shapes: `{errors:[{message}]}`, `{message}` and OAuth's.
fn error_message(body: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    ["/errors/0/message", "/message", "/error_description", "/error"]
        .iter()
        .find_map(|p| json.pointer(p)?.as_str().filter(|s| !s.is_empty()))
        .map(|s| s.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_error_shape() {
        assert_eq!(error_message(r#"{"errors":[{"message":"a"}]}"#).unwrap(), "a");
        assert_eq!(error_message(r#"{"code":3,"message":"b"}"#).unwrap(), "b");
        assert_eq!(error_message(r#"{"error":"invalid_grant","error_description":"c"}"#).unwrap(), "c");
        assert_eq!(error_message("<html>"), None);
    }
}

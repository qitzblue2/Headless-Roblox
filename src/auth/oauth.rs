//! Sign-in through Roblox's documented OAuth 2.0 flow with PKCE.
//!
//! Passwords, MFA and CAPTCHA stay on Roblox's own page in the user's browser.
//! <https://create.roblox.com/docs/cloud/auth/oauth2-reference>

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::StatusCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use super::{Secret, vault::SignIn};
use crate::http::{ApiError, Http};

const BROWSER_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("the sign-in has expired or was revoked; use /login to sign in again")]
    Expired,
    #[error(transparent)]
    Api(#[from] ApiError),
}

pub struct OAuthClient {
    http: Http,
    base: String,
    client_id: String,
}

/// A sign-in waiting for the user to finish in their browser.
pub struct PendingLogin {
    pub url: Url,
    listener: TcpListener,
    redirect_uri: String,
    verifier: Secret,
    state: String,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: Secret,
    refresh_token: Secret,
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    preferred_username: Option<String>,
}

impl OAuthClient {
    pub fn new(http: Http, apis: &str, client_id: String) -> Self {
        Self { http, base: format!("{apis}/oauth/v1"), client_id }
    }

    pub async fn begin(&self, port: u16) -> Result<PendingLogin> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .with_context(|| format!("cannot listen on port {port} for the sign-in redirect"))?;
        let redirect_uri = format!("http://localhost:{}/callback", listener.local_addr()?.port());
        let verifier = Secret::new(random_token());
        let state = random_token();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose().as_bytes()));
        let url = Url::parse_with_params(
            &format!("{}/authorize", self.base),
            [
                ("client_id", self.client_id.as_str()),
                ("redirect_uri", &redirect_uri),
                ("scope", "openid profile"),
                ("response_type", "code"),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("state", &state),
            ],
        )?;
        Ok(PendingLogin { url, listener, redirect_uri, verifier, state })
    }

    pub async fn finish(&self, login: PendingLogin) -> Result<SignIn> {
        let code = tokio::time::timeout(BROWSER_TIMEOUT, wait_for_code(&login.listener, &login.state))
            .await
            .context("sign-in was not completed within 5 minutes")??;
        let tokens = self
            .token(&[
                ("grant_type", "authorization_code"),
                ("code", code.expose()),
                ("client_id", &self.client_id),
                ("code_verifier", login.verifier.expose()),
                ("redirect_uri", &login.redirect_uri),
            ])
            .await?;
        Ok(self.identify(tokens).await?)
    }

    /// Checks that a stored sign-in still works. Refresh tokens are single
    /// use, so the caller must store the returned value.
    pub async fn refresh(&self, old: &SignIn) -> Result<SignIn, SignInError> {
        let tokens = self
            .token(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", old.refresh_token.expose()),
                ("client_id", &self.client_id),
            ])
            .await?;
        self.identify(tokens).await
    }

    pub async fn revoke(&self, sign_in: &SignIn) -> Result<(), ApiError> {
        let request = self
            .http
            .client()
            .post(format!("{}/token/revoke", self.base))
            .form(&[("token", sign_in.refresh_token.expose()), ("client_id", &self.client_id)]);
        self.http.send(request, false).await.map(drop)
    }

    async fn token(&self, form: &[(&str, &str)]) -> Result<Tokens, SignInError> {
        let request = self.http.client().post(format!("{}/token", self.base)).form(form);
        // Not idempotent: a code or refresh token can be redeemed only once.
        match self.http.send(request, false).await {
            Ok(response) => {
                let body = response.bytes().await.map_err(ApiError::from)?;
                // Do not include serde's message: it could quote the token.
                serde_json::from_slice(&body)
                    .map_err(|_| ApiError::Format("bad token response".into()).into())
            }
            Err(ApiError::Status { status, message })
                if status == StatusCode::BAD_REQUEST && message.to_lowercase().contains("grant") =>
            {
                Err(SignInError::Expired)
            }
            Err(ApiError::Unauthorized) => Err(SignInError::Expired),
            Err(error) => Err(error.into()),
        }
    }

    async fn identify(&self, tokens: Tokens) -> Result<SignIn, SignInError> {
        let request = self
            .http
            .client()
            .get(format!("{}/userinfo", self.base))
            .bearer_auth(tokens.access_token.expose());
        let info: UserInfo = self.http.json(request).await?;
        Ok(SignIn {
            refresh_token: tokens.refresh_token.clone(),
            username: crate::clean(info.preferred_username.as_deref().unwrap_or(&info.sub)),
            user_id: info.sub,
        })
    }
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<Secret> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        // Browsers also open idle connections and ask for icons; skip those.
        let target = tokio::time::timeout(Duration::from_secs(5), request_target(&mut stream)).await;
        let Ok(Some(target)) = target else { continue };
        let outcome = parse_callback(&target, state);
        let text = match &outcome {
            None => "Not found.",
            Some(Ok(_)) => "Signed in. You can close this page and return to RCC.",
            Some(Err(_)) => "Sign-in failed. Return to RCC for details.",
        };
        let status = if outcome.is_none() { "404 Not Found" } else { "200 OK" };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
        let _ = stream.shutdown().await;
        if let Some(result) = outcome {
            return result;
        }
    }
}

async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut buffer = [0; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buffer).await.ok()?;
        if n == 0 || data.len() > 16 * 1024 {
            return None;
        }
        data.extend_from_slice(&buffer[..n]);
    }
    let line = String::from_utf8_lossy(&data);
    line.strip_prefix("GET ")?.split(' ').next().map(str::to_owned)
}

/// `None` means the request was not the sign-in redirect.
fn parse_callback(target: &str, state: &str) -> Option<Result<Secret>> {
    let url = Url::parse("http://localhost").ok()?.join(target).ok()?;
    if url.path() != "/callback" {
        return None;
    }
    let get = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    // Ignore forged redirects rather than letting them abort the real one.
    if get("state").as_deref() != Some(state) {
        return None;
    }
    Some(match (get("code"), get("error")) {
        (Some(code), None) => Ok(Secret::new(code)),
        (_, Some(error)) => (|| bail!("Roblox reported: {}", crate::clean(&error)))(),
        _ => (|| bail!("the redirect carried no authorization code"))(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_requires_matching_state() {
        let parse = |t| parse_callback(t, "S");
        assert_eq!(parse("/callback?code=C&state=S").unwrap().unwrap().expose(), "C");
        assert!(parse("/callback?code=C&state=X").is_none());
        assert!(parse("/callback?code=C").is_none());
        assert!(parse("/favicon.ico").is_none());
        let error = parse("/callback?error=access_denied&state=S").unwrap().unwrap_err();
        assert!(error.to_string().contains("access_denied"));
    }
}

//! `config.yaml`. Contains settings only; credentials live in the vault.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub general: General,
    pub performance: Performance,
    pub network: Network,
    pub oauth: OAuth,
    pub accounts: Vec<Account>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub log_level: LogLevel,
    pub log_file: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Performance {
    /// Above this, RCC warns and refuses to open further sessions.
    pub max_memory_mb: u64,
    pub max_sessions: usize,
    /// Seconds between state reads for a connected session.
    pub poll_interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Network {
    pub connection_timeout: u64,
    pub automatic_reconnect: bool,
    pub reconnect_attempts: u32,
    pub endpoints: Endpoints,
}

/// Service base URLs. Only tests should need to change these.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Endpoints {
    pub apis: String,
    pub games: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OAuth {
    /// Client ID of an OAuth app you registered at create.roblox.com.
    pub client_id: Option<String>,
    /// The app must have `http://localhost:<port>/callback` as a redirect URL.
    pub redirect_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    /// Place to connect to at startup.
    #[serde(default)]
    pub auto_connect: Option<u64>,
    /// Overrides `network.automatic_reconnect` for this account.
    #[serde(default)]
    pub automatic_reconnect: Option<bool>,
}

impl Default for General {
    fn default() -> Self {
        Self { log_level: LogLevel::Info, log_file: None }
    }
}
impl Default for Performance {
    fn default() -> Self {
        Self { max_memory_mb: 256, max_sessions: 10, poll_interval: 3 }
    }
}
impl Default for Network {
    fn default() -> Self {
        Self {
            connection_timeout: 30,
            automatic_reconnect: true,
            reconnect_attempts: 5,
            endpoints: Endpoints::default(),
        }
    }
}
impl Default for Endpoints {
    fn default() -> Self {
        Self { apis: "https://apis.roblox.com".into(), games: "https://games.roblox.com".into() }
    }
}
impl Default for OAuth {
    fn default() -> Self {
        Self { client_id: None, redirect_port: 8765 }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid configuration in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Option<Self> = serde_yaml_ng::from_str(text)?;
        let mut config = config.unwrap_or_default();
        for url in [&mut config.network.endpoints.apis, &mut config.network.endpoints.games] {
            url.truncate(url.trim_end_matches('/').len());
        }
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.performance.poll_interval >= 1, "performance.poll_interval must be at least 1");
        ensure!(self.performance.max_sessions >= 1, "performance.max_sessions must be at least 1");
        ensure!(self.network.connection_timeout >= 1, "network.connection_timeout must be at least 1");
        let mut seen = HashSet::new();
        for account in &self.accounts {
            check_account_name(&account.name)?;
            ensure!(seen.insert(&account.name), "account {:?} is listed twice", account.name);
        }
        // API keys are sent to these hosts, so never allow plain HTTP off this machine.
        for raw in [&self.network.endpoints.apis, &self.network.endpoints.games] {
            let url = Url::parse(raw).with_context(|| format!("bad endpoint {raw:?}"))?;
            let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if url.scheme() != "https" && !(url.scheme() == "http" && local) {
                bail!("endpoint {raw:?} must use https");
            }
        }
        Ok(())
    }
}

pub fn check_account_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    ensure!(ok, "account name {name:?} must be 1-32 letters, digits, '_' or '-'");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_config_parses() {
        let config = Config::parse(include_str!("../config.yaml")).unwrap();
        assert_eq!(config.network.reconnect_attempts, 5);
        assert_eq!(config.accounts[0].name, "Main");
    }

    #[test]
    fn empty_file_gives_defaults() {
        let config = Config::parse("").unwrap();
        assert_eq!(config.performance.max_memory_mb, 256);
        assert!(config.accounts.is_empty());
    }

    #[test]
    fn mistakes_are_rejected() {
        for bad in [
            "general: { log_levle: info }",
            "general: { log_level: loud }",
            "performance: { poll_interval: 0 }",
            "accounts: [{ name: A }, { name: A }]",
            "accounts: [{ name: 'a b' }]",
            "accounts: [{ name: A, cookie: secret }]",
            "network: { endpoints: { apis: 'http://example.com' } }",
        ] {
            assert!(Config::parse(bad).is_err(), "accepted: {bad}");
        }
    }
}

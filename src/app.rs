//! Ties the parts together: reads commands, runs them, prints results.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tracing::{error, info, warn};

use crate::auth::Secret;
use crate::auth::oauth::OAuthClient;
use crate::auth::vault::Vault;
use crate::clean;
use crate::commands::{COMMANDS, Command, Group, Hints, parse};
use crate::config::{Config, check_account_name};
use crate::diagnostics::Monitor;
use crate::discovery::{Discovery, ServerFilter};
use crate::http::{ApiError, Http};
use crate::opencloud::OpenCloud;
use crate::session::protocol::Action;
use crate::session::{Manager, State, Status, Target, Tuning};
use crate::ui::{Input, Output, Ui};

const RULE: &str = "================================================";
/// Points to a file holding the vault passphrase, for unattended use.
pub const PASSPHRASE_FILE: &str = "RCC_PASSPHRASE_FILE";

struct Listing {
    place: u64,
    filter: ServerFilter,
    next: Option<String>,
}

pub struct App {
    config: Config,
    http: Http,
    discovery: Discovery,
    manager: Manager,
    monitor: Monitor,
    vault_path: PathBuf,
    vault: Option<Vault>,
    active: String,
    listing: Option<Listing>,
    listed_servers: Vec<String>,
    over_memory: bool,
    output: Output,
    /// `None` when running as a service.
    ui: Option<Ui>,
}

impl App {
    pub fn new(config: Config, data_dir: PathBuf, output: Output, ui: Option<Ui>) -> Result<Self> {
        let http = Http::new(Duration::from_secs(config.network.connection_timeout))?;
        let endpoints = &config.network.endpoints;
        Ok(Self {
            discovery: Discovery::new(http.clone(), &endpoints.apis, &endpoints.games),
            manager: Manager::new(config.performance.max_sessions),
            monitor: Monitor::new()?,
            vault_path: data_dir.join("vault.json"),
            vault: None,
            active: config.accounts.first().map_or_else(|| "Main".into(), |a| a.name.clone()),
            listing: None,
            listed_servers: Vec::new(),
            over_memory: false,
            http,
            config,
            output,
            ui,
        })
    }

    pub async fn run(mut self) -> Result<()> {
        info!("RCC {} starting. Type /help for commands.", env!("CARGO_PKG_VERSION"));
        let mut memory_check = tokio::time::interval(Duration::from_secs(30));
        let mut shutdown = std::pin::pin!(shutdown_signal());
        tokio::select! {
            () = self.auto_connect() => {}
            () = &mut shutdown => return Ok(()),
        }
        loop {
            let prompt = self.prompt();
            self.update_hints();
            let input = {
                let read = async {
                    match &self.ui {
                        Some(ui) => ui.line(prompt).await,
                        None => std::future::pending().await,
                    }
                };
                let mut read = std::pin::pin!(read);
                loop {
                    tokio::select! {
                        input = &mut read => break input,
                        () = &mut shutdown => break Input::Closed,
                        _ = memory_check.tick() => {
                            check_memory(&mut self.monitor, self.config.performance.max_memory_mb, &mut self.over_memory);
                        }
                    }
                }
            };
            let line = match input {
                Input::Line(line) if line.trim().is_empty() => continue,
                Input::Line(line) => line,
                Input::Interrupted => {
                    self.output.line("Use /quit to exit.");
                    continue;
                }
                Input::Closed => break,
            };
            match parse(&line) {
                Err(message) => self.output.line(&message),
                Ok(Command::Quit) => break,
                Ok(command) => {
                    // Ctrl-C reaches the editor while it reads, and this signal otherwise.
                    let result = tokio::select! {
                        result = self.execute(command) => result,
                        () = &mut shutdown => break,
                    };
                    if let Err(e) = result {
                        error!("{e:#}");
                    }
                }
            }
        }
        self.manager.leave_all().await;
        info!("Goodbye.");
        Ok(())
    }

    fn prompt(&self) -> String {
        match self.manager.status(&self.active) {
            Some(status) if status.state.is_active() => {
                format!("{} [{}]> ", self.active, status.state.label())
            }
            _ => format!("{}> ", self.active),
        }
    }

    fn update_hints(&self) {
        let Some(ui) = &self.ui else { return };
        let snapshot = self.manager.status(&self.active).map(|s| s.snapshot).unwrap_or_default();
        *ui.hints.lock().unwrap_or_else(|e| e.into_inner()) = Hints {
            accounts: self.account_names(),
            servers: self.listed_servers.clone(),
            players: snapshot.players.iter().map(|p| clean(&p.name)).collect(),
            actions: snapshot.actions.iter().map(|a| clean(a)).collect(),
        };
    }

    async fn auto_connect(&mut self) {
        let wanted: Vec<_> =
            self.config.accounts.iter().filter_map(|a| Some((a.name.clone(), a.auto_connect?))).collect();
        for (account, place) in wanted {
            if let Err(e) = self.connect(&account, place, None).await {
                error!("[{account}] Automatic connection failed: {e:#}");
            }
        }
    }

    async fn execute(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Help => self.help(),
            Command::Search(text) => self.search(&text).await?,
            Command::Place(place) => self.place(place).await?,
            Command::Servers { place, filter } => {
                self.listing = Some(Listing { place, filter, next: None });
                self.list_servers().await?;
            }
            Command::More => match &self.listing {
                Some(Listing { next: Some(_), .. }) => self.list_servers().await?,
                _ => bail!("there is no further page; use /servers <place_id> first"),
            },
            Command::Connect(place) => {
                let account = self.active.clone();
                self.connect(&account, place, None).await?;
            }
            Command::Server { job, place } => {
                let place = place
                    .or(self.listing.as_ref().map(|l| l.place))
                    .context("say which place it belongs to: /server <job_id> <place_id>")?;
                let account = self.active.clone();
                self.connect(&account, place, Some(job)).await?;
            }
            Command::Leave => {
                let account = self.active.clone();
                self.manager.leave(&account).await?;
            }
            Command::Reconnect => self.reconnect().await?,
            Command::Status => self.status(),
            Command::Players => self.players()?,
            Command::Position => self.position()?,
            Command::Actions => self.actions()?,
            Command::Spawn => self.act(Action::Spawn)?,
            Command::Despawn => self.act(Action::Despawn)?,
            Command::Move { x, y, z } => self.act(Action::Move { x, y, z })?,
            Command::Jump => self.act(Action::Jump)?,
            Command::Chat(text) => self.act(Action::Say { text })?,
            Command::Whisper { to, text } => self.act(Action::Whisper { to, text })?,
            Command::Do { name, args } => self.act(Action::Do { name, args })?,
            Command::Accounts => self.accounts(),
            Command::Switch(name) => self.switch(&name)?,
            Command::Sessions => self.sessions(),
            Command::ApiKey(account) => self.store_key(account).await?,
            Command::Login(account) => self.login(account).await?,
            Command::Whoami => self.whoami().await?,
            Command::Logout(account) => self.logout(account).await?,
            Command::Performance => self.performance(),
            Command::Config => self.output.line(serde_yaml_ng::to_string(&self.config)?.trim_end()),
            Command::Quit => unreachable!("handled by the main loop"),
        }
        Ok(())
    }

    // ---- Discovery ----

    async fn search(&self, text: &str) -> Result<()> {
        let found = self.discovery.search(text).await?;
        if found.is_empty() {
            self.output.line("No experiences found.");
            return Ok(());
        }
        self.output.line(&format!("{:>16}  {:>8}  NAME", "PLACE ID", "PLAYING"));
        for e in found.iter().take(15) {
            self.output.line(&format!("{:>16}  {:>8}  {}", e.root_place_id, e.playing, clean(&e.name)));
        }
        Ok(())
    }

    async fn place(&self, place: u64) -> Result<()> {
        let universe = self.discovery.universe_of(place).await.map_err(|e| no_such_place(place, e))?;
        let e = self.discovery.experience(universe).await?;
        self.output.line(&format!("Experience:  {}", clean(&e.name)));
        self.output.line(&format!("Universe ID: {}", e.id));
        self.output.line(&format!("Root place:  {}", e.root_place_id));
        self.output.line(&format!("Playing:     {}", e.playing));
        if let Some(max) = e.max_players {
            self.output.line(&format!("Server size: {max}"));
        }
        Ok(())
    }

    async fn list_servers(&mut self) -> Result<()> {
        let listing = self.listing.as_mut().expect("set by the caller");
        let page = self
            .discovery
            .servers(listing.place, &listing.filter, listing.next.as_deref())
            .await
            .map_err(|e| no_such_place(listing.place, e))?;
        listing.next = page.next;
        self.listed_servers = page.servers.iter().map(|s| s.id.clone()).collect();
        if page.servers.is_empty() {
            self.output.line("No matching servers on this page.");
        } else {
            self.output.line(&format!("{:<36}  {:>9}  {:>4}  {:>5}", "SERVER ID", "PLAYERS", "FREE", "PING"));
        }
        for s in &page.servers {
            let players = format!("{}/{}", s.playing, s.max_players);
            let ping = s.ping.map_or("-".into(), |p| p.to_string());
            self.output.line(&format!("{:<36}  {players:>9}  {:>4}  {ping:>5}", clean(&s.id), s.free()));
        }
        if listing.next.is_some() {
            self.output.line("Use /more for the next page.");
        }
        Ok(())
    }

    // ---- Sessions ----

    async fn connect(&mut self, account: &str, place: u64, job: Option<String>) -> Result<()> {
        info!("[{account}] Retrieving experience information...");
        let universe = self.discovery.universe_of(place).await.map_err(|e| no_such_place(place, e))?;
        let experience = self.discovery.experience(universe).await?;
        let target = Target { place, universe, experience: clean(&experience.name), job };
        self.open(account, target).await
    }

    async fn open(&mut self, account: &str, target: Target) -> Result<()> {
        check_memory(&mut self.monitor, self.config.performance.max_memory_mb, &mut self.over_memory);
        if self.over_memory {
            bail!("memory use is above performance.max_memory_mb; not opening another session");
        }
        let key = match self.unlock_if_present().await? {
            Some(vault) => vault.get(account).api_key,
            None => None,
        };
        let Some(key) = key else {
            bail!(
                "account {account} has no API key. RCC cannot join arbitrary experiences as a player, because \
                 Roblox servers require the official client's anti-cheat response. It can connect to \
                 experiences you control: add a key with /apikey and install the companion script (README.md)"
            );
        };
        let own = self.config.accounts.iter().find(|a| a.name == account);
        let automatic =
            own.and_then(|a| a.automatic_reconnect).unwrap_or(self.config.network.automatic_reconnect);
        let cloud = OpenCloud::new(self.http.clone(), &self.config.network.endpoints.apis, key);
        self.manager.connect(account, cloud, target, Tuning::from_config(&self.config, automatic))?;
        Ok(())
    }

    async fn reconnect(&mut self) -> Result<()> {
        let account = self.active.clone();
        let previous = self.manager.status(&account).context("there is no previous connection")?;
        if previous.state.is_active() {
            self.manager.leave(&account).await?;
        }
        let target = Target { job: previous.job.or(previous.target.job), ..previous.target };
        self.open(&account, target).await
    }

    fn act(&self, action: Action) -> Result<()> {
        let label = action.label();
        self.manager.act(&self.active, action)?;
        self.output.line(&format!("Sending {label}; waiting for the server's answer."));
        Ok(())
    }

    fn connected(&self) -> Result<Status> {
        self.manager
            .status(&self.active)
            .filter(|s| s.state == State::Connected)
            .ok_or_else(|| anyhow!("not connected"))
    }

    fn status(&mut self) {
        let mut lines = vec![RULE.to_owned()];
        match self.manager.status(&self.active) {
            None => lines.extend(["Status: DISCONNECTED".into(), format!("Account: {}", self.active)]),
            Some(s) => {
                lines.push(match &s.state {
                    State::Reconnecting { attempt } => format!("Status: RECONNECTING (attempt {attempt})"),
                    State::Failed(reason) => format!("Status: FAILED ({reason})"),
                    state => format!("Status: {}", state.label()),
                });
                lines.push(format!("Account: {}", self.active));
                lines.push(format!("Experience: {}", s.target.experience));
                lines.push(format!("Place ID: {}", s.target.place));
                if s.state == State::Connected {
                    lines.push(format!("Server ID: {}", s.job.as_deref().unwrap_or("-")));
                    lines.push(format!("Players: {}/{}", s.snapshot.count, s.snapshot.max));
                    lines.push(format!(
                        "Avatar: {}",
                        if s.avatar.is_some() { "spawned (NPC)" } else { "none" }
                    ));
                    lines.push(format!("Connected for: {}s", s.since.map_or(0, |t| t.elapsed().as_secs())));
                }
            }
        }
        lines.push(self.usage());
        lines.push(RULE.to_owned());
        self.output.line(&lines.join("\n"));
    }

    fn players(&self) -> Result<()> {
        let snapshot = self.connected()?.snapshot;
        self.output.line(&format!("Players: {}/{}", snapshot.count, snapshot.max));
        for p in &snapshot.players {
            let place = p.pos.map_or("not spawned".into(), format_position);
            let health = p.hp.map_or(String::new(), |hp| format!("  health {hp:.0}"));
            self.output.line(&format!("  {:<20} {:>12}  {place}{health}", clean(&p.name), p.id));
        }
        let hidden = snapshot.count.saturating_sub(snapshot.players.len() as u64);
        if hidden > 0 {
            self.output.line(&format!("  ({hidden} not listed)"));
        }
        Ok(())
    }

    fn position(&self) -> Result<()> {
        let avatar = self.connected()?.avatar.context("you have no avatar; use /spawn")?;
        self.output.line(&format!("Position: {}", format_position(avatar.pos)));
        self.output.line(&format!("Health:   {:.0}/{:.0}", avatar.hp, avatar.maxhp));
        self.output.line(&format!("State:    {}", clean(&avatar.state)));
        Ok(())
    }

    fn actions(&self) -> Result<()> {
        let actions = self.connected()?.snapshot.actions;
        if actions.is_empty() {
            self.output.line("This experience offers no actions.");
        }
        for name in actions {
            self.output.line(&format!("  /do {}", clean(&name)));
        }
        Ok(())
    }

    fn sessions(&self) {
        let mut any = false;
        for (name, s) in self.manager.all() {
            any = true;
            let server = s.job.as_deref().filter(|_| s.state == State::Connected).unwrap_or("-");
            self.output.line(&format!(
                "  {name:<16} {:<13} {:<36} {}",
                s.state.label(),
                server,
                s.target.experience
            ));
        }
        if !any {
            self.output.line("No sessions.");
        }
    }

    // ---- Accounts ----

    fn account_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.config.accounts.iter().map(|a| a.name.clone()).collect();
        let stored = self.vault.iter().flat_map(Vault::names);
        for name in stored.chain([self.active.as_str()]) {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_owned());
            }
        }
        names
    }

    fn accounts(&self) {
        for name in self.account_names() {
            let mark = if name == self.active { '*' } else { ' ' };
            let detail = match &self.vault {
                None if Vault::exists(&self.vault_path) => "credentials locked".into(),
                None => "no credentials".into(),
                Some(vault) => {
                    let c = vault.get(&name);
                    let key = if c.api_key.is_some() { "API key stored" } else { "no API key" };
                    let user =
                        c.sign_in.map_or("not signed in".into(), |s| format!("signed in as {}", s.username));
                    format!("{key}, {user}")
                }
            };
            self.output.line(&format!("{mark} {name:<16} {detail}"));
        }
    }

    fn switch(&mut self, name: &str) -> Result<()> {
        let names = self.account_names();
        let name =
            names.iter().find(|n| n.eq_ignore_ascii_case(name)).context("no such account; see /accounts")?;
        self.active = name.clone();
        self.output.line(&format!("Active account: {name}"));
        Ok(())
    }

    fn pick_account(&self, name: Option<String>) -> Result<String> {
        let name = name.unwrap_or_else(|| self.active.clone());
        check_account_name(&name)?;
        Ok(name)
    }

    async fn store_key(&mut self, account: Option<String>) -> Result<()> {
        let account = self.pick_account(account)?;
        self.unlock().await?;
        let ui = self.ui.as_ref().context("a terminal is needed")?;
        let Some(key) = ui.secret("Open Cloud API key (hidden): ").await else {
            bail!("nothing was entered");
        };
        self.unlock().await?.update(&account, |c| c.api_key = Some(key))?;
        info!("API key stored for {account}. It will be checked when you connect.");
        Ok(())
    }

    fn oauth(&self) -> Result<OAuthClient> {
        let id = self.config.oauth.client_id.clone().context(
            "sign-in needs an OAuth app: register one at https://create.roblox.com/dashboard/credentials \
             and set oauth.client_id (see README.md)",
        )?;
        Ok(OAuthClient::new(self.http.clone(), &self.config.network.endpoints.apis, id))
    }

    async fn login(&mut self, account: Option<String>) -> Result<()> {
        let account = self.pick_account(account)?;
        let oauth = self.oauth()?;
        self.unlock().await?;
        let pending = oauth.begin(self.config.oauth.redirect_port).await?;
        self.output.line("Open this address in a browser and sign in (Ctrl-C to cancel):");
        self.output.line(pending.url.as_str());
        let sign_in = tokio::select! {
            result = oauth.finish(pending) => result?,
            _ = tokio::signal::ctrl_c() => bail!("sign-in cancelled"),
        };
        info!("Authentication successful: {} is signed in as {}.", account, sign_in.username);
        self.unlock().await?.update(&account, |c| c.sign_in = Some(sign_in))
    }

    async fn whoami(&mut self) -> Result<()> {
        let account = self.active.clone();
        let Some(old) = self.unlock().await?.get(&account).sign_in else {
            bail!("{account} is not signed in; use /login");
        };
        let sign_in = self.oauth()?.refresh(&old).await?;
        self.output
            .line(&format!("{account}: signed in as {} (user ID {})", sign_in.username, sign_in.user_id));
        self.unlock().await?.update(&account, |c| c.sign_in = Some(sign_in))
    }

    async fn logout(&mut self, account: Option<String>) -> Result<()> {
        let account = self.pick_account(account)?;
        let stored = self.unlock().await?.get(&account);
        if let (Some(sign_in), Ok(oauth)) = (&stored.sign_in, self.oauth())
            && let Err(e) = oauth.revoke(sign_in).await
        {
            warn!("Roblox did not confirm the sign-out: {e}. The local copy is deleted anyway.");
        }
        if !self.unlock().await?.remove(&account)? {
            bail!("{account} has no stored credentials");
        }
        info!("Deleted the credentials of {account}. Revoke an API key in the Creator Dashboard.");
        Ok(())
    }

    /// Opens the vault, creating it on first use.
    async fn unlock(&mut self) -> Result<&mut Vault> {
        if self.vault.is_none() {
            let exists = Vault::exists(&self.vault_path);
            if !exists {
                self.output.line("Choose a passphrase for the credential vault. It cannot be recovered.");
            }
            let passphrase = self.passphrase().await?;
            let vault = if exists {
                Vault::open(&self.vault_path, &passphrase)?
            } else {
                if self.ui.is_some() && std::env::var_os(PASSPHRASE_FILE).is_none() {
                    let again = self.ask_passphrase("Repeat the passphrase: ").await?;
                    if again != passphrase {
                        bail!("the passphrases differ");
                    }
                }
                Vault::create(&self.vault_path, &passphrase)?
            };
            self.vault = Some(vault);
        }
        Ok(self.vault.as_mut().expect("just set"))
    }

    async fn unlock_if_present(&mut self) -> Result<Option<&mut Vault>> {
        if self.vault.is_none() && !Vault::exists(&self.vault_path) {
            return Ok(None);
        }
        self.unlock().await.map(Some)
    }

    async fn passphrase(&self) -> Result<Secret> {
        match std::env::var_os(PASSPHRASE_FILE) {
            Some(path) => {
                let text = zeroize::Zeroizing::new(
                    std::fs::read_to_string(&path)
                        .with_context(|| format!("cannot read {PASSPHRASE_FILE}"))?,
                );
                Ok(Secret::new(text.trim_end_matches(['\r', '\n'])))
            }
            None => self.ask_passphrase("Vault passphrase (hidden): ").await,
        }
    }

    async fn ask_passphrase(&self, prompt: &str) -> Result<Secret> {
        let ui =
            self.ui.as_ref().with_context(|| format!("set {PASSPHRASE_FILE} to run without a terminal"))?;
        ui.secret(prompt).await.context("nothing was entered")
    }

    // ---- System ----

    fn help(&self) {
        let mut text = String::from(RULE);
        for group in Group::ALL {
            text += &format!("\n{}\n", group.title());
            for s in COMMANDS.iter().filter(|s| s.group == group) {
                let usage = format!("/{} {}", s.name, s.usage);
                let aliases = if s.aliases.is_empty() {
                    String::new()
                } else {
                    format!(" (also /{})", s.aliases.join(", /"))
                };
                text += &format!("  {:<30} {}{aliases}\n", usage.trim_end(), s.help);
            }
        }
        self.output.line(&(text + RULE));
    }

    fn usage(&mut self) -> String {
        match self.monitor.measure() {
            Some(u) => {
                format!("CPU: {:.2}% (average)\nRAM: {:.1} MB\nGPU: not used", u.cpu_average, u.memory_mb)
            }
            None => "CPU, RAM: could not be measured".into(),
        }
    }

    fn performance(&mut self) {
        let active = self.manager.all().filter(|(_, s)| s.state.is_active()).count();
        let limits = &self.config.performance;
        let text =
            format!("Sessions: {active}/{}\nMemory limit: {} MB", limits.max_sessions, limits.max_memory_mb);
        let usage = self.usage();
        self.output.line(&format!("{usage}\n{text}"));
    }
}

fn check_memory(monitor: &mut Monitor, limit: u64, over: &mut bool) {
    let Some(usage) = monitor.measure() else { return };
    let now_over = usage.memory_mb > limit as f64;
    if now_over && !*over {
        warn!(
            "Memory use is {:.0} MB, above the limit of {limit} MB. No new sessions will be opened.",
            usage.memory_mb
        );
    }
    *over = now_over;
}

fn no_such_place(place: u64, error: ApiError) -> anyhow::Error {
    match error {
        ApiError::NotFound => anyhow!("place {place} does not exist"),
        other => other.into(),
    }
}

fn format_position([x, y, z]: [f64; 3]) -> String {
    format!("({x:.1}, {y:.1}, {z:.1})")
}

/// Resolves on SIGTERM, or Ctrl-Break and window close on Windows.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match (signal(SignalKind::terminate()), signal(SignalKind::hangup())) {
            (Ok(mut term), Ok(mut hup)) => tokio::select! { _ = term.recv() => {}, _ = hup.recv() => {} },
            _ => std::future::pending().await,
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_close};
        match (ctrl_break(), ctrl_close()) {
            (Ok(mut a), Ok(mut b)) => tokio::select! { _ = a.recv() => {}, _ = b.recv() => {} },
            _ => std::future::pending().await,
        }
    }
}

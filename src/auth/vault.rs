//! Encrypted credential file: Argon2id key derivation, XChaCha20-Poly1305.
//!
//! One format on every platform. Headless Linux servers rarely have a desktop
//! keyring, and an untested fallback would be worse than a single tested path.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce, aead::Aead};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::Secret;

const VERSION: u32 = 1;
const MIN_PASSPHRASE: usize = 8;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<Secret>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<SignIn>,
}

/// Result of an OAuth sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignIn {
    pub refresh_token: Secret,
    pub user_id: String,
    pub username: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    memory_kib: u32,
    iterations: u32,
    salt: String,
    nonce: String,
    data: String,
}

pub struct Vault {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    salt: [u8; 16],
    params: Params,
    accounts: BTreeMap<String, Credentials>,
}

impl Vault {
    pub fn exists(path: &Path) -> bool {
        path.exists()
    }

    pub fn create(path: &Path, passphrase: &Secret) -> Result<Self> {
        ensure!(!path.exists(), "a vault already exists at {}", path.display());
        ensure!(
            passphrase.expose().chars().count() >= MIN_PASSPHRASE,
            "the passphrase must have at least {MIN_PASSPHRASE} characters"
        );
        let mut salt = [0; 16];
        rand::fill(&mut salt);
        let params = Params::default();
        let key = derive(passphrase, &salt, params.clone())?;
        let vault = Self { path: path.to_owned(), key, salt, params, accounts: BTreeMap::new() };
        vault.save()?;
        Ok(vault)
    }

    pub fn open(path: &Path, passphrase: &Secret) -> Result<Self> {
        let text = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        let file: File = serde_json::from_slice(&text).context("the vault file is damaged")?;
        ensure!(file.version == VERSION, "unsupported vault version {}", file.version);
        // A tampered header must not be able to demand gigabytes of memory.
        ensure!(file.memory_kib <= 1 << 20 && file.iterations <= 64, "the vault file is damaged");
        let salt: [u8; 16] = decode(&file.salt)?;
        let nonce: [u8; 24] = decode(&file.nonce)?;
        let params = Params::new(file.memory_kib, file.iterations, 1, None).map_err(|e| anyhow!("{e}"))?;
        let key = derive(passphrase, &salt, params.clone())?;
        let data = B64.decode(&file.data).context("the vault file is damaged")?;
        let Ok(plain) = cipher(&key).decrypt(&XNonce::from(nonce), data.as_slice()) else {
            bail!("wrong passphrase, or the vault file is damaged");
        };
        let accounts = serde_json::from_slice(&Zeroizing::new(plain)).context("the vault file is damaged")?;
        Ok(Self { path: path.to_owned(), key, salt, params, accounts })
    }

    pub fn get(&self, account: &str) -> Credentials {
        self.accounts.get(account).cloned().unwrap_or_default()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.accounts.keys().map(String::as_str)
    }

    pub fn update(&mut self, account: &str, change: impl FnOnce(&mut Credentials)) -> Result<()> {
        change(self.accounts.entry(account.to_owned()).or_default());
        self.save()
    }

    pub fn remove(&mut self, account: &str) -> Result<bool> {
        let existed = self.accounts.remove(account).is_some();
        if existed {
            self.save()?;
        }
        Ok(existed)
    }

    fn save(&self) -> Result<()> {
        let plain = Zeroizing::new(serde_json::to_vec(&self.accounts)?);
        let mut nonce = [0; 24];
        rand::fill(&mut nonce);
        let data = cipher(&self.key)
            .encrypt(&XNonce::from(nonce), plain.as_slice())
            .map_err(|_| anyhow!("encryption failed"))?;
        let file = File {
            version: VERSION,
            memory_kib: self.params.m_cost(),
            iterations: self.params.t_cost(),
            salt: B64.encode(self.salt),
            nonce: B64.encode(nonce),
            data: B64.encode(data),
        };
        write_private(&self.path, &serde_json::to_vec_pretty(&file)?)
            .with_context(|| format!("cannot write {}", self.path.display()))
    }
}

fn cipher(key: &[u8; 32]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(key.into())
}

fn derive(passphrase: &Secret, salt: &[u8], params: Params) -> Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.expose().as_bytes(), salt, key.as_mut_slice())
        .map_err(|e| anyhow!("key derivation failed: {e}"))?;
    Ok(key)
}

fn decode<const N: usize>(text: &str) -> Result<[u8; N]> {
    B64.decode(text).ok().and_then(|v| v.try_into().ok()).context("the vault file is damaged")
}

/// Replaces the file atomically; readable by the owner only.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass(text: &str) -> Secret {
        Secret::new(text)
    }

    #[test]
    fn round_trip_keeps_accounts_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/vault.json");
        let mut vault = Vault::create(&path, &pass("correct horse")).unwrap();
        vault.update("A", |c| c.api_key = Some(Secret::new("key-for-a"))).unwrap();
        vault.update("B", |c| c.api_key = Some(Secret::new("key-for-b"))).unwrap();

        let mut vault = Vault::open(&path, &pass("correct horse")).unwrap();
        assert_eq!(vault.get("A").api_key.unwrap().expose(), "key-for-a");
        assert_eq!(vault.get("B").api_key.unwrap().expose(), "key-for-b");
        assert!(vault.get("C").api_key.is_none());
        assert!(vault.remove("A").unwrap());
        let vault = Vault::open(&path, &pass("correct horse")).unwrap();
        assert_eq!(vault.names().collect::<Vec<_>>(), ["B"]);
    }

    #[test]
    fn nothing_readable_on_disk_or_in_debug() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        let mut vault = Vault::create(&path, &pass("correct horse")).unwrap();
        vault.update("Alice", |c| c.api_key = Some(Secret::new("SENTINEL"))).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("SENTINEL") && !text.contains("Alice"));
        assert!(!format!("{:?}", vault.get("Alice")).contains("SENTINEL"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn bad_input_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        assert!(Vault::create(&path, &pass("short")).is_err());
        Vault::create(&path, &pass("correct horse")).unwrap();
        assert!(Vault::create(&path, &pass("correct horse")).is_err(), "must not overwrite");
        assert!(Vault::open(&path, &pass("wrong horse")).is_err());
        std::fs::write(&path, "{}").unwrap();
        assert!(Vault::open(&path, &pass("correct horse")).is_err());
    }
}

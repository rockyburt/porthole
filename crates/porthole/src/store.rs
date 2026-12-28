//! Where the credentials live: the refresh token, the webhook id and the webhook secret.
//!
//! - **keyring**: the Secret Service (GNOME Keyring, KWallet) through oo7, one item labelled "Porthole
//!   (Home Assistant)". The desktops use this.
//! - **systemd-creds**: for a machine with no keyring, `~/.config/porthole/credentials.cred`, encrypted by
//!   `systemd-creds --user` (systemd 256 or newer) with a key only this user on this machine can use.
//!
//! Never a plain file. `secret_store` in `config.toml` picks one; `auto` (the default) takes the keyring when
//! it answers, else systemd-creds.

use anyhow::{Context, Result, bail};
use porthole_core::config::SecretStore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// What signing in leaves behind.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub refresh_token: String,
    pub webhook_id: String,
    pub webhook_secret: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

/// A store that's been chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    Keyring,
    SystemdCreds,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keyring => "keyring",
            Self::SystemdCreds => "systemd-creds",
        }
    }
}

const ATTRIBUTES: [(&str, &str); 2] = [
    ("application", porthole_core::APP_ID),
    ("kind", "home-assistant"),
];
const LABEL: &str = "Porthole (Home Assistant)";
const CRED_NAME: &str = "porthole";
/// How long the keyring may take to answer (it can be waiting for the person to unlock it).
const KEYRING_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Store {
    pub backend: Backend,
    cred_file: PathBuf,
}

impl Store {
    /// The store `choice` names; `auto` tries the keyring first.
    pub async fn choose(choice: SecretStore, config_dir: &Path) -> Result<Self> {
        let cred_file = config_dir.join("credentials.cred");
        // Checked before signing in: a store that fails only after HA registered the device leaves a device
        // in HA that nothing here can use.
        let backend = match choice {
            SecretStore::Keyring => {
                keyring()
                    .await
                    .context("secret_store is \"keyring\", but the keyring didn't answer")?;
                Backend::Keyring
            }
            SecretStore::SystemdCreds => {
                if !systemd_creds_usable().await {
                    bail!(
                        "secret_store is \"systemd-creds\", but `systemd-creds --user` isn't available (it needs systemd 256 or newer)"
                    );
                }
                Backend::SystemdCreds
            }
            SecretStore::Auto => match keyring().await {
                Ok(_) => Backend::Keyring,
                Err(keyring_error) => {
                    if systemd_creds_usable().await {
                        Backend::SystemdCreds
                    } else {
                        bail!(
                            "no place to keep the credentials: the keyring didn't answer ({keyring_error:#}) and \
                             `systemd-creds --user` isn't available (it needs systemd 256 or newer)"
                        );
                    }
                }
            },
        };
        Ok(Self { backend, cred_file })
    }

    /// The store a registration was saved in.
    pub fn open(backend: Backend, config_dir: &Path) -> Self {
        Self {
            backend,
            cred_file: config_dir.join("credentials.cred"),
        }
    }

    pub async fn save(&self, credentials: &Credentials) -> Result<()> {
        let json = serde_json::to_vec(credentials).context("can't encode the credentials")?;
        match self.backend {
            Backend::Keyring => {
                let keyring = keyring().await?;
                with_timeout(keyring.create_item(LABEL, &ATTRIBUTES, json, true)).await?;
            }
            Backend::SystemdCreds => {
                if let Some(dir) = self.cred_file.parent() {
                    tokio::fs::create_dir_all(dir)
                        .await
                        .with_context(|| format!("can't make {}", dir.display()))?;
                }
                let out = run_creds(
                    &["encrypt", "--user", &format!("--name={CRED_NAME}"), "-"],
                    Some(&self.cred_file),
                    Some(&json),
                )
                .await?;
                drop(out);
            }
        }
        Ok(())
    }

    /// The saved credentials, or `None` if there are none.
    pub async fn load(&self) -> Result<Option<Credentials>> {
        let bytes = match self.backend {
            Backend::Keyring => {
                let keyring = keyring().await?;
                let items = with_timeout(keyring.search_items(&ATTRIBUTES)).await?;
                let Some(item) = items.first() else {
                    return Ok(None);
                };
                with_timeout(item.secret()).await?.as_bytes().to_vec()
            }
            Backend::SystemdCreds => {
                if !self.cred_file.exists() {
                    return Ok(None);
                }
                let file = self.cred_file.display().to_string();
                run_creds(
                    &[
                        "decrypt",
                        "--user",
                        &format!("--name={CRED_NAME}"),
                        &file,
                        "-",
                    ],
                    None,
                    None,
                )
                .await?
            }
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .context("the stored credentials aren't Porthole's (sign in again with `porthole login --force`)")
    }

    pub async fn delete(&self) -> Result<()> {
        match self.backend {
            Backend::Keyring => {
                let keyring = keyring().await?;
                with_timeout(keyring.delete(&ATTRIBUTES)).await?;
            }
            Backend::SystemdCreds => match tokio::fs::remove_file(&self.cred_file).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("can't remove {}", self.cred_file.display()));
                }
            },
        }
        Ok(())
    }
}

async fn with_timeout<T>(f: impl Future<Output = oo7::Result<T>>) -> Result<T> {
    tokio::time::timeout(KEYRING_TIMEOUT, f)
        .await
        .context("the keyring didn't answer in time (is it locked?)")?
        .context("the keyring refused")
}

async fn keyring() -> Result<oo7::Keyring> {
    let keyring = tokio::time::timeout(Duration::from_secs(10), oo7::Keyring::new())
        .await
        .context("the Secret Service didn't answer")?
        .context("no Secret Service on the session bus")?;
    // Asks the person to unlock it if it's locked (GNOME unlocks it at login).
    with_timeout(keyring.unlock()).await?;
    Ok(keyring)
}

/// Whether `systemd-creds --user` works here: systemd 256 or newer, and a user manager to hold the key.
async fn systemd_creds_usable() -> bool {
    let Ok(out) = tokio::process::Command::new("systemd-creds")
        .arg("--version")
        .output()
        .await
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    out.status.success() && systemd_version(&text).is_some_and(|v| v >= 256)
}

/// The version from `systemd-creds --version`'s first line, "systemd 256 (256.5-2)".
pub fn systemd_version(text: &str) -> Option<u32> {
    text.lines().next()?.split_whitespace().nth(1)?.parse().ok()
}

/// Runs systemd-creds with `input` on stdin, writing to `out_file` (encrypt) or returning stdout (decrypt).
async fn run_creds(
    args: &[&str],
    out_file: Option<&Path>,
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let mut args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    if let Some(path) = out_file {
        args.push(path.display().to_string());
    }
    let mut child = tokio::process::Command::new("systemd-creds")
        .args(&args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("can't run systemd-creds")?;
    if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(data)
            .await
            .context("can't hand the credentials to systemd-creds")?;
    }
    let out = child
        .wait_with_output()
        .await
        .context("systemd-creds didn't finish")?;
    if !out.status.success() {
        bail!(
            "systemd-creds {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            systemd_version("systemd 256 (256.5-2ubuntu3)\n+PAM +AUDIT"),
            Some(256)
        );
        assert_eq!(systemd_version("systemd 255 (255.4-1ubuntu8)"), Some(255));
        assert_eq!(systemd_version(""), None);
    }

    #[test]
    fn debug_hides_everything() {
        let c = Credentials {
            refresh_token: "rt".into(),
            webhook_id: "wh".into(),
            webhook_secret: Some("sec".into()),
        };
        assert_eq!(format!("{c:?}"), "Credentials { .. }");
    }

    #[test]
    fn backend_names_round_trip() {
        for b in [Backend::Keyring, Backend::SystemdCreds] {
            let text = toml::to_string(&std::collections::BTreeMap::from([("store", b)])).unwrap();
            assert!(text.contains(b.name()), "{text}");
        }
    }
}

//! Home Assistant's addresses: `config.toml`'s, or, with none there, what signing in recorded.
//!
//! Porthole has no address of its own. `porthole login` asks for it once and saves it in `config.toml`
//! (`[server]`), where the agent and the other commands read it.

use crate::registration::Saved;
use anyhow::{Context, Result, bail};
use porthole_core::config::{self, Config, Server, tidy_url};
use porthole_core::paths::Paths;
use std::io::{BufRead, IsTerminal, Write};

/// `config.toml`; with no address there, the one this machine signed in at.
pub fn load(paths: &Paths) -> Result<Config> {
    let mut config = Config::load(&paths.config_file())?;
    // A registration that can't be read is reported by whatever needs it.
    if !config.server.is_set()
        && let Ok(Some(saved)) = Saved::load(&paths.config_dir)
    {
        config.server.internal_url = Some(saved.server);
    }
    Ok(config)
}

/// Makes `config.toml`'s addresses exactly `server`'s, leaving the rest of the file as it was. Returns
/// whether it had to write.
pub fn save(paths: &Paths, server: &Server) -> Result<bool> {
    let path = paths.config_file();
    let shown = path.display().to_string();
    let text = config::read_text(&path).with_context(|| format!("can't read {shown}"))?;
    if Config::parse(&text, &shown)?.server == *server {
        return Ok(false);
    }
    let out = config::set_server(&text, server).with_context(|| shown.clone())?;
    config::write_text(&path, &out).with_context(|| format!("can't write {shown}"))?;
    Ok(true)
}

/// Asks for the addresses in the terminal.
pub fn ask() -> Result<Server> {
    if !std::io::stdin().is_terminal() {
        bail!("which Home Assistant? `porthole login --server https://ha.example.com`");
    }
    ask_from(&mut std::io::stdin().lock(), &mut std::io::stdout())
}

fn ask_from(input: &mut impl BufRead, out: &mut impl Write) -> Result<Server> {
    let internal_url = question(
        input,
        out,
        "Home Assistant's address, such as http://homeassistant.local:8123: ",
        true,
    )?;
    let external_url = question(
        input,
        out,
        "Its address away from home, if that's a different one (Enter for none): ",
        false,
    )?;
    Ok(Server {
        internal_url,
        external_url,
    })
}

/// One answer, asked again until it's a URL (or empty, unless it's `required`).
fn question(
    input: &mut impl BufRead,
    out: &mut impl Write,
    text: &str,
    required: bool,
) -> Result<Option<String>> {
    loop {
        write!(out, "{text}")?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            bail!("no address given");
        }
        if line.trim().is_empty() && !required {
            return Ok(None);
        }
        if let Some(url) = tidy_url(&line) {
            return Ok(Some(url));
        }
        writeln!(out, "It must start with http:// or https://.")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Backend;

    struct Home(Paths);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("porthole-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut paths = Paths::from_env().unwrap();
            paths.config_dir = dir;
            Self(paths)
        }

        fn sign_in(&self, server: &str) {
            Saved {
                server: server.into(),
                client_id: "http://127.0.0.1:8768/".into(),
                device_name: "desk".into(),
                device_id: None,
                store: Backend::Keyring,
                ha_version: None,
                app_version: "0.11.0".into(),
            }
            .save(&self.0.config_dir)
            .unwrap();
        }

        fn write(&self, text: &str) {
            std::fs::write(self.0.config_file(), text).unwrap();
        }

        fn text(&self) -> String {
            std::fs::read_to_string(self.0.config_file()).unwrap_or_default()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.config_dir);
        }
    }

    fn urls(server: &Server) -> (Option<&str>, Option<&str>) {
        (
            server.internal_url.as_deref(),
            server.external_url.as_deref(),
        )
    }

    #[test]
    fn one_address_in_the_file_is_all() {
        let home = Home::new("addresses-one");
        home.write("[server]\nexternal_url = \"https://mine.example.com\"\n");
        home.sign_in("http://homeassistant.local:8123");
        let config = load(&home.0).unwrap();
        assert_eq!(
            urls(&config.server),
            (None, Some("https://mine.example.com"))
        );
        assert!(!save(&home.0, &config.server).unwrap());
    }

    #[test]
    fn none_in_the_file_uses_where_it_signed_in() {
        let home = Home::new("addresses-registered");
        home.sign_in("http://homeassistant.local:8123");
        assert_eq!(
            urls(&load(&home.0).unwrap().server),
            (Some("http://homeassistant.local:8123"), None)
        );
    }

    #[test]
    fn not_signed_in_has_none() {
        let home = Home::new("addresses-none");
        let config = load(&home.0).unwrap();
        assert!(!config.server.is_set());
        assert!(!save(&home.0, &config.server).unwrap());
        assert!(!home.0.config_file().exists(), "nothing to save, no file");
    }

    #[test]
    fn signing_in_to_another_replaces_them() {
        let home = Home::new("addresses-replace");
        home.write("[server]\ninternal_url = \"http://old\"\nexternal_url = \"https://old\"\n");
        let new = Server {
            internal_url: Some("https://new.example.com".into()),
            external_url: None,
        };
        assert!(save(&home.0, &new).unwrap());
        assert_eq!(Config::load(&home.0.config_file()).unwrap().server, new);
    }

    #[test]
    fn a_broken_file_is_not_overwritten() {
        let home = Home::new("addresses-broken");
        home.write("not = [toml");
        let server = Server {
            internal_url: Some("https://x".into()),
            external_url: None,
        };
        assert!(save(&home.0, &server).is_err());
        assert_eq!(home.text(), "not = [toml");
    }

    fn answer(text: &str) -> (Result<Server>, String) {
        let mut out = Vec::new();
        let server = ask_from(&mut text.as_bytes(), &mut out);
        (server, String::from_utf8(out).unwrap())
    }

    #[test]
    fn asks() {
        let (server, _) = answer("http://homeassistant.local:8123/\nhttps://ha.example.com\n");
        assert_eq!(
            urls(&server.unwrap()),
            (
                Some("http://homeassistant.local:8123"),
                Some("https://ha.example.com")
            )
        );
        let (server, out) = answer("\nha.example.com\nhttps://ha.example.com\n\n");
        assert_eq!(
            urls(&server.unwrap()),
            (Some("https://ha.example.com"), None)
        );
        assert_eq!(out.matches("It must start with").count(), 2, "{out}");
        assert!(answer("").0.is_err(), "end of input, not a loop");
    }
}

//! Where Porthole keeps its files, by the XDG base directory rules.
//!
//! - `$XDG_CONFIG_HOME/porthole/` (`~/.config/porthole/`): `config.toml`, the registration and,
//!   without a keyring, the encrypted credentials.
//! - `$XDG_STATE_HOME/porthole/` (`~/.local/state/porthole/`): what the updater installed, and its
//!   reports waiting to be sent.

use std::path::PathBuf;

/// Porthole's directories, worked out once from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    /// From the process environment.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(|name| std::env::var_os(name).map(PathBuf::from))
    }

    /// From any source of environment variables, for tests. `None` without `$HOME` and without the XDG
    /// variables that would make it unnecessary.
    pub fn from_vars(var: impl Fn(&str) -> Option<PathBuf>) -> Option<Self> {
        // An XDG variable counts only when it's an absolute path (the spec says relative ones are ignored).
        let xdg = |name: &str| var(name).filter(|p| p.is_absolute());
        let home = var("HOME").filter(|p| p.is_absolute());
        let config = xdg("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")))?;
        let state =
            xdg("XDG_STATE_HOME").or_else(|| home.as_ref().map(|h| h.join(".local/state")))?;
        Some(Self {
            config_dir: config.join("porthole"),
            state_dir: state.join("porthole"),
        })
    }

    /// `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// The release the updater last installed (`build-<commit>`), written by `porthole-update`.
    pub fn installed_file(&self) -> PathBuf {
        self.state_dir.join("installed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn paths(vars: &[(&str, &str)]) -> Option<Paths> {
        let vars: HashMap<String, PathBuf> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), PathBuf::from(v)))
            .collect();
        Paths::from_vars(|name| vars.get(name).cloned())
    }

    #[test]
    fn from_home() {
        let p = paths(&[("HOME", "/home/sam")]).unwrap();
        assert_eq!(p.config_dir, PathBuf::from("/home/sam/.config/porthole"));
        assert_eq!(
            p.state_dir,
            PathBuf::from("/home/sam/.local/state/porthole")
        );
        assert_eq!(
            p.config_file(),
            PathBuf::from("/home/sam/.config/porthole/config.toml")
        );
    }

    #[test]
    fn xdg_wins_over_home() {
        let p = paths(&[
            ("HOME", "/home/sam"),
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_STATE_HOME", "/st"),
        ])
        .unwrap();
        assert_eq!(p.config_dir, PathBuf::from("/cfg/porthole"));
        assert_eq!(p.state_dir, PathBuf::from("/st/porthole"));
    }

    #[test]
    fn relative_xdg_is_ignored() {
        let p = paths(&[("HOME", "/home/sam"), ("XDG_CONFIG_HOME", "cfg")]).unwrap();
        assert_eq!(p.config_dir, PathBuf::from("/home/sam/.config/porthole"));
    }

    #[test]
    fn nothing_to_go_on() {
        assert_eq!(paths(&[]), None);
        assert_eq!(paths(&[("XDG_CONFIG_HOME", "/cfg")]), None);
    }
}

//! "Open at login": an XDG autostart entry, `~/.config/autostart/com.burtsresidence.Porthole.desktop`, that
//! starts the window (the agent starts with its own systemd unit either way).

use std::path::{Path, PathBuf};

pub fn file(config_home: &Path) -> PathBuf {
    config_home.join("autostart/com.burtsresidence.Porthole.desktop")
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

pub fn entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Porthole\nComment=Home Assistant\nExec={}\nIcon=com.burtsresidence.Porthole\nX-GNOME-Autostart-enabled=true\n",
        exe.display()
    )
}

pub fn enabled(config_home: &Path) -> bool {
    file(config_home).is_file()
}

pub fn set(config_home: &Path, on: bool, exe: &Path) -> std::io::Result<()> {
    let path = file(config_home);
    if on {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, entry(exe))
    } else {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_and_off() {
        let dir = std::env::temp_dir().join(format!("porthole-autostart-{}", std::process::id()));
        let exe = Path::new("/home/sam/.local/bin/porthole-gtk");
        assert!(!enabled(&dir));
        set(&dir, true, exe).unwrap();
        assert!(enabled(&dir));
        let text = std::fs::read_to_string(file(&dir)).unwrap();
        assert!(
            text.contains("Exec=/home/sam/.local/bin/porthole-gtk\n"),
            "{text}"
        );
        set(&dir, false, exe).unwrap();
        set(&dir, false, exe).unwrap();
        assert!(!enabled(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

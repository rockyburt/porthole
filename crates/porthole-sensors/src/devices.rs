//! Camera and microphone in use, from files any user can read, with no PipeWire library:
//!
//! - **Camera:** a `/dev/video*` open in some process (`/proc/<pid>/fd` links). Only this user's processes
//!   can be seen, which is who'd be using it on a desktop.
//! - **Microphone:** an ALSA capture substream running (`/proc/asound/card*/pcm*c/sub*/status` says
//!   `state: RUNNING`). PipeWire opens the device only while something records, and closes it soon after.

use crate::{Provider, Reading, Reads, Spec, Value};
use std::path::{Path, PathBuf};

pub const CAMERA: Spec = Spec::binary("camera_in_use", "Camera in use", "mdi:webcam");
pub const MICROPHONE: Spec =
    Spec::binary("microphone_in_use", "Microphone in use", "mdi:microphone");

/// Whether any capture device exists, and whether one is running.
pub fn microphone(asound: &Path) -> Option<bool> {
    let mut any = false;
    for card in std::fs::read_dir(asound).ok()?.filter_map(Result::ok) {
        if !card.file_name().to_string_lossy().starts_with("card") {
            continue;
        }
        let Ok(pcms) = std::fs::read_dir(card.path()) else {
            continue;
        };
        for pcm in pcms.filter_map(Result::ok) {
            let name = pcm.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("pcm") && name.ends_with('c')) {
                continue;
            }
            any = true;
            let Ok(subs) = std::fs::read_dir(pcm.path()) else {
                continue;
            };
            for sub in subs.filter_map(Result::ok) {
                let status = std::fs::read_to_string(sub.path().join("status")).unwrap_or_default();
                if status.lines().any(|l| l.trim() == "state: RUNNING") {
                    return Some(true);
                }
            }
        }
    }
    any.then_some(false)
}

/// Whether any `/dev/video*` exists, and whether a process has one open.
pub fn camera(dev: &Path, proc: &Path) -> Option<bool> {
    let has_camera = std::fs::read_dir(dev)
        .ok()?
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with("video"));
    if !has_camera {
        return None;
    }
    let Ok(procs) = std::fs::read_dir(proc) else {
        return Some(false);
    };
    for p in procs.filter_map(Result::ok) {
        if !p
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        for fd in fds.filter_map(Result::ok) {
            if let Ok(target) = std::fs::read_link(fd.path())
                && target.to_string_lossy().starts_with("/dev/video")
            {
                return Some(true);
            }
        }
    }
    Some(false)
}

pub struct Devices {
    root: PathBuf,
}

impl Devices {
    pub fn new() -> Self {
        Self::at("/")
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Default for Devices {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for Devices {
    fn name(&self) -> &'static str {
        "devices"
    }

    fn read(&mut self) -> Reads<'_> {
        let mut out = Vec::new();
        if let Some(on) = camera(&self.root.join("dev"), &self.root.join("proc")) {
            out.push(Reading::new(CAMERA, Value::Bool(on)));
        }
        if let Some(on) = microphone(&self.root.join("proc/asound")) {
            out.push(Reading::new(MICROPHONE, Value::Bool(on)));
        }
        Box::pin(async move { out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_and_microphone() {
        let dir = std::env::temp_dir().join(format!("porthole-devices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mk = |p: &str| std::fs::create_dir_all(dir.join(p)).unwrap();
        let write = |p: &str, text: &str| {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), text).unwrap();
        };
        mk("dev");
        mk("proc/123/fd");
        // No camera, no capture device: neither sensor.
        assert_eq!(camera(&dir.join("dev"), &dir.join("proc")), None);
        assert_eq!(microphone(&dir.join("proc/asound")), None);

        write("dev/video0", "");
        std::os::unix::fs::symlink("/dev/null", dir.join("proc/123/fd/0")).unwrap();
        assert_eq!(camera(&dir.join("dev"), &dir.join("proc")), Some(false));
        std::os::unix::fs::symlink("/dev/video0", dir.join("proc/123/fd/7")).unwrap();
        assert_eq!(camera(&dir.join("dev"), &dir.join("proc")), Some(true));

        write("proc/asound/card0/pcm0p/sub0/status", "state: RUNNING\n");
        write("proc/asound/card0/pcm0c/sub0/status", "closed\n");
        assert_eq!(
            microphone(&dir.join("proc/asound")),
            Some(false),
            "playback doesn't count"
        );
        write(
            "proc/asound/card1/pcm0c/sub0/status",
            "state: RUNNING\nowner_pid   : 4242\n",
        );
        assert_eq!(microphone(&dir.join("proc/asound")), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

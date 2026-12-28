//! The machine itself, from `/proc`, `/etc/os-release` and the root filesystem: CPU use, load, memory, disk
//! free, last boot, kernel and distribution. On every Linux machine.

use crate::{BUSY, Provider, Reading, Reads, Spec, Value, time};
use std::path::PathBuf;

pub const CPU: Spec = Spec::sensor("cpu_usage", "CPU usage", "mdi:cpu-64-bit")
    .unit("%")
    .measurement()
    .every(BUSY);
pub const LOAD: Spec = Spec::sensor("load_1m", "Load (1 min)", "mdi:gauge")
    .measurement()
    .every(BUSY);
pub const MEMORY: Spec = Spec::sensor("memory_used", "Memory used", "mdi:memory")
    .unit("%")
    .measurement()
    .every(BUSY);
pub const DISK: Spec = Spec::sensor("disk_free", "Disk free", "mdi:harddisk")
    .class("data_size")
    .unit("GiB")
    .measurement()
    .every(BUSY);
pub const BOOT: Spec = Spec::sensor("last_boot", "Last boot", "mdi:restart")
    .class("timestamp")
    .diagnostic();
pub const KERNEL: Spec = Spec::sensor("kernel", "Kernel", "mdi:linux").diagnostic();
pub const DISTRO: Spec =
    Spec::sensor("distribution", "Distribution", "mdi:package-variant").diagnostic();

/// CPU time from `/proc/stat`'s first line: (busy, total) in jiffies.
pub fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|f| f.parse().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal (guest time is already in user and nice).
    let total: u64 = fields.iter().take(8).sum();
    let idle = fields[3] + fields.get(4).copied().unwrap_or(0);
    Some((total - idle, total))
}

/// The share of CPU time spent busy between two `cpu_times`, in percent.
pub fn cpu_percent(before: (u64, u64), after: (u64, u64)) -> Option<f64> {
    let total = after.1.checked_sub(before.1)?;
    let busy = after.0.checked_sub(before.0)?;
    (total > 0).then(|| busy as f64 * 100.0 / total as f64)
}

/// Boot time (seconds since the epoch) from `/proc/stat`'s `btime`.
pub fn boot_time(stat: &str) -> Option<i64> {
    stat.lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

/// Memory in use (total minus available), in percent, from `/proc/meminfo`.
pub fn memory_percent(meminfo: &str) -> Option<f64> {
    let field = |key: &str| -> Option<f64> {
        meminfo.lines().find_map(|l| {
            l.strip_prefix(key)?
                .strip_prefix(':')?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    };
    let total = field("MemTotal")?;
    let available = field("MemAvailable")?;
    (total > 0.0).then(|| (total - available) * 100.0 / total)
}

/// The 1-minute load average from `/proc/loadavg`.
pub fn load_1m(loadavg: &str) -> Option<f64> {
    loadavg.split_whitespace().next()?.parse().ok()
}

pub struct System {
    root: PathBuf,
    last_cpu: Option<(u64, u64)>,
}

impl System {
    pub fn new() -> Self {
        Self::at("/")
    }

    /// Reading `/proc` and `/etc` under `root` (tests).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            last_cpu: None,
        }
    }

    fn file(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(path.trim_start_matches('/'))).ok()
    }

    fn readings(&mut self) -> Vec<Reading> {
        let mut out = Vec::new();
        let stat = self.file("/proc/stat");
        if let Some(stat) = &stat {
            let now = cpu_times(stat);
            // The first read only sets the baseline: CPU use needs two.
            if let (Some(before), Some(after)) = (self.last_cpu, now)
                && let Some(p) = cpu_percent(before, after)
            {
                out.push(Reading::new(CPU, Value::rounded(p, 1)));
            }
            self.last_cpu = now;
            if let Some(boot) = boot_time(stat) {
                out.push(Reading::new(BOOT, Value::Text(time::iso8601(boot))));
            }
        }
        if let Some(load) = self.file("/proc/loadavg").as_deref().and_then(load_1m) {
            out.push(Reading::new(LOAD, Value::rounded(load, 2)));
        }
        if let Some(mem) = self
            .file("/proc/meminfo")
            .as_deref()
            .and_then(memory_percent)
        {
            out.push(Reading::new(MEMORY, Value::rounded(mem, 1)));
        }
        if let Ok(fs) = rustix::fs::statvfs(&self.root) {
            let free = fs.f_bavail as f64 * fs.f_frsize as f64 / f64::from(1u32 << 30);
            out.push(Reading::new(DISK, Value::rounded(free, 1)));
        }
        if let Some(kernel) = self.file("/proc/sys/kernel/osrelease") {
            out.push(Reading::new(KERNEL, Value::text(kernel.trim())));
        }
        let os_release = self
            .file("/etc/os-release")
            .or_else(|| self.file("/usr/lib/os-release"));
        if let Some(distro) = os_release.as_deref().and_then(pretty_name) {
            out.push(Reading::new(DISTRO, Value::Text(distro)));
        }
        out
    }
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

fn pretty_name(os_release: &str) -> Option<String> {
    os_release.lines().find_map(|l| {
        let v = l
            .strip_prefix("PRETTY_NAME=")?
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        (!v.is_empty()).then(|| v.to_owned())
    })
}

impl Provider for System {
    fn name(&self) -> &'static str {
        "system"
    }

    fn read(&mut self) -> Reads<'_> {
        let readings = self.readings();
        Box::pin(async move { readings })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT_1: &str = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3 4\nbtime 1794200000\n";
    const STAT_2: &str = "cpu  160 0 70 890 60 0 0 0 0 0\nbtime 1794200000\n";

    #[test]
    fn cpu() {
        assert_eq!(cpu_times(STAT_1), Some((150, 1000)));
        assert_eq!(cpu_times(STAT_2), Some((230, 1180)));
        // 80 busy of 180.
        assert_eq!(
            cpu_percent((150, 1000), (230, 1180)).map(|p| (p * 10.0).round()),
            Some(444.0)
        );
        assert_eq!(cpu_percent((150, 1000), (150, 1000)), None);
        assert_eq!(cpu_times("nothing"), None);
    }

    #[test]
    fn memory_load_boot() {
        let meminfo = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(memory_percent(meminfo), Some(75.0));
        assert_eq!(memory_percent("MemTotal: 0 kB\n"), None);
        assert_eq!(load_1m("0.52 0.40 0.31 1/900 1234\n"), Some(0.52));
        assert_eq!(boot_time(STAT_1), Some(1_794_200_000));
    }

    #[test]
    fn reads_a_fixture_root() {
        let dir = std::env::temp_dir().join(format!("porthole-system-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        write("proc/stat", STAT_1);
        write("proc/loadavg", "1.25 1 1 1/1 1\n");
        write("proc/meminfo", "MemTotal: 1000 kB\nMemAvailable: 250 kB\n");
        write("proc/sys/kernel/osrelease", "6.17.0-6-generic\n");
        write(
            "etc/os-release",
            "NAME=Ubuntu\nPRETTY_NAME=\"Ubuntu 26.04 LTS\"\n",
        );
        let mut system = System::at(&dir);
        let first = system.readings();
        let ids: Vec<&str> = first.iter().map(|r| r.spec.unique_id).collect();
        assert_eq!(
            ids,
            [
                "last_boot",
                "load_1m",
                "memory_used",
                "disk_free",
                "kernel",
                "distribution"
            ]
        );
        let get = |rs: &[Reading], id: &str| {
            rs.iter()
                .find(|r| r.spec.unique_id == id)
                .map(|r| r.state.clone())
        };
        assert_eq!(
            get(&first, "last_boot"),
            Some(Value::text("2026-11-09T04:53:20+00:00"))
        );
        assert_eq!(get(&first, "memory_used"), Some(Value::Float(75.0)));
        assert_eq!(
            get(&first, "distribution"),
            Some(Value::text("Ubuntu 26.04 LTS"))
        );

        write("proc/stat", STAT_2);
        let second = system.readings();
        assert_eq!(get(&second, "cpu_usage"), Some(Value::Float(44.4)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

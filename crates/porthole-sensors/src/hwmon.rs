//! The CPU's temperature and the fan, from `/sys/class/hwmon`. These replace the P1's old MQTT sensors.
//!
//! - CPU: Intel's `coretemp` "Package id 0", AMD's `k10temp` "Tctl" (else "Tdie"), else a ThinkPad's
//!   `thinkpad` "CPU", else the first temperature of `coretemp`/`k10temp`/`zenpower`/`cpu_thermal`.
//! - Fan: the fastest `fan*_input` of any chip (ThinkPads report theirs through `thinkpad`).

use crate::{BUSY, Provider, Reading, Reads, Spec, Value};
use std::path::{Path, PathBuf};

pub const CPU_TEMP: Spec = Spec::sensor("cpu_temperature", "CPU temperature", "mdi:thermometer")
    .class("temperature")
    .unit("°C")
    .measurement()
    .every(BUSY);
pub const FAN: Spec = Spec::sensor("fan_speed", "Fan speed", "mdi:fan")
    .unit("rpm")
    .measurement()
    .every(BUSY);

/// One hwmon chip: its name, its temperatures (label, °C) and its fans (rpm).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Chip {
    pub name: String,
    pub temps: Vec<(String, f64)>,
    pub fans: Vec<u32>,
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
}

/// Every chip under `dir` (`/sys/class/hwmon`).
pub fn chips(dir: &Path) -> Vec<Chip> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| {
            let name = read_trim(&p.join("name"))?;
            let mut chip = Chip {
                name,
                ..Chip::default()
            };
            let mut files: Vec<String> = std::fs::read_dir(&p)
                .ok()?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            files.sort();
            for f in &files {
                if let Some(n) = f
                    .strip_prefix("temp")
                    .and_then(|r| r.strip_suffix("_input"))
                {
                    let Some(milli) = read_trim(&p.join(f)).and_then(|v| v.parse::<f64>().ok())
                    else {
                        continue;
                    };
                    let label = read_trim(&p.join(format!("temp{n}_label"))).unwrap_or_default();
                    chip.temps.push((label, milli / 1000.0));
                } else if f.starts_with("fan")
                    && f.ends_with("_input")
                    && let Some(rpm) = read_trim(&p.join(f)).and_then(|v| v.parse().ok())
                {
                    chip.fans.push(rpm);
                }
            }
            Some(chip)
        })
        .collect()
}

/// The CPU's temperature, by the rules above.
pub fn cpu_temperature(chips: &[Chip]) -> Option<f64> {
    let labelled = |chip: &str, label: &str| {
        chips
            .iter()
            .filter(|c| c.name == chip)
            .flat_map(|c| &c.temps)
            .find(|(l, _)| l == label)
            .map(|(_, t)| *t)
    };
    labelled("coretemp", "Package id 0")
        .or_else(|| labelled("k10temp", "Tctl"))
        .or_else(|| labelled("k10temp", "Tdie"))
        .or_else(|| labelled("thinkpad", "CPU"))
        .or_else(|| {
            chips
                .iter()
                .filter(|c| {
                    matches!(
                        c.name.as_str(),
                        "coretemp" | "k10temp" | "zenpower" | "cpu_thermal"
                    )
                })
                .find_map(|c| c.temps.first().map(|(_, t)| *t))
        })
}

/// The fastest fan, if any chip has one.
pub fn fan_speed(chips: &[Chip]) -> Option<u32> {
    chips.iter().flat_map(|c| c.fans.iter().copied()).max()
}

pub struct Hwmon {
    dir: PathBuf,
}

impl Hwmon {
    pub fn new() -> Self {
        Self::at("/sys/class/hwmon")
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl Default for Hwmon {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for Hwmon {
    fn name(&self) -> &'static str {
        "hwmon"
    }

    fn read(&mut self) -> Reads<'_> {
        let chips = chips(&self.dir);
        let mut out = Vec::new();
        if let Some(t) = cpu_temperature(&chips) {
            out.push(Reading::new(CPU_TEMP, Value::rounded(t, 1)));
        }
        if let Some(rpm) = fan_speed(&chips) {
            out.push(Reading::new(FAN, Value::Int(i64::from(rpm))));
        }
        Box::pin(async move { out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(name: &str, temps: &[(&str, f64)], fans: &[u32]) -> Chip {
        Chip {
            name: name.into(),
            temps: temps.iter().map(|(l, t)| ((*l).into(), *t)).collect(),
            fans: fans.to_vec(),
        }
    }

    #[test]
    fn picks_the_cpu() {
        let p1 = [
            chip("acpitz", &[("", 45.0)], &[]),
            chip("thinkpad", &[("CPU", 52.0), ("GPU", 40.0)], &[2900]),
            chip("coretemp", &[("Core 0", 50.0), ("Package id 0", 55.5)], &[]),
        ];
        assert_eq!(cpu_temperature(&p1), Some(55.5));
        assert_eq!(fan_speed(&p1), Some(2900));
        let amd = [
            chip("k10temp", &[("Tccd1", 48.0), ("Tctl", 61.25)], &[]),
            chip("nct6798", &[], &[0, 1100, 850]),
        ];
        assert_eq!(cpu_temperature(&amd), Some(61.25));
        assert_eq!(fan_speed(&amd), Some(1100));
        assert_eq!(
            cpu_temperature(&[chip("thinkpad", &[("CPU", 49.0)], &[])]),
            Some(49.0)
        );
        assert_eq!(
            cpu_temperature(&[chip("zenpower", &[("Tdie", 40.0)], &[])]),
            Some(40.0)
        );
        assert_eq!(
            cpu_temperature(&[chip("nvme", &[("Composite", 38.0)], &[])]),
            None
        );
        assert_eq!(fan_speed(&[]), None);
    }

    #[test]
    fn reads_sysfs() {
        let dir = std::env::temp_dir().join(format!("porthole-hwmon-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        write("hwmon0/name", "coretemp\n");
        write("hwmon0/temp1_input", "55000\n");
        write("hwmon0/temp1_label", "Package id 0\n");
        write("hwmon0/temp2_input", "51000\n");
        write("hwmon0/temp2_label", "Core 0\n");
        write("hwmon1/name", "thinkpad\n");
        write("hwmon1/fan1_input", "2650\n");
        let found = chips(&dir);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].temps,
            vec![("Package id 0".into(), 55.0), ("Core 0".into(), 51.0)]
        );
        let readings = futures_lite_block(Hwmon::at(&dir).read());
        assert_eq!(readings[0].state, Value::Float(55.0));
        assert_eq!(readings[1].state, Value::Int(2650));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn futures_lite_block(f: Reads<'_>) -> Vec<Reading> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }
}

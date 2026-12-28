//! The tray's icon. GNOME's top bar and KDE's panel want a one-colour (symbolic) icon they can tint, and
//! the host has to be able to find it: an icon name only resolves where the host's icon theme already
//! knows the file, and GNOME Shell doesn't notice a `~/.local/share/icons/hicolor` made after it started
//! (it then shows its "loading" dots). So the agent carries the SVG, writes it under
//! `$XDG_RUNTIME_DIR/porthole/icons` and names that directory as the item's `IconThemePath`, and also
//! sends the same shapes drawn as `IconPixmap`s for hosts that can't load it.

use std::path::{Path, PathBuf};

pub const NAME: &str = "com.burtsresidence.Porthole-symbolic";
/// Where the icon couldn't be written: a stock one every theme has.
pub const FALLBACK: &str = "user-home-symbolic";
const SVG: &str = include_str!(
    "../../../../data/icons/hicolor/symbolic/apps/com.burtsresidence.Porthole-symbolic.svg"
);
/// The pixmaps' colour (Adwaita's symbolic grey, readable on dark and light panels), opaque ARGB.
const GREY: [u8; 3] = [0xbe, 0xbe, 0xbe];
const SIZES: [i32; 5] = [16, 22, 24, 32, 48];

/// One `IconPixmap`: width, height, ARGB32 in network byte order.
pub type Pixmap = (i32, i32, Vec<u8>);

#[derive(Debug, Clone, PartialEq)]
pub struct Icon {
    pub name: &'static str,
    pub theme_path: String,
    pub pixmaps: Vec<Pixmap>,
}

impl Icon {
    /// The icon written under `runtime` (`$XDG_RUNTIME_DIR`), or the stock one where that fails.
    pub fn install(runtime: Option<&Path>) -> Icon {
        let pixmaps = SIZES.iter().map(|&s| pixmap(s)).collect();
        match runtime.map(write) {
            Some(Ok(dir)) => Icon {
                name: NAME,
                theme_path: dir.to_string_lossy().into_owned(),
                pixmaps,
            },
            other => {
                if let Some(Err(e)) = other {
                    tracing::warn!("tray: can't write the icon: {e}");
                }
                Icon {
                    name: FALLBACK,
                    theme_path: String::new(),
                    pixmaps,
                }
            }
        }
    }
}

/// Writes the SVG both loose in the directory (found as an unthemed icon) and under hicolor.
fn write(runtime: &Path) -> std::io::Result<PathBuf> {
    let dir = runtime.join("porthole/icons");
    let themed = dir.join("hicolor/scalable/apps");
    std::fs::create_dir_all(&themed)?;
    for target in [
        dir.join(format!("{NAME}.svg")),
        themed.join(format!("{NAME}.svg")),
    ] {
        let tmp = target.with_extension("svg.new");
        std::fs::write(&tmp, SVG)?;
        std::fs::rename(&tmp, &target)?;
    }
    Ok(dir)
}

/// Whether a point, in the SVG's 16×16 units, is on the icon: the rim (radius 5.5 to 7.5) or the house
/// (roof from (8, 3.8) down to y 7.2 between x 4.4 and 11.6; walls x 5.5 to 10.5 down to y 11.5; the door
/// x 7.25 to 8.75 from y 9).
fn inside(x: f64, y: f64) -> bool {
    let r = (x - 8.0).hypot(y - 8.0);
    let rim = (5.5..=7.5).contains(&r);
    let roof = (3.8..=7.2).contains(&y) && (x - 8.0).abs() <= (y - 3.8) / 3.4 * 3.6;
    let walls = (5.5..=10.5).contains(&x) && (7.2..=11.5).contains(&y);
    let door = (7.25..=8.75).contains(&x) && y >= 9.0;
    rim || roof || (walls && !door)
}

/// The icon drawn at `size` pixels, 4×4 samples a pixel for its edges.
fn pixmap(size: i32) -> Pixmap {
    const N: i32 = 4;
    let scale = 16.0 / f64::from(size);
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let x = (f64::from(px) + (f64::from(sx) + 0.5) / f64::from(N)) * scale;
                    let y = (f64::from(py) + (f64::from(sy) + 0.5) / f64::from(N)) * scale;
                    hits += i32::from(inside(x, y));
                }
            }
            let alpha = (hits * 255 / (N * N)) as u8;
            data.push(alpha);
            data.extend_from_slice(&GREY);
        }
    }
    (size, size, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(p: &Pixmap, x: i32, y: i32) -> u8 {
        p.2[((y * p.0 + x) * 4) as usize]
    }

    #[test]
    fn pixmaps() {
        let icon = Icon::install(None);
        let sizes: Vec<_> = icon.pixmaps.iter().map(|p| (p.0, p.1, p.2.len())).collect();
        assert_eq!(
            sizes,
            [
                (16, 16, 1024),
                (22, 22, 1936),
                (24, 24, 2304),
                (32, 32, 4096),
                (48, 48, 9216)
            ]
        );
        let p = &icon.pixmaps[4]; // 48 px: 3 px a unit
        assert_eq!(alpha(p, 24, 3), 255, "the rim at the top");
        assert_eq!(alpha(p, 24, 1), 127, "its outer edge, half covered");
        assert_eq!(alpha(p, 24, 9), 0, "between the rim and the roof");
        assert_eq!(alpha(p, 24, 15), 255, "the roof");
        assert_eq!(alpha(p, 18, 27), 255, "a wall");
        assert_eq!(alpha(p, 24, 31), 0, "the door");
        assert_eq!(alpha(p, 0, 0), 0, "the corner");
        assert_eq!(
            &p.2[4 * (24 + 48)..][1..4],
            &GREY,
            "ARGB: colour after alpha"
        );
    }

    #[test]
    fn written_under_the_runtime_dir() {
        let runtime = std::env::temp_dir().join(format!("porthole-icon-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        let icon = Icon::install(Some(&runtime));
        assert_eq!(icon.name, NAME);
        let dir = runtime.join("porthole/icons");
        assert_eq!(icon.theme_path, dir.to_string_lossy());
        for file in [
            dir.join(format!("{NAME}.svg")),
            dir.join(format!("hicolor/scalable/apps/{NAME}.svg")),
        ] {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), SVG);
        }
        // Written again on the next start, over the old files.
        assert_eq!(Icon::install(Some(&runtime)).name, NAME);
        let _ = std::fs::remove_dir_all(&runtime);
    }

    #[test]
    fn stock_icon_without_a_runtime_dir() {
        let icon = Icon::install(None);
        assert_eq!((icon.name, icon.theme_path.as_str()), (FALLBACK, ""));
        let unwritable = Icon::install(Some(Path::new("/proc/porthole-nope")));
        assert_eq!(unwritable.name, FALLBACK);
    }

    #[test]
    fn svg_is_one_colour() {
        assert!(SVG.contains("viewBox=\"0 0 16 16\""));
        let fills: std::collections::BTreeSet<_> = SVG
            .match_indices("fill=\"")
            .map(|(i, _)| &SVG[i + 6..i + 13])
            .collect();
        assert_eq!(fills.into_iter().collect::<Vec<_>>(), ["#2e3436"]);
        assert!(!SVG.contains("stroke"));
    }
}

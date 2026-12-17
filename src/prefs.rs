//! Minimal persisted user preferences for MonVol (`key=value` text file, atomic write).

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub show_overlay_on_keys: bool,
    pub sync_all_monitors: bool,
    pub exclude_from_capture: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            show_overlay_on_keys: false,
            sync_all_monitors: true,
            exclude_from_capture: false,
        }
    }
}

impl Prefs {
    pub fn parse(content: &str) -> Self {
        let mut prefs = Self::default();
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            let parsed = match val.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            };
            let Some(flag) = parsed else { continue };
            match key.trim() {
                "show_overlay_on_keys" => prefs.show_overlay_on_keys = flag,
                "sync_all_monitors" => prefs.sync_all_monitors = flag,
                "exclude_from_capture" => prefs.exclude_from_capture = flag,
                _ => {}
            }
        }
        prefs
    }

    pub fn serialize(self) -> String {
        format!(
            "show_overlay_on_keys={}\nsync_all_monitors={}\nexclude_from_capture={}\n",
            self.show_overlay_on_keys, self.sync_all_monitors, self.exclude_from_capture
        )
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("conf.tmp");
        fs::write(&tmp, self.serialize())?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

pub fn default_prefs_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("dev.monvol.app")
            .join("prefs.conf"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_keys_and_ignores_corrupted_or_unknown_lines() {
        let input = "\
# comment
show_overlay_on_keys = true
sync_all_monitors=false
exclude_from_capture=maybe
unknown_key=true
malformed_line_without_equals
";
        let p = Prefs::parse(input);
        assert!(p.show_overlay_on_keys);
        assert!(!p.sync_all_monitors);
        // Invalid boolean value keeps default rather than corrupting state.
        assert!(!p.exclude_from_capture);
    }

    #[test]
    fn round_trips_prefs_atomically_on_disk() {
        let dir = std::env::temp_dir().join(format!("monvol-prefs-test-{}", std::process::id()));
        let path = dir.join("prefs.conf");
        let _ = fs::remove_dir_all(&dir);

        // Missing file yields defaults.
        assert_eq!(Prefs::load_from(&path), Prefs::default());

        let custom = Prefs {
            show_overlay_on_keys: true,
            sync_all_monitors: false,
            exclude_from_capture: true,
        };
        custom.save_to(&path).expect("save prefs");
        assert_eq!(Prefs::load_from(&path), custom);
        assert!(!path.with_extension("conf.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}

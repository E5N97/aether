//! Host settings changed from the tray menu, kept in `config.json` in the data directory
//! (`%ProgramData%\Aether` for the service and elevated hosts). `serve` reads it at every
//! session start, so a change applies to the next connection without restarting the host.

use serde::{Deserialize, Serialize};

/// Bitrates offered in the tray menu, Mbit/s.
pub const BITRATES: [u32; 5] = [40, 60, 80, 120, 150];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Video bitrate in Mbit/s; `None` = automatic (from resolution and refresh rate).
    pub bitrate_mbps: Option<u32>,
    /// Create a virtual display at the device's resolution when the device asks for one.
    pub virtual_display: bool,
    /// While a device is connected this PC's own speakers are silent: the sound plays there only.
    pub mute_speakers: bool,
    /// Lock Windows once a device has disconnected (service only: nothing else can unlock it remotely).
    pub lock_on_disconnect: bool,
    /// Paired devices may send files here and fetch what was copied.
    pub file_transfer: bool,
    /// Ask GitHub once a day for a newer version.
    pub check_updates: bool,
    /// The version the user was last told about.
    pub update_told: Option<String>,
    /// Where `aether-host service install` was run from (the user's copy), so turning the
    /// service off from the tray can start that copy again.
    pub installed_from: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { bitrate_mbps: None, virtual_display: true, mute_speakers: false, lock_on_disconnect: false, file_transfer: true, check_updates: true, update_told: None, installed_from: None }
    }
}

impl Config {
    /// The saved settings, or defaults.
    pub fn load() -> Config {
        for dir in crate::paths::data_dirs() {
            if let Ok(text) = std::fs::read_to_string(dir.join("config.json")) {
                match serde_json::from_str(&text) {
                    Ok(c) => return c,
                    Err(e) => eprintln!("config {}: {e}; using defaults", dir.display()),
                }
            }
        }
        Config::default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = crate::paths::config_file();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default())?;
        std::fs::rename(&tmp, &path)
    }

    /// Change and save in one go.
    pub fn update(f: impl FnOnce(&mut Config)) -> std::io::Result<Config> {
        let mut c = Config::load();
        f(&mut c);
        c.save()?;
        Ok(c)
    }
}

/// Automatic bitrate: ~0.12 bit per pixel per frame for HEVC/H.264 at low latency, clamped to
/// what the tray offers. 2752×2064 @ 120 Hz → 82 Mbit/s; 1080p60 → 40 Mbit/s; 4K60 → 60 Mbit/s.
pub fn auto_bitrate_mbps(width: u32, height: u32, fps: u32) -> u32 {
    let px_per_s = width as f64 * height as f64 * fps.max(30) as f64;
    ((px_per_s * 0.12 / 1e6).round() as u32).clamp(40, 150)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_bitrate() {
        assert_eq!(auto_bitrate_mbps(2752, 2064, 120), 82);
        assert_eq!(auto_bitrate_mbps(1920, 1080, 60), 40);
        assert_eq!(auto_bitrate_mbps(3840, 2160, 60), 60);
        assert_eq!(auto_bitrate_mbps(7680, 4320, 240), 150);
    }

    #[test]
    fn parse_partial() {
        let c: Config = serde_json::from_str(r#"{"bitrate_mbps":80}"#).unwrap();
        assert_eq!(c.bitrate_mbps, Some(80));
        assert!(c.virtual_display);
    }
}

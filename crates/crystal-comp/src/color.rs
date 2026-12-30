//! Turns Refract's display colour preferences into what the backend shows:
//! Night Light's white point on its schedule, the ICC profile's
//! calibration, HDR, and the colour filter.
//!
//! The schedule needs no polling: [`ColorController::deadline`] is the
//! wall-clock time of the next change, which the event loop sleeps
//! towards. Wall-clock time is used (not the monotonic clock) so a
//! deadline that passed while the machine was suspended is noticed at the
//! first wakeup after resume.

use crate::desktop::OutputColor;
use crystal_config::{Config, DisplayColor, NightLight};
use crystal_renderer::color::{
    ColorFilter, IccProfile, MAX_ICC_BYTES, parse_icc, white_balance, white_balance_lms,
};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The loaded ICC profile, kept while the path and file are unchanged.
struct LoadedProfile {
    path: PathBuf,
    modified: Option<SystemTime>,
    profile: Option<Arc<IccProfile>>,
}

#[derive(Default)]
pub struct ColorController {
    profile: Option<LoadedProfile>,
    deadline: Option<SystemTime>,
}

impl ColorController {
    /// The colour to show now, from `config` (`deterministic` sessions
    /// for tests and goldens always show the display's own colour).
    pub fn update(&mut self, config: &Config, deterministic: bool) -> OutputColor {
        self.deadline = None;
        if deterministic {
            return OutputColor::default();
        }
        let display = DisplayColor::from_config(config);
        let calibration = self
            .profile(display.icc_profile.as_deref())
            .and_then(|profile| profile.vcgt.clone())
            .map(Arc::new);
        let night = NightLight::from_config(config);
        let (gains, hdr_gains) = match crystal_sys::time::local_time() {
            Some(now) => {
                let state = night.evaluate(&now, crystal_config::utc_offset_minutes(&now));
                self.deadline = state
                    .next_change
                    .and_then(|wait| SystemTime::now().checked_add(wait));
                state.kelvin.map_or(([1.0; 3], [1.0; 3]), |kelvin| {
                    (white_balance(kelvin), white_balance_lms(kelvin))
                })
            }
            None => ([1.0; 3], [1.0; 3]),
        };
        OutputColor {
            gains,
            hdr_gains,
            calibration,
            hdr_sdr_white: display.any_hdr().then_some(display.sdr_white_nits),
            hdr_displays: crate::desktop::HdrDisplays {
                main: display.hdr,
                own: display.hdr_displays,
            },
            filter: match config.preference("color_filter", "Off") {
                "Greyscale" => ColorFilter::Greyscale,
                "Inverted" => ColorFilter::Inverted,
                "Greyscale inverted" => ColorFilter::InvertedGreyscale,
                "Red-weak (protanopia)" => ColorFilter::Protanopia,
                "Green-weak (deuteranopia)" => ColorFilter::Deuteranopia,
                "Blue-weak (tritanopia)" => ColorFilter::Tritanopia,
                _ => ColorFilter::Off,
            },
        }
    }

    /// The loaded profile's description and parsed contents.
    pub fn icc_profile(&self) -> Option<&Arc<IccProfile>> {
        self.profile.as_ref()?.profile.as_ref()
    }

    /// When Night Light's schedule next changes the output.
    pub fn deadline(&self) -> Option<SystemTime> {
        self.deadline
    }

    /// Time left until [`Self::deadline`] (zero once it passed).
    pub fn timeout(&self) -> Option<Duration> {
        let deadline = self.deadline?;
        Some(
            deadline
                .duration_since(SystemTime::now())
                .unwrap_or(Duration::ZERO),
        )
    }

    /// The schedule's deadline has passed.
    pub fn due(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| SystemTime::now() >= deadline)
    }

    fn profile(&mut self, path: Option<&Path>) -> Option<Arc<IccProfile>> {
        let Some(path) = path else {
            self.profile = None;
            return None;
        };
        let modified = std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok();
        if let Some(loaded) = &self.profile
            && loaded.path == path
            && loaded.modified == modified
        {
            return loaded.profile.clone();
        }
        let profile = match read_profile(path) {
            Ok(profile) => {
                eprintln!(
                    "crystal-comp: colour profile {} ({})",
                    path.display(),
                    if profile.description.is_empty() {
                        "no description"
                    } else {
                        &profile.description
                    }
                );
                Some(Arc::new(profile))
            }
            Err(error) => {
                eprintln!("crystal-comp: colour profile {}: {error}", path.display());
                None
            }
        };
        self.profile = Some(LoadedProfile {
            path: path.to_path_buf(),
            modified,
            profile: profile.clone(),
        });
        profile
    }
}

/// Reads and parses an ICC profile of at most [`MAX_ICC_BYTES`].
///
/// # Errors
///
/// The file's own I/O error, or [`io::ErrorKind::InvalidData`] when it is
/// too large or not an ICC profile.
pub fn read_profile(path: &Path) -> io::Result<IccProfile> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_ICC_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_ICC_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "larger than 4 MiB",
        ));
    }
    parse_icc(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(entries: &[(&str, &str)]) -> Config {
        let mut config = Config::default();
        for (key, value) in entries {
            config.preferences.insert((*key).into(), (*value).into());
        }
        config
    }

    #[test]
    fn night_light_and_deterministic_output_color() {
        let mut controller = ColorController::default();
        assert_eq!(
            controller.update(&config(&[]), false),
            OutputColor::default()
        );
        assert_eq!(controller.deadline(), None);
        let warm = config(&[
            ("night_light", "on"),
            ("night_light_schedule", "Manual"),
            ("hdr", "on"),
        ]);
        assert_eq!(controller.update(&warm, true), OutputColor::default());

        let color = controller.update(
            &config(&[
                ("night_light", "on"),
                ("night_light_schedule", "Manual"),
                ("night_light_warmth", "100"),
                ("hdr", "on"),
                ("hdr_sdr_white", "250"),
            ]),
            false,
        );
        assert!(
            color.gains[2] < 0.5 && color.gains[0] == 1.0,
            "{:?}",
            color.gains
        );
        assert!(
            color.hdr_gains[2] < 0.2 && color.hdr_gains[0] > color.hdr_gains[1],
            "{:?}",
            color.hdr_gains
        );
        assert_eq!(color.hdr_sdr_white, Some(250));
        assert!(color.hdr_displays.wants(true, "eDP-1"));
        assert!(!color.hdr_displays.wants(false, "HDMI-A-1"));
        let other = controller.update(&config(&[("hdr:HDMI-A-1", "on")]), false);
        assert_eq!(other.hdr_sdr_white, Some(203));
        assert!(!other.hdr_displays.wants(true, "eDP-1"));
        assert!(other.hdr_displays.wants(false, "HDMI-A-1"));
        // Its own choice stays with it as the main display.
        assert!(other.hdr_displays.wants(true, "HDMI-A-1"));
        assert_eq!(controller.deadline(), None);
        assert!(!controller.due());

        controller.update(
            &config(&[("night_light", "on"), ("night_light_schedule", "Custom")]),
            false,
        );
        let timeout = controller
            .timeout()
            .expect("a custom schedule changes daily");
        assert!(timeout <= Duration::from_hours(24));
    }

    #[test]
    fn every_filter_choice_is_a_filter_of_its_own() {
        let mut controller = ColorController::default();
        let mut seen = Vec::new();
        for choice in crystal_config::COLOR_FILTER_CHOICES {
            let filter = controller
                .update(&config(&[("color_filter", choice)]), false)
                .filter;
            assert_eq!(filter == ColorFilter::Off, choice == "Off");
            assert!(!seen.contains(&filter), "{choice}");
            seen.push(filter);
        }
    }

    #[test]
    fn unreadable_profiles_are_ignored() {
        let mut controller = ColorController::default();
        let color = controller.update(
            &config(&[("color_profile", "/nonexistent/display.icc")]),
            false,
        );
        assert_eq!(color.calibration, None);
        assert!(controller.icc_profile().is_none());
    }

    #[test]
    fn read_profile_preserves_error_kinds() {
        use std::io::Write;

        let missing = read_profile(Path::new("/nonexistent/display.icc")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);

        let mut nonce = [0u8; 16];
        crystal_sys::random::fill(&mut nonce).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "crystal-comp-color-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        std::fs::create_dir(&dir).unwrap();

        let malformed_path = dir.join("malformed.icc");
        let mut malformed_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&malformed_path)
            .unwrap();
        malformed_file.write_all(b"not an icc profile").unwrap();
        drop(malformed_file);
        let malformed = read_profile(&malformed_path).unwrap_err();
        assert_eq!(malformed.kind(), io::ErrorKind::InvalidData);

        let oversized_path = dir.join("oversized.icc");
        let oversized_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&oversized_path)
            .unwrap();
        oversized_file.set_len(MAX_ICC_BYTES as u64 + 1).unwrap();
        drop(oversized_file);
        let oversized = read_profile(&oversized_path).unwrap_err();
        assert_eq!(oversized.kind(), io::ErrorKind::InvalidData);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

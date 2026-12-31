//! Per-camera destination presets.
//!
//! Presets map comma-separated, case-insensitive device name / camera model
//! patterns (e.g. `"Nikon Zf, NIKON_ZF"`) to a default destination folder.

use std::path::PathBuf;

/// A user-configured rule that routes a matching camera or SD card to a
/// specific destination root directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraPreset {
    /// Human-readable label shown in Preferences and Quick Presets.
    pub name: String,
    /// Comma-separated case-insensitive substrings matched against the device
    /// display name (SD card label / folder name) or USB camera model.
    pub pattern: String,
    /// Root destination directory applied when this preset matches.
    pub destination: PathBuf,
}

impl CameraPreset {
    pub fn new(
        name: impl Into<String>,
        pattern: impl Into<String>,
        destination: impl Into<PathBuf>,
    ) -> Self {
        Self {
            name: name.into().trim().to_string(),
            pattern: pattern.into().trim().to_string(),
            destination: destination.into(),
        }
    }

    /// Return the non-empty, trimmed match tokens from `self.pattern`.
    pub fn pattern_tokens(&self) -> Vec<&str> {
        self.pattern
            .split(',')
            .map(str::trim)
            .filter(|tok| !tok.is_empty())
            .collect()
    }

    /// Whether this preset has enough information to be saved and matched.
    pub fn is_valid(&self) -> bool {
        !self.name.is_empty()
            && !self.pattern_tokens().is_empty()
            && !self.destination.as_os_str().is_empty()
    }

    /// Return `true` if any token in `self.pattern` matches `device_name` or
    /// `device_model` (case-insensitive substring match).
    pub fn matches(&self, device_name: &str, device_model: Option<&str>) -> bool {
        let name_lower = device_name.to_ascii_lowercase();
        let model_lower = device_model.map(str::to_ascii_lowercase);

        self.pattern_tokens().into_iter().any(|token| {
            let tok = token.to_ascii_lowercase();
            name_lower.contains(&tok)
                || model_lower
                    .as_deref()
                    .is_some_and(|model| model.contains(&tok))
        })
    }
}

/// Return the first preset matching `device_name` or `device_model`, if any.
pub fn find_matching_preset<'a>(
    presets: &'a [CameraPreset],
    device_name: &str,
    device_model: Option<&str>,
) -> Option<&'a CameraPreset> {
    presets
        .iter()
        .find(|preset| preset.matches(device_name, device_model))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_presets() -> Vec<CameraPreset> {
        vec![
            CameraPreset::new("Nikon Zf", "Nikon Zf, NIKON_ZF", "/home/u/Pictures/ZF"),
            CameraPreset::new(
                "Fujifilm X-T4",
                "Fujifilm X-T4, XT4_CARD, X-T4",
                "/home/u/Pictures/X-T4",
            ),
        ]
    }

    #[test]
    fn matches_name_and_model_case_insensitively() {
        let presets = sample_presets();

        // SD card label match
        let matched = find_matching_preset(&presets, "nikon_zf", None).unwrap();
        assert_eq!(matched.name, "Nikon Zf");

        // USB camera model match even when display name differs
        let matched = find_matching_preset(&presets, "USB Camera", Some("Nikon Zf")).unwrap();
        assert_eq!(matched.name, "Nikon Zf");

        // Second preset token match
        let matched = find_matching_preset(&presets, "XT4_CARD", None).unwrap();
        assert_eq!(matched.name, "Fujifilm X-T4");
    }

    #[test]
    fn does_not_match_unrelated_device() {
        let presets = sample_presets();
        assert_eq!(find_matching_preset(&presets, "EOS_DIGITAL", None), None);
        assert_eq!(
            find_matching_preset(&presets, "SONY_CARD", Some("ILCE-7M4")),
            None
        );
    }

    #[test]
    fn ignores_empty_tokens_and_whitespace() {
        let preset = CameraPreset::new("Test", " ,  my_cam , , ", "/photos/cam");
        assert_eq!(preset.pattern_tokens(), vec!["my_cam"]);
        assert!(preset.matches("MY_CAM_01", None));
        assert!(!preset.matches("OTHER", None));
    }

    #[test]
    fn first_matching_preset_wins() {
        let presets = vec![
            CameraPreset::new("Primary", "NIKON", "/photos/primary"),
            CameraPreset::new("Specific", "NIKON_ZF", "/photos/zf"),
        ];
        let matched = find_matching_preset(&presets, "NIKON_ZF", None).unwrap();
        assert_eq!(matched.name, "Primary");
    }

    #[test]
    fn validation_requires_name_token_and_destination() {
        assert!(CameraPreset::new("Nikon Zf", "NIKON_ZF", "/photos/zf").is_valid());
        assert!(!CameraPreset::new("", "NIKON_ZF", "/photos/zf").is_valid());
        assert!(!CameraPreset::new("Nikon Zf", " , ", "/photos/zf").is_valid());
        assert!(!CameraPreset::new("Nikon Zf", "NIKON_ZF", "").is_valid());
    }
}

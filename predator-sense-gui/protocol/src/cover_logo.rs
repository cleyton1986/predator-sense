//! Dedicated rear cover logo control exposed by facer.

use std::{fs, path::Path};

pub const SYSFS_ATTR: &str = "devices/platform/acer-wmi/cover_logo";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub rgb: [u8; 3],
    pub brightness: u8,
    pub enabled: bool,
}

impl State {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut fields = raw.split(',');

        let rgb = fields.next()?;
        let brightness = fields.next()?;
        let enabled = fields.next()?;

        if fields.next().is_some() {
            return None;
        }

        if rgb.len() != 6 || !rgb.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }

        let colour = u32::from_str_radix(rgb, 16).ok()?;
        let [_, r, g, b] = colour.to_be_bytes();

        if brightness.is_empty() || !brightness.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }

        let brightness = brightness.parse::<u8>().ok()?;

        if brightness > 100 {
            return None;
        }

        let enabled = match enabled {
            "0" => false,
            "1" => true,
            _ => return None,
        };

        Some(Self {
            rgb: [r, g, b],
            brightness,
            enabled,
        })
    }

    pub fn wire_value(self) -> String {
        let [r, g, b] = self.rgb;
        let brightness = if self.enabled { self.brightness } else { 0 };

        format!(
            "{r:02x}{g:02x}{b:02x},{brightness},{}",
            u8::from(self.enabled)
        )
    }

    pub fn read(sysfs: &Path) -> Option<Self> {
        let raw = fs::read_to_string(sysfs.join(SYSFS_ATTR)).ok()?;
        Self::parse(raw.strip_suffix('\n').unwrap_or(&raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_logo_states() {
        assert_eq!(
            State::parse("2400FF,100,1"),
            Some(State {
                rgb: [36, 0, 255],
                brightness: 100,
                enabled: true,
            })
        );

        assert_eq!(
            State::parse("000000,0,0").unwrap().wire_value(),
            "000000,0,0"
        );

        assert_eq!(
            State::parse("ff0000,50,1").unwrap().wire_value(),
            "ff0000,50,1"
        );
    }

    #[test]
    fn disabled_logo_has_zero_wire_brightness() {
        assert_eq!(
            State::parse("2400ff,100,0").unwrap().wire_value(),
            "2400ff,0,0"
        );
    }

    #[test]
    fn rejects_invalid_logo_states() {
        for invalid in [
            "zzzzzz,50,1",
            "ff000,50,1",
            "ff00000,50,1",
            "ff0000,101,1",
            "ff0000,-1,1",
            "ff0000,+50,1",
            "ff0000,,1",
            "ff0000,50,2",
            "ff0000,50,",
            "ff0000,50",
            "ff0000,50,1,1",
            "ff0000,50,1\n",
            "ff0000,50,1\0",
            "ff0000, 50,1",
            "",
        ] {
            assert!(
                State::parse(invalid).is_none(),
                "unexpectedly accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn reads_firmware_state_from_sysfs() {
        let root = tempfile::tempdir().unwrap();
        let attr = root.path().join(SYSFS_ATTR);

        assert_eq!(State::read(root.path()), None);

        fs::create_dir_all(attr.parent().unwrap()).unwrap();
        fs::write(&attr, "2400ff,100,1\n").unwrap();

        assert_eq!(
            State::read(root.path()),
            State::parse("2400ff,100,1")
        );

        fs::write(&attr, "invalid\n").unwrap();

        assert_eq!(State::read(root.path()), None);
    }
}

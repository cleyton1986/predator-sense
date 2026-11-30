//! The target list of the EC lighting controller of the PredatorSense 5.x
//! generation (HID usage page `0xFF5A`, issues #37, #77 and #102), as plain
//! data.
//!
//! What the official app does, from the decompile of
//! `AcerECLightbarController.dll` and `AcerECKeyboardController.dll` 5.1.526
//! (`LightingHID::GetLightingDeviceList`):
//!
//! - it walks every HID interface and keeps the ones whose top-level
//!   `HIDP_CAPS.UsagePage` is `0xFF5A`, whatever their vendor and product IDs;
//! - it reads feature report `A1` (`HidD_GetFeature`, buffer of
//!   `FeatureReportByteLength` bytes, byte 0 = report ID) and keeps the bytes
//!   after the report ID, at most 64: byte 0 of those is the number of
//!   targets, the next bytes are the target IDs, one byte each
//!   (`LightingHID::GetLightingDeviceAttributeReport`);
//! - each target ID becomes one lighting device: see [`target_name`].
//!
//! This is the same `A1` layout the ENE `ENEK5130` controller uses
//! (`hid_rgb.rs` in the GUI). Nothing here opens a device: [`parse_target_list`]
//! takes the bytes a caller read.

/// Top-level usage page the official lighting libraries accept
/// (`HIDP_CAPS.UsagePage == 0xFF5A`).
pub const USAGE_PAGE: u16 = 0xFF5A;

/// Feature report that lists the lighting targets.
pub const REPORT_TARGET_LIST: u8 = 0xA1;

/// The official app copies at most this many bytes after the report ID.
pub const TARGET_LIST_MAX_PAYLOAD: usize = 0x40;

/// Lid (cover) logo, the light issues #77 and #102 are about.
pub const TARGET_COVER_LOGO: u8 = 0x83;

/// Name of a target ID. The names are the official device names without the
/// `AcerHID` prefix (switch on the target ID in the device list builder of
/// `AcerECLightbarController.dll` 5.1.526). `0x21` is not in that switch: it
/// is the keyboard target of the ENE controller (`hid_rgb.rs`, verified on a
/// PHN16S-71) and of `AcerECKeyboardController.dll` (`AcerHIDKeyboard`).
pub fn target_name(target: u8) -> Option<&'static str> {
    Some(match target {
        0x20 => "Lightbar",
        0x21 => "Keyboard",
        0x22 => "FrontLightbar",
        0x23 => "LeftLightbar",
        0x24 => "RightLightbar",
        0x25 => "RearLightbar",
        0x64 => "TurboKeyLED",
        0x65 => "ModeKeyLED",
        0x80 => "LogoLED",
        0x83 => "CoverLogoLED",
        0x84 => "BaseLogoLED",
        _ => return None,
    })
}

/// Why an `A1` reply could not be read as a target list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetListError {
    /// Fewer than two bytes: no room for the report ID and the count.
    TooShort,
    /// Byte 0 is not `A1`.
    WrongReportId(u8),
    /// The count names more targets than the reply carries.
    CountTooLarge { count: usize, available: usize },
}

impl std::fmt::Display for TargetListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort => write!(f, "reply shorter than 2 bytes"),
            Self::WrongReportId(id) => write!(f, "reply starts with 0x{id:02X}, not 0xA1"),
            Self::CountTooLarge { count, available } => write!(
                f,
                "reply lists {count} targets but carries only {available} target bytes"
            ),
        }
    }
}

/// Reads the target IDs out of an `A1` feature report reply, report ID
/// included (`A1 <count> <target>...`, the way Linux `HIDIOCGFEATURE` returns
/// it). Like the official app, only the first [`TARGET_LIST_MAX_PAYLOAD`]
/// bytes after the report ID count, and a repeated target is listed once (the
/// official app keys its devices by target ID). Unlike the official app, a
/// count larger than the reply is an error instead of reading past it.
pub fn parse_target_list(report: &[u8]) -> Result<Vec<u8>, TargetListError> {
    let (&id, payload) = report.split_first().ok_or(TargetListError::TooShort)?;
    if id != REPORT_TARGET_LIST {
        return Err(TargetListError::WrongReportId(id));
    }
    let payload = &payload[..payload.len().min(TARGET_LIST_MAX_PAYLOAD)];
    let (&count, targets) = payload.split_first().ok_or(TargetListError::TooShort)?;
    let count = usize::from(count);
    let listed = targets.get(..count).ok_or(TargetListError::CountTooLarge {
        count,
        available: targets.len(),
    })?;
    let mut unique = Vec::with_capacity(listed.len());
    for &target in listed {
        if !unique.contains(&target) {
            unique.push(target);
        }
    }
    Ok(unique)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A1 reply padded to the 10-byte feature report a descriptor declares,
    /// listing the mode key, the rear bar and the cover logo.
    const THREE_TARGETS: [u8; 11] = [0xA1, 3, 0x65, 0x25, 0x83, 0, 0, 0, 0, 0, 0];

    #[test]
    fn reads_the_targets_after_the_count() {
        assert_eq!(
            parse_target_list(&THREE_TARGETS),
            Ok(vec![0x65, 0x25, TARGET_COVER_LOGO])
        );
    }

    #[test]
    fn the_padding_after_the_count_is_ignored() {
        // Same reply as the ENE controller test fixture in hid_rgb.rs.
        let report = [0xA1, 3, 0x65, 0x21, 0x83, 0, 0, 0, 0, 0, 0];
        assert_eq!(parse_target_list(&report), Ok(vec![0x65, 0x21, 0x83]));
    }

    #[test]
    fn an_empty_list_is_valid() {
        assert_eq!(parse_target_list(&[0xA1, 0, 0, 0]), Ok(vec![]));
        assert_eq!(parse_target_list(&[0xA1, 0]), Ok(vec![]));
    }

    #[test]
    fn malformed_replies_are_errors() {
        assert_eq!(parse_target_list(&[]), Err(TargetListError::TooShort));
        assert_eq!(parse_target_list(&[0xA1]), Err(TargetListError::TooShort));
        assert_eq!(
            parse_target_list(&[0xA4, 1, 0x83]),
            Err(TargetListError::WrongReportId(0xA4))
        );
        assert_eq!(
            parse_target_list(&[0xA1, 4, 0x65, 0x83]),
            Err(TargetListError::CountTooLarge {
                count: 4,
                available: 2
            })
        );
    }

    #[test]
    fn only_the_first_64_payload_bytes_count() {
        // 63 target bytes fit after the count; a count of 64 reaches past.
        let mut report = vec![0xA1, 63];
        report.extend(std::iter::repeat(0x80).take(100));
        assert_eq!(parse_target_list(&report), Ok(vec![0x80]));
        report[1] = 64;
        assert_eq!(
            parse_target_list(&report),
            Err(TargetListError::CountTooLarge {
                count: 64,
                available: 63
            })
        );
    }

    #[test]
    fn repeated_targets_are_listed_once_in_first_seen_order() {
        let report = [0xA1, 4, 0x83, 0x20, 0x83, 0x20];
        assert_eq!(parse_target_list(&report), Ok(vec![0x83, 0x20]));
    }

    #[test]
    fn every_known_target_has_its_official_name() {
        let known = [
            (0x20, "Lightbar"),
            (0x21, "Keyboard"),
            (0x22, "FrontLightbar"),
            (0x23, "LeftLightbar"),
            (0x24, "RightLightbar"),
            (0x25, "RearLightbar"),
            (0x64, "TurboKeyLED"),
            (0x65, "ModeKeyLED"),
            (0x80, "LogoLED"),
            (0x83, "CoverLogoLED"),
            (0x84, "BaseLogoLED"),
        ];
        for (target, name) in known {
            assert_eq!(target_name(target), Some(name), "target 0x{target:02X}");
        }
        assert_eq!(target_name(0x00), None);
        assert_eq!(target_name(0x81), None);
        assert_eq!(target_name(0xFF), None);
    }

    #[test]
    fn errors_read_as_plain_text() {
        assert_eq!(
            TargetListError::WrongReportId(0xA4).to_string(),
            "reply starts with 0xA4, not 0xA1"
        );
        assert_eq!(
            TargetListError::CountTooLarge {
                count: 4,
                available: 2
            }
            .to_string(),
            "reply lists 4 targets but carries only 2 target bytes"
        );
    }
}

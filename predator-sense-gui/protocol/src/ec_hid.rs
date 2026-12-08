//! What the official PredatorSense 5.1 knows about the Acer embedded
//! controller's HID interface, as plain data and pure parsers.
//!
//! Everything here comes from reading the decompiled `AcerLightingService`,
//! `AcerHardwareService`, `AcerECKeyboardController` and
//! `AcerECLightbarController` of PredatorSense 5.1.526 (function addresses
//! are given where a value comes from one). Nothing in this module touches a
//! device: it names the ids the official software looks for and decodes bytes
//! a caller has already read. Whether a given laptop answers on this
//! interface is for the caller to find out; none of it has been checked on
//! hardware by this module.
//!
//! Note: [`USAGE_PAGE`] `0xFF05` is the EC *status* collection. The lighting
//! controller is found by usage page `0xFF5A`; use [`crate::ec_lighting`]
//! for it.

/// The EC HID device the official software opens: vendor, product, usage page
/// and usage. `AcerLightingService 0x14001e4d0` passes these to its device
/// finder (the usage is packed with the page as `0x1ff05`), and the same
/// VID/PID pair is tested in the v5.0 `AcerAgentService`.
///
/// The official software picks its node by these four values from each
/// interface's HID capabilities, never by enumeration order.
pub const VENDOR: u16 = 0x1025;
pub const PRODUCT: u16 = 0x174B;
pub const USAGE_PAGE: u16 = 0xFF05;
pub const USAGE: u16 = 0x0001;

/// Feature report ids of the lighting protocol (`LightingHID` in the official
/// software). `0xA1` lists the targets, `0xA2` selects one, `0xA3` reads its
/// capabilities and `0xA4` writes its state.
pub mod report {
    pub const TARGET_LIST: u8 = 0xA1;
    pub const TARGET_SELECT: u8 = 0xA2;
    pub const TARGET_CAPS: u8 = 0xA3;
    pub const LIGHTING: u8 = 0xA4;
}

/// A lighting target the controller can list. The codes of the lightbars, the
/// mode key LED and the logos are the `switch` in
/// `AcerECLightbarController 0x180008c30`, which maps each to the name the
/// official software gives its device; the keyboard's `0x21` is the one
/// `hid_rgb` already drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Lightbar,
    Keyboard,
    FrontLightbar,
    LeftLightbar,
    RightLightbar,
    RearLightbar,
    ModeKeyLed,
    Logo,
    CoverLogo,
    BaseLogo,
}

impl Target {
    pub const ALL: [Target; 10] = [
        Target::Lightbar,
        Target::Keyboard,
        Target::FrontLightbar,
        Target::LeftLightbar,
        Target::RightLightbar,
        Target::RearLightbar,
        Target::ModeKeyLed,
        Target::Logo,
        Target::CoverLogo,
        Target::BaseLogo,
    ];

    pub fn code(self) -> u8 {
        match self {
            Target::Lightbar => 0x20,
            Target::Keyboard => 0x21,
            Target::FrontLightbar => 0x22,
            Target::LeftLightbar => 0x23,
            Target::RightLightbar => 0x24,
            Target::RearLightbar => 0x25,
            Target::ModeKeyLed => 0x65,
            Target::Logo => 0x80,
            Target::CoverLogo => 0x83,
            Target::BaseLogo => 0x84,
        }
    }

    pub fn from_code(code: u8) -> Option<Target> {
        Target::ALL.into_iter().find(|target| target.code() == code)
    }

    /// The official software's own name for the device.
    pub fn official_name(self) -> &'static str {
        match self {
            Target::Lightbar => "AcerHIDLightbar",
            Target::Keyboard => "AcerHIDKeyboard",
            Target::FrontLightbar => "AcerHIDFrontLightbar",
            Target::LeftLightbar => "AcerHIDLeftLightbar",
            Target::RightLightbar => "AcerHIDRightLightbar",
            Target::RearLightbar => "AcerHIDRearLightbar",
            Target::ModeKeyLed => "AcerHIDModeKeyLED",
            Target::Logo => "AcerHIDLogoLED",
            Target::CoverLogo => "AcerHIDCoverLogoLED",
            Target::BaseLogo => "AcerHIDBaseLogoLED",
        }
    }
}

/// SMBIOS type 172 (`0xAC`), the Acer OEM record the official software reads
/// to learn what the machine has (`CheckDeviceStatus` in
/// `AcerECKeyboardController 0x180008560` and
/// `AcerECLightbarController 0x180008c30`; it logs `Get SMBIOS 172 fail!` when
/// the record is missing).
///
/// The record is the standard SMBIOS header (type, length, 16-bit handle)
/// followed from offset 6 by items of three bytes: an id and a 16-bit
/// little-endian value. Linux exposes it, to root, as
/// `/sys/firmware/dmi/entries/172-*/raw`.
pub mod smbios172 {
    pub const TYPE: u8 = 0xAC;
    const HEADER_LEN: usize = 6;
    const ITEM_LEN: usize = 3;

    const ITEM_EC_KEYBOARD: u8 = 0x08;
    const ITEM_RGB_KEYBOARD: u8 = 0x0A;
    const ITEM_EC_LIGHTBAR: u8 = 0x17;

    /// What the items the official software reads say. `None` is an item the
    /// record does not carry, or carries with a value the official software
    /// does not interpret.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Capabilities {
        /// Item `0x08`: 0 means no, 1, 3 and 4 mean yes.
        pub ec_keyboard: Option<bool>,
        /// Item `0x0A`: 1 means no, 2 means yes.
        pub rgb_keyboard: Option<bool>,
        /// Item `0x17`: 1 means yes, 2 means no.
        pub ec_lightbar: Option<bool>,
    }

    impl Capabilities {
        /// The official keyboard controller only registers a keyboard when it
        /// is both an EC keyboard and an RGB one.
        pub fn offers_ec_keyboard(&self) -> bool {
            self.ec_keyboard == Some(true) && self.rgb_keyboard == Some(true)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ParseError {
        TooShort,
        WrongType(u8),
        LengthBeyondData,
    }

    /// Reads the capability items from one raw type 172 record.
    ///
    /// The official software stops at the first `0x17` item and lets a later
    /// `0x08` or `0x0A` item replace an earlier one; this does the same.
    /// Items that do not fit inside the record's own length are ignored, so
    /// the byte count of a short or padded record never reads past it.
    pub fn parse(raw: &[u8]) -> Result<Capabilities, ParseError> {
        if raw.len() < HEADER_LEN {
            return Err(ParseError::TooShort);
        }
        if raw[0] != TYPE {
            return Err(ParseError::WrongType(raw[0]));
        }
        let length = raw[1] as usize;
        if length < HEADER_LEN {
            return Err(ParseError::TooShort);
        }
        if length > raw.len() {
            return Err(ParseError::LengthBeyondData);
        }
        let mut caps = Capabilities::default();
        for item in raw[HEADER_LEN..length].chunks_exact(ITEM_LEN) {
            let value = u16::from_le_bytes([item[1], item[2]]);
            match item[0] {
                ITEM_EC_KEYBOARD => match value {
                    0 => caps.ec_keyboard = Some(false),
                    1 | 3 | 4 => caps.ec_keyboard = Some(true),
                    _ => {}
                },
                ITEM_RGB_KEYBOARD => match value {
                    1 => caps.rgb_keyboard = Some(false),
                    2 => caps.rgb_keyboard = Some(true),
                    _ => {}
                },
                ITEM_EC_LIGHTBAR => {
                    match value {
                        1 => caps.ec_lightbar = Some(true),
                        2 => caps.ec_lightbar = Some(false),
                        _ => {}
                    }
                    break;
                }
                _ => {}
            }
        }
        Ok(caps)
    }
}

/// The command/response envelope the official software speaks to the EC HID
/// device for status, health and overclock-profile reads (`EcHID` in
/// `AcerSysHardwareService`, `AcerHardwareService` and
/// `AcerLightingService` of PredatorSense 5.1.526). Unlike the WMI path it
/// needs no ACPI WMI method, so a machine whose firmware lacks the gaming WMI
/// block can still answer here.
///
/// A request is a `0x40`-byte feature report: byte 0 `0x00`, byte 1 `0xA0`
/// (together the `0xA000` the decompiled code compares against), the command
/// as a little-endian `u16` at 2..4 and the arguments from 4. The reply
/// carries `0xE000` in the first two bytes and echoes the command. The
/// official software waits 20 ms between writing the request and reading the
/// reply, and holds the global mutex `Global\ECHIDFeatureVID_1025&PID_174B`
/// around the pair; a Linux caller needs its own exclusion for the same
/// reason.
///
/// Nothing here has been checked on hardware. What is not known is marked:
/// `GetDataVersion` is not encoded because its request bytes were not
/// resolved, and the meaning of several replies is left raw.
pub mod status {
    pub const LEN: usize = 0x40;
    /// Byte 1 of a request.
    pub const REQUEST_MARK: u8 = 0xA0;
    /// Byte 1 of a good reply (`u16` `0xE000` with byte 0 zero).
    pub const REPLY_MARK: u8 = 0xE0;
    /// How long the official software waits between request and reply.
    pub const REPLY_DELAY_MS: u64 = 20;

    pub const CMD_SYSTEM_STATUS: u16 = 0x0000;
    pub const CMD_OC_PROFILE: u16 = 0x0002;
    pub const CMD_SYSTEM_HEALTH: u16 = 0x0008;
    pub const CMD_DEVICE_STATUS: u16 = 0x000A;

    /// `GetSystemStatus` indexes the official software uses by name.
    pub const STATUS_AC: u8 = 3;
    pub const STATUS_PD_ADAPTER_CAP: u8 = 7;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Error {
        /// Bytes 0..2 are not `0x00 0xE0`.
        NotAGoodReply,
        /// The reply names another command than the request.
        CommandMismatch { expected: u16, got: u16 },
        /// `GetDeviceStatus` answered for another device.
        DeviceMismatch { expected: u8, got: u8 },
    }

    /// A request for `command` with `args` placed from byte 4. Arguments past
    /// the end of the report are dropped.
    pub fn request(command: u16, args: &[u8]) -> [u8; LEN] {
        let mut report = [0u8; LEN];
        report[1] = REQUEST_MARK;
        report[2..4].copy_from_slice(&command.to_le_bytes());
        let room = LEN - 4;
        let take = args.len().min(room);
        report[4..4 + take].copy_from_slice(&args[..take]);
        report
    }

    /// `GetSystemStatus(index)`: command 0, the index at byte 4.
    pub fn system_status_request(index: u8) -> [u8; LEN] {
        request(CMD_SYSTEM_STATUS, &[index])
    }

    /// `GetSystemHealthInformationV1(type, index)`: command 8, the type at
    /// byte 4 and the index at byte 5, which the official software only sets
    /// for type 2 (it sends 0 otherwise). What the types and indexes measure
    /// is not identified.
    pub fn system_health_request(kind: u8, index: u8) -> [u8; LEN] {
        let index = if kind == 2 { index } else { 0 };
        request(CMD_SYSTEM_HEALTH, &[kind, index])
    }

    /// `GetDeviceStatus(device)`: command `0x0A`, bytes `02, device`.
    pub fn device_status_request(device: u8) -> [u8; LEN] {
        request(CMD_DEVICE_STATUS, &[0x02, device])
    }

    /// `GetOCProfile`: command 2, no arguments.
    pub fn oc_profile_request() -> [u8; LEN] {
        request(CMD_OC_PROFILE, &[])
    }

    /// Checks the envelope of a reply to `command`.
    pub fn check_reply(command: u16, reply: &[u8; LEN]) -> Result<(), Error> {
        if reply[0] != 0x00 || reply[1] != REPLY_MARK {
            return Err(Error::NotAGoodReply);
        }
        let got = u16::from_le_bytes([reply[2], reply[3]]);
        if got != command {
            return Err(Error::CommandMismatch {
                expected: command,
                got,
            });
        }
        Ok(())
    }

    fn word(reply: &[u8; LEN], at: usize) -> u16 {
        u16::from_le_bytes([reply[at], reply[at + 1]])
    }

    /// The value of a `GetSystemStatus` reply: a `u16` at bytes 4..6.
    pub fn system_status_value(reply: &[u8; LEN]) -> Result<u16, Error> {
        check_reply(CMD_SYSTEM_STATUS, reply)?;
        Ok(word(reply, 4))
    }

    /// The value of a system health reply: a `u16` at bytes 5..7 for type 1
    /// and at 7..9 for type 2. Other types are not decoded.
    pub fn system_health_value(kind: u8, reply: &[u8; LEN]) -> Result<Option<u16>, Error> {
        check_reply(CMD_SYSTEM_HEALTH, reply)?;
        Ok(match kind {
            1 => Some(word(reply, 5)),
            2 => Some(word(reply, 7)),
            _ => None,
        })
    }

    /// The value of a `GetDeviceStatus` reply: byte 5 echoes the device, a
    /// `u16` follows at 6..8.
    pub fn device_status_value(device: u8, reply: &[u8; LEN]) -> Result<u16, Error> {
        check_reply(CMD_DEVICE_STATUS, reply)?;
        if reply[5] != device {
            return Err(Error::DeviceMismatch {
                expected: device,
                got: reply[5],
            });
        }
        Ok(word(reply, 6))
    }
}

#[cfg(test)]
mod status_tests {
    use super::status::*;

    fn reply(command: u16, at: &[(usize, u8)]) -> [u8; LEN] {
        let mut r = [0u8; LEN];
        r[1] = REPLY_MARK;
        r[2..4].copy_from_slice(&command.to_le_bytes());
        for (i, v) in at {
            r[*i] = *v;
        }
        r
    }

    #[test]
    fn a_request_starts_with_the_a000_mark_and_the_command() {
        let r = system_status_request(STATUS_AC);
        assert_eq!(&r[..5], &[0x00, 0xA0, 0x00, 0x00, 0x03]);
        assert_eq!(r.len(), 0x40);
        assert!(r[5..].iter().all(|&b| b == 0));
        // the u16 the decompiled code compares is 0xA000
        assert_eq!(u16::from_le_bytes([r[0], r[1]]), 0xA000);
    }

    #[test]
    fn the_health_index_is_only_sent_for_type_two() {
        assert_eq!(&system_health_request(1, 9)[4..6], &[1, 0]);
        assert_eq!(&system_health_request(2, 9)[4..6], &[2, 9]);
        assert_eq!(&system_health_request(2, 9)[2..4], &[0x08, 0x00]);
    }

    #[test]
    fn the_device_status_request_carries_02_and_the_device() {
        let r = device_status_request(3);
        assert_eq!(&r[2..7], &[0x0A, 0x00, 0x02, 0x03, 0x00]);
    }

    #[test]
    fn oversized_arguments_do_not_run_past_the_report() {
        let r = request(0x1234, &[0xAB; 100]);
        assert_eq!(r.len(), LEN);
        assert_eq!(&r[2..4], &[0x34, 0x12]);
        assert!(r[4..].iter().all(|&b| b == 0xAB));
    }

    #[test]
    fn a_good_reply_decodes_its_value() {
        let r = reply(CMD_SYSTEM_STATUS, &[(4, 0x34), (5, 0x12)]);
        assert_eq!(system_status_value(&r), Ok(0x1234));
        let h1 = reply(CMD_SYSTEM_HEALTH, &[(5, 0x10), (6, 0x01)]);
        assert_eq!(system_health_value(1, &h1), Ok(Some(0x0110)));
        let h2 = reply(CMD_SYSTEM_HEALTH, &[(7, 0x22), (8, 0x00)]);
        assert_eq!(system_health_value(2, &h2), Ok(Some(0x0022)));
        assert_eq!(system_health_value(3, &h2), Ok(None));
    }

    #[test]
    fn a_reply_that_is_not_ok_is_refused() {
        let mut r = reply(CMD_SYSTEM_STATUS, &[]);
        r[1] = 0x00;
        assert_eq!(system_status_value(&r), Err(Error::NotAGoodReply));
        let mut r = reply(CMD_SYSTEM_STATUS, &[]);
        r[0] = 0x01;
        assert_eq!(system_status_value(&r), Err(Error::NotAGoodReply));
    }

    #[test]
    fn a_reply_for_another_command_is_refused() {
        let r = reply(CMD_OC_PROFILE, &[]);
        assert_eq!(
            system_status_value(&r),
            Err(Error::CommandMismatch {
                expected: CMD_SYSTEM_STATUS,
                got: CMD_OC_PROFILE
            })
        );
    }

    #[test]
    fn a_device_status_reply_must_echo_the_device() {
        let ok = reply(CMD_DEVICE_STATUS, &[(5, 2), (6, 0x07)]);
        assert_eq!(device_status_value(2, &ok), Ok(7));
        assert_eq!(
            device_status_value(3, &ok),
            Err(Error::DeviceMismatch {
                expected: 3,
                got: 2
            })
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// type, length 15, handle, two spare bytes, then 08=1, 0A=2, 17=1.
    fn record(items: &[(u8, u16)]) -> Vec<u8> {
        let mut raw = vec![smbios172::TYPE, 0, 0x34, 0x12, 0, 0];
        for (id, value) in items {
            raw.push(*id);
            raw.extend_from_slice(&value.to_le_bytes());
        }
        raw[1] = raw.len() as u8;
        raw
    }

    #[test]
    fn the_ec_hid_ids_are_the_ones_the_official_software_passes() {
        assert_eq!((VENDOR, PRODUCT), (0x1025, 0x174B));
        // 0x1ff05 in the decompiled call is the usage in the high half.
        assert_eq!(((USAGE as u32) << 16) | USAGE_PAGE as u32, 0x1ff05);
        assert_eq!(
            [
                report::TARGET_LIST,
                report::TARGET_SELECT,
                report::TARGET_CAPS,
                report::LIGHTING
            ],
            [0xA1, 0xA2, 0xA3, 0xA4]
        );
    }

    #[test]
    fn every_target_code_round_trips_and_is_unique() {
        for target in Target::ALL {
            assert_eq!(Target::from_code(target.code()), Some(target));
        }
        let mut codes: Vec<u8> = Target::ALL.iter().map(|t| t.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), Target::ALL.len());
        assert_eq!(Target::from_code(0x00), None);
    }

    #[test]
    fn the_targets_keep_the_codes_of_the_official_switch() {
        assert_eq!(Target::Lightbar.code(), 0x20);
        assert_eq!(Target::FrontLightbar.code(), 0x22);
        assert_eq!(Target::RearLightbar.code(), 0x25);
        assert_eq!(Target::ModeKeyLed.code(), 0x65);
        assert_eq!(Target::Logo.code(), 0x80);
        assert_eq!(Target::CoverLogo.code(), 0x83);
        assert_eq!(Target::BaseLogo.code(), 0x84);
        assert_eq!(Target::CoverLogo.official_name(), "AcerHIDCoverLogoLED");
    }

    #[test]
    fn a_full_record_reads_all_three_items() {
        let caps = smbios172::parse(&record(&[(0x08, 1), (0x0A, 2), (0x17, 1)])).unwrap();
        assert_eq!(caps.ec_keyboard, Some(true));
        assert_eq!(caps.rgb_keyboard, Some(true));
        assert_eq!(caps.ec_lightbar, Some(true));
        assert!(caps.offers_ec_keyboard());
    }

    #[test]
    fn the_item_values_map_as_the_official_software_does() {
        for (value, expect) in [
            (0u16, Some(false)),
            (1, Some(true)),
            (3, Some(true)),
            (4, Some(true)),
            (2, None),
        ] {
            let caps = smbios172::parse(&record(&[(0x08, value)])).unwrap();
            assert_eq!(caps.ec_keyboard, expect, "item 0x08 = {value}");
        }
        for (value, expect) in [(1u16, Some(false)), (2, Some(true)), (0, None), (3, None)] {
            let caps = smbios172::parse(&record(&[(0x0A, value)])).unwrap();
            assert_eq!(caps.rgb_keyboard, expect, "item 0x0A = {value}");
        }
        for (value, expect) in [(1u16, Some(true)), (2, Some(false)), (0, None)] {
            let caps = smbios172::parse(&record(&[(0x17, value)])).unwrap();
            assert_eq!(caps.ec_lightbar, expect, "item 0x17 = {value}");
        }
    }

    #[test]
    fn a_keyboard_needs_both_flags() {
        let ec_only = smbios172::parse(&record(&[(0x08, 1), (0x0A, 1)])).unwrap();
        assert!(!ec_only.offers_ec_keyboard());
        let missing = smbios172::parse(&record(&[(0x08, 1)])).unwrap();
        assert!(!missing.offers_ec_keyboard());
    }

    #[test]
    fn reading_stops_at_the_lightbar_item() {
        // 0x17 ends the scan, so a later 0x08 does not count.
        let caps = smbios172::parse(&record(&[(0x17, 2), (0x08, 1)])).unwrap();
        assert_eq!(caps.ec_lightbar, Some(false));
        assert_eq!(caps.ec_keyboard, None);
    }

    #[test]
    fn a_later_item_replaces_an_earlier_one() {
        let caps = smbios172::parse(&record(&[(0x08, 1), (0x08, 0)])).unwrap();
        assert_eq!(caps.ec_keyboard, Some(false));
    }

    #[test]
    fn unknown_items_are_skipped() {
        let caps = smbios172::parse(&record(&[(0x30, 7), (0x08, 4)])).unwrap();
        assert_eq!(caps.ec_keyboard, Some(true));
    }

    #[test]
    fn bad_records_are_refused_not_guessed_at() {
        assert_eq!(smbios172::parse(&[]), Err(smbios172::ParseError::TooShort));
        assert_eq!(
            smbios172::parse(&[0xAC, 6]),
            Err(smbios172::ParseError::TooShort)
        );
        assert_eq!(
            smbios172::parse(&[0x11, 6, 0, 0, 0, 0]),
            Err(smbios172::ParseError::WrongType(0x11))
        );
        // Declares 12 bytes, carries 6.
        assert_eq!(
            smbios172::parse(&[0xAC, 12, 0, 0, 0, 0]),
            Err(smbios172::ParseError::LengthBeyondData)
        );
    }

    #[test]
    fn bytes_after_the_declared_length_are_not_items() {
        // String-set bytes follow the formatted area in a real record.
        let mut raw = record(&[(0x08, 1)]);
        raw.extend_from_slice(&[0x0A, 0x02, 0x00, 0, 0]);
        let caps = smbios172::parse(&raw).unwrap();
        assert_eq!(caps.rgb_keyboard, None);
    }
}

//! The Darfon USB lighting devices of the 2024+ Predator generation: the lid
//! cover logo and the rear light strip Acer sells as the "Infinity Ring".
//!
//! Both sit behind the same vendor and the same 8-byte feature-report
//! grammar, and the official Windows app reaches them through one DLL,
//! `DarfonUSBController.dll` (in the 5.1.532 install at
//! `DriverStore/FileRepository/predatorservice.inf_amd64_131eab804ec2e757/`).
//! That DLL opens them as two different device classes, which is what makes
//! them two different lights here rather than one:
//!
//! - `0x180001220` accepts `{A00A, A01A, BA51, A54A}` and tail-calls the
//!   object constructor at `0x180007f70`.
//! - `0x1800015d0` accepts `{A20A, A21A, A55A}` and tail-calls a different
//!   constructor at `0x18000b050`.
//!
//! A chassis can carry one of each at once - the PH18-73 does, as
//! `0d62:a01a` ("Darfon Cover Logo") and `0d62:a21a` ("Darfon InfiniteRing") -
//! so a lookup that takes the first `0d62` node it finds can open the wrong
//! *device* as well as the wrong *interface*; see [`LOGO_PRODUCTS`] and
//! [`RING_PRODUCTS`].
//!
//! The frames below are not a decompile translation. They were captured by
//! writing them to a real Predator PH18-73 (BIOS V1.54) on 2026-12-04 and
//! reading the device back: the strip's feature report answers
//! `HIDIOCGFEATURE`, and it returns exactly the bytes written, including the
//! checksum, so "accepted and stored" is measured here rather than assumed.
//! The official app's own effect numbering, taken from the 5.1.532 Electron
//! bundle (`SupportedEffect`), agrees with the two codes that visibly changed
//! the strip - `STATIC = 0` and `MAG_OFF = 64` - which is where the ids in
//! [`StripEffect`] come from.

/// USB vendor of both Darfon lighting devices.
pub const VENDOR: u16 = 0x0D62;

/// Products the driver's logo class accepts. `BA51` is the original chip
/// (issue #26's `0d62:ba51`); the rest are later revisions of it.
pub const LOGO_PRODUCTS: &[u16] = &[0xBA51, 0xA00A, 0xA01A, 0xA54A];

/// Products the driver's strip class accepts - the rear "Infinity Ring" the
/// official app calls `AcerUSBInfiniteRing Device`.
pub const RING_PRODUCTS: &[u16] = &[0xA20A, 0xA21A, 0xA55A];

/// Usage page of the vendor collection that takes the frames. Each device
/// exposes several HID interfaces, and only this one accepts a feature
/// report: on the PH18-73 the logo's interface 0 and the strip's interface 0
/// answer `HIDIOCSFEATURE` with the report length, while their other
/// interfaces answer `-1` (EINVAL) for the same bytes. The interface whose
/// descriptor opens `06 01 ff` is the writable one; its collection is
/// Usage Page `0xFF01`, Usage `0x01`, a 64-byte input report, a 64-byte
/// output report and an 8-byte feature report.
pub const VENDOR_USAGE_PAGE: u16 = 0xFF01;

/// Bytes of a feature report as the device counts them, report ID excluded.
pub const FEATURE_LEN: usize = 8;
/// Bytes as they go through `HIDIOCSFEATURE`: a leading report ID (always 0)
/// and [`FEATURE_LEN`].
pub const WIRE_LEN: usize = FEATURE_LEN + 1;

/// Sub-field of the effect report's byte 3: the per-zone slot the frame
/// addresses. `0x05` is what the vendor capture carries for the strip's
/// zones, and the device stores one slot per zone.
pub const ZONE_SLOT: u8 = 0x05;

/// The ring's zones on the PH18-73: the slots known to affect the visible
/// light. Writing every candidate slot shows the controller accepting nine
/// of them - `0x00`-`0x07` plus `0x4F`, each in its own place, measured
/// 2026-12-04 - but acceptance and storage are not appearance: which of those
/// slots are further segments of this ring, another light on the same chip, or
/// nothing physical at all has not been read off the machine. Until someone
/// does, only the three known to light are written - leaving a segment dark is
/// a visible bug, but writing a slot that belongs to a different device is
/// worse.
pub const ZONES: [u8; 3] = [0x00, 0x01, 0x02];

/// Byte 7 of every frame: the complement of the sum of bytes 0..6, the same
/// rule the Sunrex keyboards of this generation use.
///
/// Not the rule the Windows driver uses. Its own frames (see
/// `PH18-73-FINDINGS.md` §12) compute the complement over bytes 0..6 with the
/// *brightness byte excluded*, and address the ring with slot `0x01` where the
/// frames here - and the ones observed working on the machine - use `0x05`.
/// The two rules coincide whenever brightness is 0, which is every `Off` frame
/// in this module, and the device stores and acts on both kinds: it does not
/// verify the checksum. Changing these frames to the driver's byte-exact form
/// would be defensible on provenance alone, but it has not been run on
/// hardware, so what is shipped stays what was watched working.
pub fn checksum(head: &[u8; 7]) -> u8 {
    !head.iter().fold(0u8, |acc, byte| acc.wrapping_add(*byte))
}

/// `head` with its checksum appended.
fn sealed(head: [u8; 7]) -> [u8; FEATURE_LEN] {
    let mut report = [0u8; FEATURE_LEN];
    report[..7].copy_from_slice(&head);
    report[7] = checksum(&head);
    report
}

/// An effect on one zone: `08 05 <zone> 05 <brightness> <effect> 01 CK`.
///
/// A colour write alone cannot stop the strip - it runs an effect inside its
/// own controller - this report is what does. Measured: brightness 0 with
/// effect [`StripEffect::Off`] goes dark, and the same report with
/// [`StripEffect::Static`] holds a single colour.
pub fn effect_frame(zone: u8, brightness: u8, effect: StripEffect) -> [u8; FEATURE_LEN] {
    sealed([
        0x08,
        0x05,
        zone,
        ZONE_SLOT,
        brightness.min(100),
        effect.wire_id(),
        0x01,
    ])
}

/// A zone's own brightness: `08 00 <zone> 05 <percent> <effect> 01 CK`.
/// Sent before the colour so a dim zone does not flash at full brightness.
pub fn zone_brightness_frame(zone: u8, percent: u8, effect: StripEffect) -> [u8; FEATURE_LEN] {
    sealed([
        0x08,
        0x00,
        zone,
        ZONE_SLOT,
        percent.min(100),
        effect.wire_id(),
        0x01,
    ])
}

/// The colour a zone shows: `14 <zone> <slot> R G B 00 CK`, with red, green
/// and blue in bytes 3, 4 and 5. Measured by elimination on the PH18-73's
/// keyboard of the same generation: 255 in byte 3 gave red, byte 4 green,
/// byte 5 blue, and byte 6 did nothing at any value.
pub fn colour_frame(zone: u8, slot: u8, red: u8, green: u8, blue: u8) -> [u8; FEATURE_LEN] {
    sealed([0x14, zone, slot, red, green, blue, 0x00])
}

/// The strip's colour slot, as the vendor capture carries it.
pub const COLOUR_SLOT: u8 = 0x05;

/// What the strip shows. The ids are the official app's own `SupportedEffect`
/// numbering from the 5.1.532 bundle, and Off is the app's `MAG_OFF`. Only
/// [`StripEffect::Static`] and [`StripEffect::Off`] were watched on real
/// hardware; the rest are accepted and stored by the device (the write is
/// echoed back by `HIDIOCGFEATURE`) but their movement has not been told
/// apart by eye, so an app should not offer them as confirmed.
///
/// Worth knowing before extending this table: the same app, on this machine,
/// reports the light's own effect set in a *different* vocabulary - four
/// dynamic effects (`Dazzling`, `Firework`, `Garden`, `RowWave`) over
/// `lamp_count: 36`, sent through a separate layer with an `fps` parameter and
/// its own `USER_DYNAMIC_EFFECT` numbering (`RowWave=8`, `Firework=9`,
/// `Garden=17`, `Dazzling=19`). Those are not codes in this table: this one is
/// what a scenario record stores, the other is what the vendor's lighting
/// service puts on the lamps. Both, with the log lines they came from, are in
/// `PH18-73-FINDINGS.md`. The driver itself keeps a *fourth* numbering again
/// (`STATIC=0x01`, `OFF=0x10`, `DAZZLING=0x0a`), transcribed in §11 of that
/// file - none of the three or four should be assumed equal to another, and
/// only two bytes have ever been watched doing something on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StripEffect {
    Static,
    Breathing,
    Wave,
    Snake,
    Ripple,
    Neon,
    Rainbow,
    Lightning,
    Stack,
    MotionPoint,
    SnakeRainbow,
    ZoomIn,
    Off,
}

impl StripEffect {
    pub fn wire_id(self) -> u8 {
        match self {
            Self::Static => 0x00,
            Self::Breathing => 0x01,
            Self::Wave => 0x02,
            Self::Snake => 0x03,
            Self::Ripple => 0x04,
            Self::Neon => 0x05,
            Self::Lightning => 0x07,
            Self::Rainbow => 0x13,
            Self::Stack => 0x16,
            Self::MotionPoint => 0x17,
            Self::SnakeRainbow => 0x1A,
            Self::ZoomIn => 0x1B,
            Self::Off => 0x40,
        }
    }

    /// The id as the official app names it, for the diagnostics report.
    pub fn vendor_name(self) -> &'static str {
        match self {
            Self::Static => "STATIC",
            Self::Breathing => "BREATHING",
            Self::Wave => "WAVE",
            Self::Snake => "SNAKE",
            Self::Ripple => "RIPPLE",
            Self::Neon => "NEON",
            Self::Rainbow => "RAINBOW",
            Self::Lightning => "LIGHTNING",
            Self::Stack => "STACK",
            Self::MotionPoint => "MOTION_POINT",
            Self::SnakeRainbow => "SNAKE_RAINBOW",
            Self::ZoomIn => "ZOOM_IN",
            Self::Off => "MAG_OFF",
        }
    }
}

/// Reports in one [`strip_command`]: four per zone.
pub const ZONE_FRAMES: usize = ZONES.len() * 4;

/// Everything one strip setting needs, in the order it goes out: per zone,
/// its brightness, its colour in both slots the device keeps, then the effect
/// that shows it. Brightness comes first so a dim zone never flashes at the
/// previous level.
///
/// Both colour slots (`0x00` and [`COLOUR_SLOT`]) are written because which of
/// them the strip renders has not been told apart: the device stores a slot
/// per zone and answers a read with the last frame written, so one read
/// cannot say which of the two is showing. This is the sequence a PH18-73 has
/// been running with since 2026-11-28, and the report whose bytes the device
/// echoed back is the last one of each zone.
///
/// Shared by the GUI (the Lighting page) and the hotkey service (the replay at
/// login and on resume) so both put the same bytes on the same node.
pub fn strip_command(
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> [[u8; FEATURE_LEN]; ZONE_FRAMES] {
    let (red, green, blue) = color;
    let mut frames = [[0u8; FEATURE_LEN]; ZONE_FRAMES];
    for (slot, zone) in ZONES.iter().enumerate() {
        frames[slot * 4] = zone_brightness_frame(*zone, brightness, effect);
        frames[slot * 4 + 1] = colour_frame(*zone, 0x00, red, green, blue);
        frames[slot * 4 + 2] = colour_frame(*zone, COLOUR_SLOT, red, green, blue);
        frames[slot * 4 + 3] = effect_frame(*zone, brightness, effect);
    }
    frames
}

/// The strip's effect by the name the app's config record carries for it.
///
/// The hotkey service reads `config.json` rather than the GUI's enum, so the
/// spelling of a mode is the boundary between the two. `Strobe` and `Scanner`
/// are absent on purpose: this numbering has no spelling for them, and a mode
/// that cannot be named here is not offered on the strip's page either (the
/// GUI has a test that keeps the two lists agreeing).
pub fn effect_named(mode: &str) -> Option<StripEffect> {
    Some(match mode {
        "Static" => StripEffect::Static,
        "Breathing" => StripEffect::Breathing,
        "Wave" => StripEffect::Wave,
        "Snake" => StripEffect::Snake,
        "Ripple" => StripEffect::Ripple,
        "Neon" => StripEffect::Neon,
        "Rainbow" => StripEffect::Rainbow,
        "Lightning" => StripEffect::Lightning,
        "Stack" => StripEffect::Stack,
        "MotionPoint" => StripEffect::MotionPoint,
        "SnakeRainbow" => StripEffect::SnakeRainbow,
        "ZoomIn" => StripEffect::ZoomIn,
        "Off" => StripEffect::Off,
        _ => return None,
    })
}

/// Whether a read-back slot agrees with the frame that was just written.
/// The device answers with the last frame it accepted for the zone the frame
/// addressed, checksum included, so this is an attestation that the write
/// landed on a device that speaks this grammar - the check that turns "the
/// ioctl returned the length" into "the strip was told". A node that refuses
/// the report never gets here: its write fails with `EINVAL`.
pub fn read_back_matches(written: &[u8; FEATURE_LEN], read: &[u8]) -> bool {
    // `HIDIOCGFEATURE` hands back the report ID first; some kernels return
    // the buffer without it, so accept either layout.
    if read.len() >= FEATURE_LEN && read[..FEATURE_LEN] == *written {
        return true;
    }
    read.len() >= WIRE_LEN && read[1..WIRE_LEN] == *written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_and_the_strip_are_different_devices() {
        // The driver's two classes must not overlap, or the lookup that
        // picks one light picks a device it cannot address.
        for product in RING_PRODUCTS {
            assert!(!LOGO_PRODUCTS.contains(product), "{product:#06x} in both");
        }
        for product in LOGO_PRODUCTS {
            assert!(!RING_PRODUCTS.contains(product), "{product:#06x} in both");
        }
        // Both real devices of a PH18-73 are covered, one per class.
        assert!(LOGO_PRODUCTS.contains(&0xA01A));
        assert!(RING_PRODUCTS.contains(&0xA21A));
    }

    #[test]
    fn the_effect_frame_is_the_one_the_strip_echoes() {
        // Written to /dev/hidraw5 (the strip's interface 0) on a PH18-73 on
        // 2026-12-04, then read back as `00 08 05 02 05 00 40 01 aa`.
        let frame = effect_frame(0x02, 0, StripEffect::Off);
        assert_eq!(frame, [0x08, 0x05, 0x02, 0x05, 0x00, 0x40, 0x01, 0xAA]);
        let echoed = [0x00, 0x08, 0x05, 0x02, 0x05, 0x00, 0x40, 0x01, 0xAA];
        assert!(read_back_matches(&frame, &echoed));
    }

    #[test]
    fn the_checksum_is_the_complement_of_bytes_zero_to_six() {
        // The cyan colour the vendor capture carries: `14 01 05 00 ae c7 02`
        // sealed as `6e` (the sum wraps: 0x191 -> 0x91, complement 0x6E).
        assert_eq!(checksum(&[0x14, 0x01, 0x05, 0x00, 0xAE, 0xC7, 0x02]), 0x6E);
        // What this module's own builder sends: the same triple with a zero
        // tail byte, which is the frame measured to light the strip.
        let colour = colour_frame(0x01, 0x05, 0x00, 0xAE, 0xC7);
        assert_eq!(colour, [0x14, 0x01, 0x05, 0x00, 0xAE, 0xC7, 0x00, 0x70]);
    }

    #[test]
    fn static_and_off_are_the_vendor_numbering() {
        assert_eq!(StripEffect::Static.wire_id(), 0x00);
        assert_eq!(StripEffect::Off.wire_id(), 0x40);
        assert_eq!(StripEffect::Off.vendor_name(), "MAG_OFF");
    }

    #[test]
    fn every_named_effect_resolves_and_two_are_deliberately_absent() {
        for mode in [
            "Static",
            "Breathing",
            "Wave",
            "Snake",
            "Ripple",
            "Neon",
            "Rainbow",
            "Lightning",
            "Stack",
            "MotionPoint",
            "SnakeRainbow",
            "ZoomIn",
            "Off",
        ] {
            assert!(effect_named(mode).is_some(), "{mode} must resolve");
        }
        // The two WMI-only modes: naming them here would put a button on the
        // page whose frame the strip only stores.
        assert_eq!(effect_named("Strobe"), None);
        assert_eq!(effect_named("Scanner"), None);
        assert_eq!(effect_named(""), None);
    }

    #[test]
    fn brightness_is_clamped_before_it_is_sealed() {
        // 255 would wrap the device's own field; the UI sends a percent.
        let frame = effect_frame(0x00, 255, StripEffect::Static);
        assert_eq!(frame[4], 100);
    }

    #[test]
    fn a_read_back_without_the_report_id_also_counts() {
        let frame = effect_frame(0x00, 0, StripEffect::Off);
        assert!(read_back_matches(&frame, &frame));
        assert!(!read_back_matches(
            &frame,
            &[0x08, 0x05, 0x01, 0x05, 0x00, 0x40, 0x01, 0xAD]
        ));
    }
}

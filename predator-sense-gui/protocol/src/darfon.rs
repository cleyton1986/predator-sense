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
//! The two codes that visibly changed the strip - `0x00` for a held colour
//! and `0x40` (the Electron bundle's `MAG_OFF`) for dark - stay in
//! [`StripEffect`] as watched bytes. Everything else in that enum uses the ids
//! the *device's own controller class* registers, recovered from
//! `DarfonUSBController.dll` and transcribed in [`RING_EFFECTS`]; the two
//! numberings are not the same, and neither is the app's scenario enum. See
//! [`StripEffect`] for which byte came from where.

/// USB vendor of both Darfon lighting devices.
pub const VENDOR: u16 = 0x0D62;

/// Products the driver's logo class accepts. `BA51` is the original chip
/// (issue #26's `0d62:ba51`); the rest are later revisions of it.
pub const LOGO_PRODUCTS: &[u16] = &[0xBA51, 0xA00A, 0xA01A, 0xA54A];

/// Products the driver's strip class accepts - the rear "Infinity Ring" the
/// official app calls `AcerUSBInfiniteRing Device`.
pub const RING_PRODUCTS: &[u16] = &[0xA20A, 0xA21A, 0xA55A];

/// The logo-chip products measured to answer the strip grammar at all.
///
/// Only `A01A` has been probed: its whole-bar selector lights the rear bar, and
/// the same chip carries the lid logo (findings §23). The other logo ids are
/// known only as logo devices, and writing bar frames at a logo-only chip is not
/// a no-op there - `14 01 …` on that class of device is a **per-lamp colour
/// frame**, so an unmeasured product could repaint its logo rather than stay
/// dark. A bar address therefore names a chip *and* a product set this was seen
/// on, never "whatever the logo lookup finds".
pub const BAR_CAPABLE_LOGO_PRODUCTS: &[u16] = &[0xA01A];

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

/// Byte 7 of every frame: the complement of the sum of bytes 0..6, the same
/// rule the Sunrex keyboards of this generation use.
///
/// Not the rule the Windows driver uses. Its own frames (see
/// `docs/PH18-73-FINDINGS.md` §12) compute the complement over bytes 0..6 with the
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

/// [`effect_frame`] with the sub-slot the vendor's captured frames use
/// (`09` rather than the `05` this app writes).
pub fn effect_frame_at_slot(zone: u8, slot: u8, brightness: u8, effect: StripEffect) -> [u8; FEATURE_LEN] {
    sealed([0x08, 0x05, zone, slot, brightness.min(100), effect.wire_id(), 0x01])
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

/// The mode byte the chip **whose lamps are being written** understands.
///
/// Measured on a PH18-73 (findings §34), scoring each write on the rear strip
/// itself: an effect report at the whole-bar selector `0x5D` starts a running
/// rainbow whatever mode byte it carries - `0x00` and `0x01` both gave ~186 deg of
/// hue spread along the bar and ignored the colour written with it - while the same
/// report at the lamp zone `0x01` with mode `0x01` held one colour (hue 240, 19 deg
/// of spread) and `0x40` went dark. So the two chips number their effects
/// differently, and a frame built from one chip's table is a defect on the other.
pub fn lamp_mode_id(chip: StripChip, effect: StripEffect) -> u8 {
    match chip {
        StripChip::Strip => effect.wire_id(),
        // On the logo chip only `Static` and `Off` are delivered to the lamps; the
        // animated bytes live behind the `0x5D` effect selector, which takes the
        // whole group (bar and logo) into an effect that ignores the colour.
        StripChip::Logo => match effect {
            StripEffect::Off => 0x40,
            _ => 0x01,
        },
    }
}

/// [`effect_frame`] with the mode byte chosen by [`lamp_mode_id`].
pub fn effect_frame_mode(zone: u8, brightness: u8, mode: u8) -> [u8; FEATURE_LEN] {
    sealed([0x08, 0x05, zone, ZONE_SLOT, brightness.min(100), mode, 0x01])
}

/// [`zone_brightness_frame`] with the mode byte chosen by [`lamp_mode_id`].
pub fn zone_brightness_frame_mode(zone: u8, percent: u8, mode: u8) -> [u8; FEATURE_LEN] {
    sealed([0x08, 0x00, zone, ZONE_SLOT, percent.min(100), mode, 0x01])
}

/// The strip's colour slot, as the vendor capture carries it.
pub const COLOUR_SLOT: u8 = 0x05;

/// What the strip shows.
///
/// Two provenances, deliberately kept apart, because the vendor ships three
/// incompatible numberings for these names and only two bytes have ever been
/// watched doing something on this machine:
///
/// - [`EffectProvenance::Watched`] - the byte written to a PH18-73 and read
///   back from the device, and seen to change the light. `Static` (`0x00`) and
///   `Off` (`0x40`, the Electron bundle's `MAG_OFF`) - and only those two.
///   `Snake` used to be listed here on the strength of one 0.4 s sample window;
///   under the arm-against-arm design (90-frame windows, static as the control,
///   on a strip whose write raised its band by 41 luminance units and lit
///   10,000+ px) no mode byte moved beyond the static arm, so no *animation*
///   byte has been watched. Findings §23 retracts §22's claim.
/// - [`EffectProvenance::AppModeTable`] - a number from the official app's own
///   mode table, as used in its captured frames on this chassis
///   (`AcerUSBInfiniteRingClassInstance`) is kept in [`RING_EFFECTS`] for what
///   it records about the class, but the numbers in its mode column were read
///   as zones by mistake in an earlier revision of this file (see [`StripEffect`]).
///
/// The point of [`RING_EFFECTS`] is that the scenario numbering is *not* the
/// numbering this chip's class uses: the ring's `SNAKE` is `0x57` where the
/// logo's and the keyboard's are `0x03`, and the ring has no `WAVE`, `NEON`,
/// `RAINBOW`, `STACK` or `ZOOM_IN` at all - it has `ROWWAVE`, `RAINDROP`,
/// `FIREBALL`, `RACING`, `PINGPONG`, `SWIPING`, `SPROUTING`, `DISCO` and
/// `DAZZLING`. Taking a code from the wrong table is how a light bar page ends
/// up storing a frame the device echoes back and renders as something else -
/// acceptance is not appearance, see [`read_back_matches`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
/// A mode byte for the strip chip's effect frame
/// (`08 05 <zone> 05 <percent> <mode> 01 ck`).
///
/// **This table was wrong before, and the correction is worth reading.** The
/// earlier version took its values from the effect records registered by
/// `DarfonUSBController.dll`'s infinite-ring class — `SNAKE 0x57`,
/// `RIPPLE 0x58`, `ROWWAVE 0x5D` — and put them in the mode byte. The official
/// app's own captured traffic on this chassis says otherwise:
///
/// ```text
/// 08 05 01 09 64 00 01 83     zone 01, sub-slot 09, 100 %, mode 00
/// 08 05 02 05 64 08 01 7e     zone 02, sub-slot 05, 100 %, mode 08
/// 08 05 5d 05 64 08 01 23     zone 5d,                100 %, mode 08
/// 14 5d 00 00 ae c7 02 17     colour frame, zone 5d
/// ```
///
/// `5d` sits in the **zone** position there, not the mode position — so at
/// least that one class id is a zone selector (a whole-bar group), and the mode
/// byte carries the small numbers this table now uses: the same numbering the
/// app's own light-bar modes already have (`Snake = 0x08`, `Wave = 0x04`, …).
/// No mode byte has been seen animating the bar (findings §23), so the app
/// writes only `Static` and `Off` ([`StripEffect::shown`]).
pub enum StripEffect {
    /// `0x00` — watched: the strip holds one colour.
    Static,
    Breathing,
    Neon,
    Rainbow,
    Wave,
    Ripple,
    Scanner,
    Strobe,
    /// `0x08` — the mode the vendor's captured frames carry. Not seen animating
    /// (findings §23).
    Snake,
    SnakeRainbow,
    Lightning,
    Stack,
    MotionPoint,
    ZoomIn,
    /// `0x40` — watched: the strip goes dark. The scenario enum calls this byte
    /// `MAG_OFF`; the driver's class registers `OFF` as `0x10`, which was not
    /// watched here.
    Off,
}

/// Where a [`StripEffect`]'s wire byte comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProvenance {
    /// Written to a real PH18-73 and seen on the light.
    Watched,
    /// The numbering the official app's own mode table and captured frames use;
    /// not individually watched on this chassis.
    AppModeTable,
}

impl StripEffect {
    /// What the app writes for this effect. No mode byte has been seen moving
    /// the bar, so everything but `Off` goes out as `Static`.
    pub fn shown(self) -> Self {
        match self {
            Self::Off => Self::Off,
            _ => Self::Static,
        }
    }

    pub fn wire_id(self) -> u8 {
        match self {
            Self::Static => 0x00,
            Self::Breathing => 0x01,
            Self::Neon => 0x02,
            Self::Rainbow => 0x03,
            Self::Wave => 0x04,
            Self::Ripple => 0x05,
            Self::Scanner => 0x06,
            Self::Strobe => 0x07,
            Self::Snake => 0x08,
            Self::SnakeRainbow => 0x09,
            Self::Lightning => 0x0a,
            Self::Stack => 0x0b,
            Self::MotionPoint => 0x0c,
            Self::ZoomIn => 0x0d,
            Self::Off => 0x40,
        }
    }

    pub fn provenance(self) -> EffectProvenance {
        match self {
            Self::Static | Self::Off => EffectProvenance::Watched,
            _ => EffectProvenance::AppModeTable,
        }
    }

    /// The name the numbering's own source registers it under. `0x40` is the
    /// scenario enum's `MAG_OFF`, not the driver class's `OFF = 0x10`.
    pub fn vendor_name(self) -> &'static str {
        match self {
            Self::Static => "STATIC",
            Self::Breathing => "BREATHING",
            Self::Neon => "NEON",
            Self::Rainbow => "RAINBOW",
            Self::Wave => "WAVE",
            Self::Ripple => "RIPPLE",
            Self::Scanner => "RAIN_DROP",
            Self::Strobe => "STROBE",
            Self::Snake => "SNAKE",
            Self::SnakeRainbow => "SNAKE_RAINBOW",
            Self::Lightning => "LIGHTNING",
            Self::Stack => "STACK",
            Self::MotionPoint => "MOTION_POINT",
            Self::ZoomIn => "ZOOM_IN",
            Self::Off => "MAG_OFF",
        }
    }
}

/// Which light on the strip chip a write is addressed to.
///
/// Which Darfon chip an address lives on.
///
/// This is not a detail: a feature report goes to one node, so a light is a
/// *chip and a zone* together. Measured on a PH18-73 (findings §23) by writing
/// one address one colour and watching the chassis: the front strip and hand
/// rest answer on `0d62:a21a` (7,124 px of the frame responding to a red write
/// there, against the room's own 129 px of drift), while the bar along the rear
/// edge answers on `0d62:a01a` — the product the app's own table classes as a
/// **logo** (`LOGO_PRODUCTS`), which is the same chip the lid logo lives on.
/// Writing zone addresses to the wrong chip produces nothing: the strip chip's
/// `0x00` and `0x02` measured at floor level (98-387 px, no cluster) at full
/// brightness in two slots each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripChip {
    /// The strip device: `0d62:a21a` and its class siblings.
    Strip,
    /// The logo device: `0d62:a01a` and its class siblings, which on this
    /// chassis also carries the rear bar.
    Logo,
}

impl StripChip {
    /// The products a **bar** address is honoured on - narrower than the class
    /// a device belongs to, because the bar grammar has only been measured on
    /// one logo product ([`BAR_CAPABLE_LOGO_PRODUCTS`]).
    pub fn products(self) -> &'static [u16] {
        match self {
            Self::Strip => RING_PRODUCTS,
            Self::Logo => BAR_CAPABLE_LOGO_PRODUCTS,
        }
    }
}

/// Measured on a PH18-73 by painting one address one colour and watching the
/// chassis (findings §21, §23). On the strip chip, zone `0x01` is the **front
/// strip and the hand rest together** — red, green and blue all follow the
/// write, and the off frame darkens it. On the logo chip, only the whole-bar
/// selector `0x5D` drives the rear bar: the zone numbers `0x00`, `0x01`, `0x02`
/// produced no measurable response there, and `14 01 …` on that chip is the
/// *logo's* per-lamp colour frame (report `0x14`, lamp in byte 3), so a write
/// aimed at "zone 01" repaints a logo lamp instead — which is exactly what a
/// probe on 2026-12-05 observed at the logo's position in the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripLight {
    FrontStrip,
    RearBar,
    /// Every light this chassis answers: the two physical bars together.
    All,
}

impl StripLight {
    /// Whether a write to this light also repaints the lid logo: the rear bar
    /// and the logo are one lamp group on the logo chip.
    pub fn touches_logo(self) -> bool {
        self.addresses()
            .iter()
            .any(|(chip, _)| *chip == StripChip::Logo)
    }

    /// The `(chip, zone)` addresses this light is written on.
    pub fn addresses(self) -> &'static [(StripChip, u8)] {
        match self {
            Self::FrontStrip => &[(StripChip::Strip, 0x01)],
            Self::RearBar => &[(StripChip::Logo, LAMP_ZONE)],
            Self::All => &[
                (StripChip::Strip, 0x01),
                (StripChip::Logo, LAMP_ZONE),
            ],
        }
    }
}

/// The stored "which bar" numbers, shared by the GUI's `LightBarState` and the
/// installer's replay: a config contract between two crates, so the numbers live
/// where both can see them rather than being written out twice.
pub const STRIP_SELECT_BOTH: u8 = 0;
pub const STRIP_SELECT_FRONT: u8 = 1;
pub const STRIP_SELECT_REAR: u8 = 2;

/// The selector the vendor's own captured frames use for "every segment of this
/// chip's bar" (`08 05 5d 05 64 08 01`). Both Darfon chips have one; on the
/// strip chip it lights the same front region as zone `0x01`.
///
/// **On the logo chip this is not a colour address.** Scored on the strip itself
/// (findings §34), an effect frame at `0x5D` starts a running rainbow - ~186 deg of
/// hue spread along the bar, at mode `0x00` and at `0x01` alike, and the colour
/// written with it is ignored - while the lamp zone `0x01` holds a single colour.
/// It is kept here because it is what the vendor's captures contain, not because
/// the page writes it for a colour.
pub const WHOLE_BAR: u8 = 0x5D;

/// The zone that carries the **lamps** on both Darfon chips: `0x01`. Writing a
/// colour and an effect frame here is what paints the front strip on the strip
/// chip and the rear strip (together with the lid logo, whose lamps live in the
/// same zone on the logo chip) on a PH18-73.
pub const LAMP_ZONE: u8 = 0x01;



/// One entry of a controller class's effect registration: the name the vendor
/// driver compares, the id it stores in the first dword of the record, and the
/// flags word next to it. The trailing fields of each record (`0x64` = 100,
/// `0x5` and `0x3` on some classes) are per-effect parameter limits - a
/// percent or a step count - and are not interpreted here, because what they
/// bound was not established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectRecord {
    pub name: &'static str,
    pub id: u8,
    pub flags: u8,
}

/// The `AcerUSBInfiniteRing` class's table - the driver's name for the class
/// bound to the `a2xx` products, which on a PH18-73 is the chip carrying the
/// front strip and hand rest (§21), not the rear bar (§23).
/// Read out of the class registration in `DarfonUSBController.dll` 5.1.532
/// (records built at `0x18000c029`-`0x18000e200`, name string, then id and
/// flags; see `docs/PH18-73-FINDINGS.md` §11). `OPMODE`, `LightShow`, `Direct` and
/// `SPROUTING`/`DISCO` are listed because the class registers them; that a
/// name is in this table is not a claim that it is a good idea to put a button
/// on it - `Direct 0xff` and `LightShow 0xee` are mode-of-operation entries in
/// the vendor's own vocabulary.
pub const RING_EFFECTS: &[EffectRecord] = &[
    EffectRecord { name: "STATIC", id: 0x01, flags: 0xD1 },
    EffectRecord { name: "BREATHING", id: 0x02, flags: 0xD1 },
    EffectRecord { name: "DAZZLING", id: 0x0A, flags: 0xD7 },
    EffectRecord { name: "OFF", id: 0x10, flags: 0x01 },
    EffectRecord { name: "OPMODE", id: 0x22, flags: 0x51 },
    EffectRecord { name: "SNAKE", id: 0x57, flags: 0xD3 },
    EffectRecord { name: "RIPPLE", id: 0x58, flags: 0xD7 },
    EffectRecord { name: "RAINDROP", id: 0x59, flags: 0xD7 },
    EffectRecord { name: "FIREBALL", id: 0x5B, flags: 0xD7 },
    EffectRecord { name: "ROWWAVE", id: 0x5D, flags: 0xD7 },
    EffectRecord { name: "RACING", id: 0x5E, flags: 0xD7 },
    EffectRecord { name: "PINGPONG", id: 0x5F, flags: 0xD7 },
    EffectRecord { name: "SWIPING", id: 0x61, flags: 0xD7 },
    EffectRecord { name: "SPROUTING", id: 0x62, flags: 0xD7 },
    EffectRecord { name: "DISCO", id: 0x63, flags: 0xD7 },
    EffectRecord { name: "LightShow", id: 0xEE, flags: 0xD7 },
    EffectRecord { name: "Direct", id: 0xFF, flags: 0x30 },
];

/// The `AcerUSBLightBar` class's table. It registers the same ids as the ring
/// for the names they share, which is why the two devices are two lights with
/// one vocabulary rather than one light.
pub const LIGHT_BAR_EFFECTS: &[EffectRecord] = &[
    EffectRecord { name: "STATIC", id: 0x01, flags: 0xD1 },
    EffectRecord { name: "BREATHING", id: 0x02, flags: 0xD1 },
    EffectRecord { name: "OFF", id: 0x10, flags: 0x01 },
    EffectRecord { name: "SNAKE", id: 0x57, flags: 0xD3 },
    EffectRecord { name: "RIPPLE", id: 0x58, flags: 0xD7 },
    EffectRecord { name: "RAINDROP", id: 0x59, flags: 0xD7 },
    EffectRecord { name: "FIREBALL", id: 0x5B, flags: 0xD7 },
    EffectRecord { name: "ROWWAVE", id: 0x5D, flags: 0xD7 },
    EffectRecord { name: "RACING", id: 0x5E, flags: 0xD7 },
    EffectRecord { name: "PINGPONG", id: 0x5F, flags: 0xD7 },
    EffectRecord { name: "SWIPING", id: 0x61, flags: 0xD7 },
    EffectRecord { name: "Direct", id: 0xFF, flags: 0x30 },
];

/// The `AcerUSBLogo` class's table - the lid cover logo. Kept here because it
/// is the counter-example: the same *names* carry different ids per class
/// (`SNAKE 0x03` here against `0x57` on the ring), and it registers effects
/// the rear devices do not (`SNOW`, `HEARTBEAT`, `WAVE`, `NEON`).
pub const LOGO_EFFECTS: &[EffectRecord] = &[
    EffectRecord { name: "STATIC", id: 0x01, flags: 0xD1 },
    EffectRecord { name: "BREATHING", id: 0x02, flags: 0xD1 },
    EffectRecord { name: "SNAKE", id: 0x03, flags: 0xD3 },
    EffectRecord { name: "WAVE", id: 0x04, flags: 0x97 },
    EffectRecord { name: "NEON", id: 0x05, flags: 0x91 },
    EffectRecord { name: "SWIPING", id: 0x07, flags: 0xD7 },
    EffectRecord { name: "OFF", id: 0x10, flags: 0x01 },
    EffectRecord { name: "OPMODE", id: 0x22, flags: 0x51 },
    EffectRecord { name: "SNOW", id: 0x28, flags: 0x51 },
    EffectRecord { name: "HEARTBEAT", id: 0x29, flags: 0x51 },
    EffectRecord { name: "FIREBALL", id: 0x5B, flags: 0x51 },
    EffectRecord { name: "LightShow", id: 0xEE, flags: 0xD7 },
    EffectRecord { name: "Direct", id: 0xFF, flags: 0x30 },
];

/// The id the ring's own class registers `name` under, if it registers it.
pub fn ring_effect_id(name: &str) -> Option<u8> {
    RING_EFFECTS.iter().find(|e| e.name == name).map(|e| e.id)
}

/// Byte 7 of a frame the way the Windows driver computes it: the complement of
/// bytes 0..6 with **byte 4 left out**. Both of the driver's ring frames obey
/// it exactly - `08 05 01 01 32 01 00 ef` (sum without 0x32 is 0x10) and
/// `14 00 05 00 32 01 00 e5` (sum without 0x32 is 0x1A) - while the frames
/// captured from the app's own bundle use [`checksum`], which includes it. The
/// device verifies neither: it stored and echoed both kinds. So each frame
/// carries the checksum of the source it came from, and nothing mixes them.
pub fn driver_checksum(head: &[u8; 7]) -> u8 {
    let mut acc = 0u8;
    for (index, byte) in head.iter().enumerate() {
        if index != 4 {
            acc = acc.wrapping_add(*byte);
        }
    }
    !acc
}


/// The cover logo's separately addressed lamps. The profile that ships with
/// the official app describes `AcerUSBLogo Device` as **three LEDs with three
/// different colours**, and the logo class in the driver sends one colour
/// report per lamp index - so one colour for the whole logo is the app's
/// simplification, not the device's limit.
pub const LOGO_LAMPS: [u8; 3] = [0x01, 0x02, 0x03];

/// The mode byte the logo class registers for dark (`OFF` in
/// [`LOGO_EFFECTS`]).
pub const LOGO_MODE_OFF: u8 = 0x10;

/// The logo's mode report as its class builds it: `08 01 <mode> 05
/// <brightness> 01 00 CK`.
///
/// Read off the builder at `0x180002020`: the template constants land at
/// `[rbp-0x30]` (`mov DWORD PTR [rbp-0x30],0x5010108` → `08 01 01 05`), the
/// variable byte at `[rbp-0x2c]` is the function's fourth argument, and the
/// tail is written as `not(that argument + 0x10)` at
/// `0x18000206c`-`0x180002089`. The slot order is not a guess: this is the same
/// frame family as the ring's `08 05 01 01 32 01 00 ef` from §12, whose tail is
/// `!(sum of the other six bytes)` = `!0x10` = `0xEF`, and whose byte 4 is the
/// percent (`0x32` = 50). Here the same position is the only variable byte, and
/// `0x10` is again the sum of the six fixed bytes - so byte 4 is the
/// **brightness**, not the mode, and passing an effect id there would set the
/// lamp to 1-16 %. The mode is byte 2: `01` in the class's own default template,
/// which is `STATIC` in [`LOGO_EFFECTS`].
pub fn logo_mode_frame(mode: u8, brightness: u8) -> [u8; FEATURE_LEN] {
    let head = [0x08, 0x01, mode, 0x05, brightness.min(100), 0x01, 0x00];
    let mut report = [0u8; FEATURE_LEN];
    report[..7].copy_from_slice(&head);
    report[7] = driver_checksum(&head);
    report
}

/// One lamp's colour: `14 01 <lamp> R G B 03 CK`, with the ordinary inclusive
/// checksum - the driver computes it as `!(B + G + R + 0x19)` at
/// `0x18000214b`-`0x18000216d`, and `0x19` is exactly the sum of the four fixed
/// bytes `14 01 <lamp=1> 03`, so the two are the same law.
pub fn logo_lamp_frame(lamp: u8, red: u8, green: u8, blue: u8) -> [u8; FEATURE_LEN] {
    let head = [0x14, 0x01, lamp, red, green, blue, 0x03];
    let mut report = [0u8; FEATURE_LEN];
    report[..7].copy_from_slice(&head);
    report[7] = checksum(&head);
    report
}

/// Reports in one [`logo_command`]: the mode, then one per lamp.
pub const LOGO_FRAMES: usize = 1 + LOGO_LAMPS.len();

/// Everything one logo setting needs, in the order the driver sends it: the
/// mode frame, then one colour frame per lamp. The class waits 50 ms between
/// these reports (`add rax,0x7a120` on the 100 ns clock at `0x180002104`);
/// callerspace already paces its sequence at 15 ms per report.
pub fn logo_command(mode: u8, brightness: u8, color: (u8, u8, u8)) -> Vec<[u8; FEATURE_LEN]> {
    let (red, green, blue) = color;
    let mut frames = Vec::with_capacity(LOGO_FRAMES);
    frames.push(logo_mode_frame(mode, brightness));
    for lamp in LOGO_LAMPS {
        frames.push(logo_lamp_frame(lamp, red, green, blue));
    }
    frames
}

/// Reports in one [`strip_command`]: four per address the light covers.
pub fn frames_for(light: StripLight) -> usize {
    light.addresses().len() * 4
}

/// Every strip setting is written in the one shape that was watched on this
/// chassis: per zone, its brightness, its colour in each of the two slots the
/// device keeps, then the effect frame that shows it. Brightness goes first so
/// a dim zone never flashes at the previous level.
///
/// There used to be a second shape here, sent for the modes whose numbers came
/// from the driver class's registration table (`08 05 <mode> 01 <percent>
/// 01 00 ck`). The official app's captured traffic on this chassis shows those
/// numbers sitting in the **zone** position (`08 05 5d 05 64 08 01`,
/// `14 5d 00 00 ae c7 02`), so there is no second grammar to pair them with —
/// one frame shape, one mode byte, and the light is chosen by zone.
fn strip_frames_for(
    chip: StripChip,
    zone: u8,
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<[u8; FEATURE_LEN]> {
    let (red, green, blue) = color;
    let mode = lamp_mode_id(chip, effect);
    let mut frames = Vec::with_capacity(4);
    frames.push(zone_brightness_frame_mode(zone, brightness, mode));
    frames.push(colour_frame(zone, 0x00, red, green, blue));
    frames.push(colour_frame(zone, COLOUR_SLOT, red, green, blue));
    frames.push(effect_frame_mode(zone, brightness, mode));
    frames
}

/// One chip's share of one strip setting: the reports to put on the node that
/// [`StripChip::products`] names, in the order they go out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripWrite {
    pub chip: StripChip,
    pub frames: Vec<[u8; FEATURE_LEN]>,
}

/// Everything one strip setting needs, grouped by the chip each group goes to.
///
/// Grouping is not decoration: on a PH18-73 the two bars live on two different
/// HID nodes ([`StripChip`]), so a caller that opened one node and wrote every
/// report there would light one bar and silently do nothing to the other —
/// which is what this function used to be, and what the frame counts below
/// would not have caught.
///
/// Shared by the GUI (the Lighting page) and the hotkey service (the replay at
/// login and on resume) so both put the same bytes on the same nodes.
pub fn strip_command(
    light: StripLight,
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<StripWrite> {
    let mut writes: Vec<StripWrite> = Vec::new();
    for (chip, zone) in light.addresses() {
        let frames = strip_frames_for(*chip, *zone, effect, brightness, color);
        match writes.iter_mut().find(|write| write.chip == *chip) {
            Some(write) => write.frames.extend(frames),
            None => writes.push(StripWrite { chip: *chip, frames }),
        }
    }
    writes
}

/// The logo class's mode byte for the name the app's config record carries.
pub fn logo_mode_named(effect: &str) -> Option<u8> {
    Some(match effect {
        "Static" => 0x01,
        "Breathing" => 0x02,
        "Snake" => 0x03,
        "Wave" => 0x04,
        _ => return None,
    })
}

/// The strip's effect by the name the app's config record carries for it.
///
/// The hotkey service reads `config.json` rather than the GUI's enum, so the
/// spelling of a mode is the boundary between the two. A mode with no entry
/// here is a mode the ring's class does not register under that name - the
/// page does not offer it either (the GUI has a test that keeps the two lists
/// agreeing). The names cover the whole app mode table now; `Wave` used to be
/// mapped to a `ROWWAVE` id read out of the driver class, which turned out to
/// be a zone number rather than an effect.
pub fn effect_named(mode: &str) -> Option<StripEffect> {
    Some(match mode {
        "Static" => StripEffect::Static,
        "Breathing" => StripEffect::Breathing,
        "Neon" => StripEffect::Neon,
        "Rainbow" => StripEffect::Rainbow,
        "Wave" => StripEffect::Wave,
        "Ripple" => StripEffect::Ripple,
        "Scanner" => StripEffect::Scanner,
        "Strobe" => StripEffect::Strobe,
        "Snake" => StripEffect::Snake,
        "SnakeRainbow" => StripEffect::SnakeRainbow,
        "Lightning" => StripEffect::Lightning,
        "Stack" => StripEffect::Stack,
        "MotionPoint" => StripEffect::MotionPoint,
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
    fn the_watched_bytes_stay_and_the_rest_are_the_ring_class_ids() {
        // `0x00` and `0x40` are the two bytes this machine was seen to react
        // to; the rest are transcribed from the ring's own class table.
        assert_eq!(StripEffect::Static.wire_id(), 0x00);
        assert_eq!(StripEffect::Off.wire_id(), 0x40);
        assert_eq!(StripEffect::Static.provenance(), EffectProvenance::Watched);
        assert_eq!(StripEffect::Off.provenance(), EffectProvenance::Watched);
        // The driver's own OFF for this class is 0x10, never watched here: the
        // watched byte wins, because going dark is what blanking depends on.
        assert_eq!(ring_effect_id("OFF"), Some(0x10));
        // Which is why `vendor_name` answers with the name of the source the
        // byte came from: `0x40` is the scenario enum's MAG_OFF, and that name
        // is not in the class's table at all.
        assert_eq!(StripEffect::Off.vendor_name(), "MAG_OFF");
        assert_eq!(ring_effect_id("MAG_OFF"), None);
    }

    #[test]
    fn the_mode_bytes_are_the_official_app_table() {
        // The numbering the app's own light-bar table uses, which the captured
        // frames on this chassis confirm: a small mode number, a zone in byte 2.
        assert_eq!(StripEffect::Static.wire_id(), 0x00);
        assert_eq!(StripEffect::Breathing.wire_id(), 0x01);
        assert_eq!(StripEffect::Neon.wire_id(), 0x02);
        assert_eq!(StripEffect::Rainbow.wire_id(), 0x03);
        assert_eq!(StripEffect::Wave.wire_id(), 0x04);
        assert_eq!(StripEffect::Ripple.wire_id(), 0x05);
        assert_eq!(StripEffect::Scanner.wire_id(), 0x06);
        assert_eq!(StripEffect::Strobe.wire_id(), 0x07);
        assert_eq!(StripEffect::Snake.wire_id(), 0x08);
        assert_eq!(StripEffect::SnakeRainbow.wire_id(), 0x09);
        assert_eq!(StripEffect::Lightning.wire_id(), 0x0a);
        assert_eq!(StripEffect::Stack.wire_id(), 0x0b);
        assert_eq!(StripEffect::MotionPoint.wire_id(), 0x0c);
        assert_eq!(StripEffect::ZoomIn.wire_id(), 0x0d);
        assert_eq!(StripEffect::Off.wire_id(), 0x40);
        // Two are watched on hardware (held colour, dark). Every other number
        // lights the bar - measured on both chips - but has never been *seen
        // moving* against a static control, which is what §23 corrected after
        // an earlier revision called `Snake` watched off a 0.4 s window.
        assert_eq!(StripEffect::Snake.provenance(), EffectProvenance::AppModeTable);
        assert_eq!(StripEffect::Wave.provenance(), EffectProvenance::AppModeTable);
    }

    #[test]
    fn the_captured_vendor_frames_decode_to_zone_plus_mode_in_one_shape() {
        // Frames read out of the official app's own USB traffic on this class
        // of machine (`predator-rgb-milkyway.pcapng`), each with the checksum
        // the device was given. They are reproduced here as the builders this
        // module ships: byte 2 is the zone, byte 6 the mode.
        assert_eq!(
            effect_frame(0x5d, 100, StripEffect::Snake),
            [0x08, 0x05, 0x5d, 0x05, 0x64, 0x08, 0x01, 0x23],
            "the vendor's whole-bar snake frame"
        );
        assert_eq!(
            effect_frame(0x02, 100, StripEffect::Snake),
            [0x08, 0x05, 0x02, 0x05, 0x64, 0x08, 0x01, 0x7e]
        );
        // The capture's static frame uses sub-slot `09` in byte 3 where this
        // app writes `05`; both are accepted, and only the watched one is sent.
        assert_eq!(
            effect_frame_at_slot(0x01, 0x09, 100, StripEffect::Static),
            [0x08, 0x05, 0x01, 0x09, 0x64, 0x00, 0x01, 0x83]
        );
    }

    /// The address a frame names, read by opcode: a colour frame carries its
    /// zone at byte 1 (`14 <zone> <slot> …`), while the brightness and effect
    /// frames carry it at byte 2.
    fn zone_of(frame: &[u8; FEATURE_LEN]) -> u8 {
        if frame[0] == 0x14 {
            frame[1]
        } else {
            frame[2]
        }
    }

    #[test]
    fn a_strip_command_covers_exactly_the_light_it_addresses() {
        let all = strip_command(StripLight::All, StripEffect::Off, 0, (0, 0, 0));
        let total: usize = all.iter().map(|write| write.frames.len()).sum();
        assert_eq!(total, frames_for(StripLight::All), "four reports per address");
        assert_eq!(all.len(), 2, "one group per chip, and the two bars sit on two chips");
        assert_eq!(all[0].chip, StripChip::Strip);
        assert_eq!(all[1].chip, StripChip::Logo);
        assert_eq!(
            all[1].frames.last().unwrap(),
            &effect_frame_mode(LAMP_ZONE, 0, 0x40),
            "the sequence still ends with the frame the device echoed"
        );

        // The front strip is one zone on one chip, so four reports - and none
        // of them may touch the other bar's address, which is the point of the
        // split.
        let front = strip_command(StripLight::FrontStrip, StripEffect::Snake, 80, (0, 0x80, 0));
        assert_eq!(front.len(), 1);
        assert_eq!(front[0].chip, StripChip::Strip);
        let zones_touched: Vec<u8> = front[0].frames.iter().map(zone_of).collect();
        assert!(zones_touched.iter().all(|z| *z == 0x01), "{zones_touched:?}");

        let rear = strip_command(StripLight::RearBar, StripEffect::Snake, 80, (0, 0x80, 0));
        assert_eq!(rear.len(), 1);
        assert_eq!(rear[0].chip, StripChip::Logo);
        let rear_zones: Vec<u8> = rear[0].frames.iter().map(zone_of).collect();
        assert!(rear_zones.iter().all(|z| *z == LAMP_ZONE), "{rear_zones:?}");
        // The two bars share the zone number `0x01` - they are separated by the
        // chip the group is written on, which is why `StripWrite` carries it.
        // Writing the front chip's lamp zone can therefore never reach the rear
        // strip, and the reverse: `strip_chip_node(Logo)` opens the other node.
        let modes: Vec<u8> = rear[0]
            .frames
            .iter()
            .filter(|f| f[0] == 0x08)
            .map(|f| f[5])
            .collect();
        assert_eq!(modes, vec![0x01, 0x01], "the logo chip's own Static id on both of its frames");
    }

    #[test]
    fn the_logo_chip_numbers_its_effects_differently_and_0x5d_is_an_effect_only() {
        // Scored on the rear strip's own pixels on a PH18-73 (findings §34):
        //   lamp zone 0x01 + mode 0x01 -> 1466 lit px, hue 240, 19 deg spread (solid)
        //   lamp zone 0x01 + Off        -> 0 lit px                              (dark)
        //   selector 0x5D + mode 0x00  -> 1802 lit px, 186 deg spread            (rainbow)
        //   selector 0x5D + mode 0x01  -> 1716 lit px, 197 deg spread            (rainbow)
        assert_eq!(lamp_mode_id(StripChip::Logo, StripEffect::Static), 0x01);
        assert_eq!(lamp_mode_id(StripChip::Logo, StripEffect::Off), 0x40);
        assert_eq!(
            lamp_mode_id(StripChip::Logo, StripEffect::Snake),
            0x01,
            "animated bytes are not delivered to the lamps: at 0x5D they rainbow, and at the lamp zone they are not registered"
        );
        assert_eq!(lamp_mode_id(StripChip::Strip, StripEffect::Static), 0x00, "the strip chip keeps the table measured on it");
        assert_eq!(lamp_mode_id(StripChip::Strip, StripEffect::Off), 0x40);

        // And a colour command must never put a 0x5D frame on the wire.
        for effect in [StripEffect::Static, StripEffect::Breathing, StripEffect::Snake, StripEffect::Off] {
            let rear = strip_command(StripLight::RearBar, effect, 100, (0xFF, 0x00, 0x00));
            let zones: Vec<u8> = rear[0].frames.iter().map(zone_of).collect();
            assert!(
                zones.iter().all(|z| *z == LAMP_ZONE),
                "{effect:?} put {zones:?} on the wire; 0x5D starts a rainbow that ignores the colour"
            );
        }
    }

    #[test]
    fn the_bar_grammar_is_claimed_only_for_the_products_measured() {
        // A bar address is a chip *and* a product. `DeviceKind::Logo` matches
        // every Darfon logo product; the bar grammar has only ever been seen on
        // `A01A`, and on the others a bar frame is at best ignored and at worst
        // the logo's own per-lamp colour report. Unmeasured products stay out.
        assert_eq!(StripChip::Logo.products(), BAR_CAPABLE_LOGO_PRODUCTS);
        assert_eq!(BAR_CAPABLE_LOGO_PRODUCTS, &[0xA01A]);
        for product in BAR_CAPABLE_LOGO_PRODUCTS {
            assert!(LOGO_PRODUCTS.contains(product), "{product:#06x} is not a logo product");
        }
        for unmeasured in [0xBA51, 0xA00A, 0xA54A] {
            assert!(
                !StripChip::Logo.products().contains(&unmeasured),
                "{unmeasured:#06x} was never probed for a bar"
            );
        }
        assert_eq!(StripChip::Strip.products(), RING_PRODUCTS);
    }

    #[test]
    fn each_bar_is_written_on_the_chip_that_answers_it() {
        // Findings §23: one address painted one colour, read off the chassis
        // through a webcam with a nothing-written control (129 px of drift).
        // The strip chip's zone `0x01` moved 7,124 px; its zones `0x00` and
        // `0x02` sat at the floor (98-387 px, no cluster) at full brightness in
        // two slots each. The rear bar answered only on the logo chip, at the
        // whole-bar selector: 5,169 px at blue, 5,120 of them in the rear
        // region. Its zone numbers there answered nothing, and `14 01 …` on
        // that chip is the logo's per-lamp colour frame - a probe aimed at
        // "zone 01" repainted a logo lamp at (x734,y253) instead.
        //
        // Superseded by §34, which scored the same writes on the two lights
        // separately: the pixels that moved were the logo's, and the strip's own
        // pixels respond to the **lamp zone** `0x01` (1466 lit px at hue 240 with
        // 19 deg of spread - a single colour) while a frame at `0x5D` puts a
        // running rainbow on it (1802 lit px, 186 deg of spread) at mode `0x00`
        // and at `0x01` alike. The logo's lamps and the rear strip are one group
        // on this chip; `0x5D` is an effect selector, not an address.
        assert_eq!(StripLight::FrontStrip.addresses(), &[(StripChip::Strip, 0x01)]);
        assert_eq!(StripLight::RearBar.addresses(), &[(StripChip::Logo, LAMP_ZONE)]);
        let addresses = StripLight::All.addresses();
        assert!(
            !addresses
                .iter()
                .any(|(chip, zone)| *zone == 0x00 || (*chip == StripChip::Strip && *zone == 0x02)),
            "the addresses measured dead must not come back: {addresses:?}"
        );
        let chips: Vec<StripChip> = addresses.iter().map(|(chip, _)| *chip).collect();
        assert!(
            chips.contains(&StripChip::Strip) && chips.contains(&StripChip::Logo),
            "All has to reach both bars: {chips:?}"
        );
    }

    #[test]
    fn the_effect_frame_shape_is_the_watched_one_for_every_mode() {
        // One shape, so no source can be paired with the wrong grammar - the
        // mistake this file used to make.
        for effect in [
            StripEffect::Static,
            StripEffect::Breathing,
            StripEffect::Snake,
            StripEffect::Rainbow,
            StripEffect::Off,
        ] {
            let frame = effect_frame(0x01, 60, effect);
            assert_eq!(&frame[..2], &[0x08, 0x05]);
            assert_eq!(frame[2], 0x01, "byte 2 is the zone for every mode");
            assert_eq!(frame[3], ZONE_SLOT);
            assert_eq!(frame[4], 60, "byte 4 is the percent for every mode");
            assert_eq!(frame[5], effect.wire_id());
            assert_eq!(frame[7], checksum(&frame[..7].try_into().unwrap()));
        }
    }
}

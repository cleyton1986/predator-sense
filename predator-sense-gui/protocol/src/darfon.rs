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

/// What the strip shows.
///
/// Two provenances, deliberately kept apart, because the vendor ships three
/// incompatible numberings for these names and only two bytes have ever been
/// watched doing something on this machine:
///
/// - [`EffectProvenance::Watched`] - the byte written to a PH18-73 and read
///   back from the device, and seen to change the light. `Static` (`0x00`) and
///   `Off` (`0x40`, the Electron bundle's `MAG_OFF`).
/// - [`EffectProvenance::RingClass`] - the id the device's own controller class
///   registers for that name in `DarfonUSBController.dll`
///   (`AcerUSBInfiniteRingClassInstance`), transcribed in [`RING_EFFECTS`].
///   Nothing else was watched, so an app should mark these as unconfirmed.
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
pub enum StripEffect {
    Static,
    Breathing,
    RowWave,
    Snake,
    Ripple,
    Off,
}

/// Where a [`StripEffect`]'s wire byte comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectProvenance {
    /// Written to a real PH18-73 and seen on the light (2026-12-04).
    Watched,
    /// Registered by the device's own class in the vendor driver; never
    /// watched on this chassis.
    RingClass,
}

impl StripEffect {
    pub fn wire_id(self) -> u8 {
        match self {
            Self::Static => 0x00,
            Self::Off => 0x40,
            Self::Breathing => 0x02,
            Self::Snake => 0x57,
            Self::Ripple => 0x58,
            Self::RowWave => 0x5D,
        }
    }

    pub fn provenance(self) -> EffectProvenance {
        match self {
            Self::Static | Self::Off => EffectProvenance::Watched,
            Self::Breathing | Self::Snake | Self::Ripple | Self::RowWave => {
                EffectProvenance::RingClass
            }
        }
    }

    /// The name this byte's own source registers it under - so the two watched
    /// effects answer with the app bundle's scenario enum (`STATIC` is `0`
    /// there, matching, while the dark byte `0x40` is `MAG_OFF`, not the
    /// class's `OFF` = `0x10`), and the class-derived ones answer with the
    /// class's names. Pair this with [`StripEffect::provenance`] before reading
    /// a name against [`RING_EFFECTS`]: same word, sometimes different number.
    pub fn vendor_name(self) -> &'static str {
        match self {
            Self::Static => "STATIC",
            Self::Breathing => "BREATHING",
            Self::RowWave => "ROWWAVE",
            Self::Snake => "SNAKE",
            Self::Ripple => "RIPPLE",
            Self::Off => "MAG_OFF",
        }
    }
}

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

/// The `AcerUSBInfiniteRing` class's table - the rear strip of a PH18-73.
/// Read out of the class registration in `DarfonUSBController.dll` 5.1.532
/// (records built at `0x18000c029`-`0x18000e200`, name string, then id and
/// flags; see `PH18-73-FINDINGS.md` §11). `OPMODE`, `LightShow`, `Direct` and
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

/// The ring's effect frame as the driver builds it: `08 05 <effect> 01
/// <brightness> 01 00 CK`.
///
/// Not [`effect_frame`]'s shape. Byte 2 here is the effect, where
/// [`effect_frame`] puts the zone - read off the setter at
/// `0x180002960`-`0x180002c51`, which stores the selected id at `[rbp-0x26]`,
/// the third byte of the template at `[rbp-0x28]` that the following
/// `hid_send_feature_report` (length 9, `0x180002c51`) hands over. See
/// `PH18-73-FINDINGS.md` §12 and §13.
///
/// Both shapes are sent by this module on purpose: the [`effect_frame`] shape
/// is the one watched changing this machine's light (§4), and the effect ids
/// in [`RING_EFFECTS`] come from the code that builds *this* shape, so an id
/// is paired with the frame its own source sends.
pub fn driver_effect_frame_id(id: u8, brightness: u8) -> [u8; FEATURE_LEN] {
    let head = [0x08, 0x05, id, 0x01, brightness.min(100), 0x01, 0x00];
    let mut report = [0u8; FEATURE_LEN];
    report[..7].copy_from_slice(&head);
    report[7] = driver_checksum(&head);
    report
}

/// [`driver_effect_frame_id`] with this enum's byte for `effect`.
pub fn driver_effect_frame(effect: StripEffect, brightness: u8) -> [u8; FEATURE_LEN] {
    driver_effect_frame_id(effect.wire_id(), brightness)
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

/// Reports in one [`strip_command`] for a watched effect: four per zone.
pub const ZONE_FRAMES: usize = ZONES.len() * 4;

/// Reports in one [`strip_command`] for a class-registered effect: one colour
/// per zone, then the effect itself.
pub const DYNAMIC_FRAMES: usize = ZONES.len() + 1;

/// The watched sequence: per zone, its brightness, its colour in both slots
/// the device keeps, then the effect that shows it. Brightness comes first so
/// a dim zone never flashes at the previous level.
///
/// Both colour slots (`0x00` and [`COLOUR_SLOT`]) are written because which of
/// them the strip renders has not been told apart: the device stores a slot
/// per zone and answers a read with the last frame written, so one read
/// cannot say which of the two is showing. This is the sequence a PH18-73 has
/// been running with since 2026-11-28, and the report whose bytes the device
/// echoed back is the last one of each zone.
fn watched_command(
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<[u8; FEATURE_LEN]> {
    let (red, green, blue) = color;
    let mut frames = Vec::with_capacity(ZONE_FRAMES);
    for zone in ZONES {
        frames.push(zone_brightness_frame(zone, brightness, effect));
        frames.push(colour_frame(zone, 0x00, red, green, blue));
        frames.push(colour_frame(zone, COLOUR_SLOT, red, green, blue));
        frames.push(effect_frame(zone, brightness, effect));
    }
    frames
}

/// The sequence for an effect the ring's class registers and nobody has
/// watched on this chassis: the three zones' colours as always, then the
/// effect itself in the frame the class's own setter builds.
///
/// The difference is deliberate. The class's registered ids and
/// [`driver_effect_frame_id`]'s shape come from the same function
/// (`0x180002960`-`0x180002c51`), so pairing them is the transcription;
/// pairing those ids with [`effect_frame`]'s watched shape would be mixing two
/// sources, and the device - which stores anything it is handed and echoes it
/// back - would give no sign of the mistake.
fn dynamic_command(
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<[u8; FEATURE_LEN]> {
    let (red, green, blue) = color;
    let mut frames = Vec::with_capacity(DYNAMIC_FRAMES);
    for zone in ZONES {
        frames.push(colour_frame(zone, COLOUR_SLOT, red, green, blue));
    }
    frames.push(driver_effect_frame(effect, brightness));
    frames
}

/// Everything one strip setting needs, in the order it goes out.
///
/// Shared by the GUI (the Lighting page) and the hotkey service (the replay at
/// login and on resume) so both put the same bytes on the same node.
pub fn strip_command(
    effect: StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<[u8; FEATURE_LEN]> {
    match effect.provenance() {
        EffectProvenance::Watched => watched_command(effect, brightness, color),
        EffectProvenance::RingClass => dynamic_command(effect, brightness, color),
    }
}

/// The strip's effect by the name the app's config record carries for it.
///
/// The hotkey service reads `config.json` rather than the GUI's enum, so the
/// spelling of a mode is the boundary between the two. A mode with no entry
/// here is a mode the ring's class does not register under that name - the
/// page does not offer it either (the GUI has a test that keeps the two lists
/// agreeing). `Wave` is the app's spelling of the ring's `ROWWAVE`: the ring
/// has no `WAVE`, only the logo and the keyboard do.
pub fn effect_named(mode: &str) -> Option<StripEffect> {
    Some(match mode {
        "Static" => StripEffect::Static,
        "Breathing" => StripEffect::Breathing,
        "Wave" => StripEffect::RowWave,
        "Snake" => StripEffect::Snake,
        "Ripple" => StripEffect::Ripple,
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
    fn every_unwatched_effect_byte_is_the_id_the_ring_class_registers() {
        // The invariant that keeps the enum and the transcribed table from
        // drifting apart: an id taken from the table has to be the id we send.
        for effect in [
            StripEffect::Breathing,
            StripEffect::Snake,
            StripEffect::Ripple,
            StripEffect::RowWave,
        ] {
            assert_eq!(effect.provenance(), EffectProvenance::RingClass);
            assert_eq!(
                ring_effect_id(effect.vendor_name()),
                Some(effect.wire_id()),
                "{} must be the ring class's id",
                effect.vendor_name()
            );
        }
    }

    #[test]
    fn the_same_effect_name_has_a_different_id_per_class() {
        // Why a code must never be copied between the three tables: the rear
        // devices and the lid logo disagree exactly where the names overlap.
        assert_eq!(ring_effect_id("SNAKE"), Some(0x57));
        let logo_snake = LOGO_EFFECTS
            .iter()
            .find(|e| e.name == "SNAKE")
            .expect("the logo registers SNAKE");
        assert_eq!(logo_snake.id, 0x03);
        // And the ring has no plain WAVE / NEON / RAINBOW at all.
        for name in ["WAVE", "NEON", "RAINBOW", "STACK", "ZOOM_IN"] {
            assert_eq!(ring_effect_id(name), None, "{name} is not a ring effect");
        }
        // The light bar registers the ring's vocabulary for shared names.
        for name in ["SNAKE", "RIPPLE", "ROWWAVE", "STATIC", "BREATHING", "OFF"] {
            let ring = ring_effect_id(name).expect("{name} on the ring");
            let bar = LIGHT_BAR_EFFECTS
                .iter()
                .find(|e| e.name == name)
                .expect("{name} on the bar");
            assert_eq!(bar.id, ring, "{name} differs between bar and ring");
        }
    }

    #[test]
    fn every_named_effect_resolves_and_the_wmi_only_modes_are_absent() {
        for mode in ["Static", "Breathing", "Wave", "Snake", "Ripple", "Off"] {
            assert!(effect_named(mode).is_some(), "{mode} must resolve");
        }
        // Modes the app has for other transports, with no spelling in this
        // class's table: naming them here would put a button on the page whose
        // frame the strip only stores.
        for mode in ["Strobe", "Scanner", "Neon", "Rainbow", "Lightning", "ZoomIn"] {
            assert_eq!(effect_named(mode), None, "{mode} must not resolve");
        }
        assert_eq!(effect_named(""), None);
        // The app's `Wave` is the ring's ROWWAVE, not the logo's WAVE.
        assert_eq!(effect_named("Wave").unwrap().wire_id(), 0x5D);
    }


    #[test]
    fn brightness_is_clamped_before_it_is_sealed() {        // 255 would wrap the device's own field; the UI sends a percent.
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

    #[test]
    fn the_logo_frames_are_byte_exact_to_the_logo_class() {
        // The mode frame, sealed the way the class does it (`not(mode + 0x10)`
        // at 0x18000206c-0x180002089), for its own STATIC id.
        assert_eq!(
            logo_mode_frame(0x01, 0x32),
            [0x08, 0x01, 0x01, 0x05, 0x32, 0x01, 0x00, 0xEF]
        );
        // Same frame family as the ring's `08 05 01 01 32 01 00 ef`: byte 2 is
        // the mode, byte 4 the percent, and the tail is the sum of the six
        // fixed bytes complemented. If byte 4 were the mode, this pair of
        // assertions could not both hold.
        assert_eq!(driver_effect_frame_id(0x01, 0x32)[4], 0x32);
        assert_eq!(
            driver_checksum(&[0x08, 0x05, 0x01, 0x01, 0x32, 0x01, 0x00]),
            0xEF
        );
        // A lamp frame, and the driver's arithmetic for its tail byte
        // (`!(B + G + R + 0x19)` at 0x18000214b-0x18000216d) - which is the
        // inclusive checksum, since 0x19 is the sum of the fixed bytes.
        let lamp = logo_lamp_frame(1, 0x00, 0xAE, 0xC7);
        assert_eq!(&lamp[..7], [0x14, 0x01, 0x01, 0x00, 0xAE, 0xC7, 0x03]);
        let as_the_driver_does = 0xC7u8.wrapping_add(0xAE).wrapping_add(0x00).wrapping_add(0x19);
        assert_eq!(lamp[7], !as_the_driver_does);
        assert_eq!(lamp[7], checksum(&[0x14, 0x01, 0x01, 0x00, 0xAE, 0xC7, 0x03]));
        // One mode report, then one per lamp - the logo is three LEDs.
        let all = logo_command(0x01, 0x32, (0x00, 0xAE, 0xC7));
        assert_eq!(all.len(), LOGO_FRAMES);
        assert_eq!(all[0], logo_mode_frame(0x01, 0x32));
        assert_eq!(
            &all[1..],
            [
                logo_lamp_frame(1, 0x00, 0xAE, 0xC7),
                logo_lamp_frame(2, 0x00, 0xAE, 0xC7),
                logo_lamp_frame(3, 0x00, 0xAE, 0xC7),
            ]
        );
    }

    #[test]
    fn the_driver_effect_frame_is_byte_exact_to_the_dll() {
        // The ring setter's own template, with its STATIC id at byte 2 and its
        // brightness constant 0x32: `08 05 01 01 32 01 00 ef`, sealed by the
        // law that leaves byte 4 out (sum of the rest is 0x10).
        assert_eq!(
            driver_effect_frame_id(0x01, 0x32),
            [0x08, 0x05, 0x01, 0x01, 0x32, 0x01, 0x00, 0xEF]
        );
        // The class's SNAKE, at the percent the UI would send.
        let snake = driver_effect_frame(StripEffect::Snake, 80);
        assert_eq!(&snake[..5], [0x08, 0x05, 0x57, 0x01, 0x50]);
        let head: [u8; 7] = snake[..7].try_into().unwrap();
        assert_eq!(snake[7], driver_checksum(&head));
        // The other frame the same code builds, for completeness: the driver's
        // `14` frame with the identical brightness-excluded law.
        assert_eq!(driver_checksum(&[0x14, 0x00, 0x05, 0x00, 0x32, 0x01, 0x00]), 0xE5);
    }

    #[test]
    fn the_two_checksum_laws_differ_only_where_byte_four_is_not_zero() {
        let dark = [0x08, 0x05, 0x02, 0x05, 0x00, 0x40, 0x01];
        assert_eq!(checksum(&dark), driver_checksum(&dark));
        let lit = [0x08, 0x05, 0x02, 0x05, 0x32, 0x40, 0x01];
        assert_ne!(checksum(&lit), driver_checksum(&lit));
    }

    #[test]
    fn a_watched_effect_keeps_the_watched_sequence_and_a_class_one_the_driver_frame() {
        let off = strip_command(StripEffect::Off, 0, (0, 0, 0));
        assert_eq!(off.len(), ZONE_FRAMES, "four reports per zone");
        assert_eq!(
            off.last().unwrap(),
            &effect_frame(0x02, 0, StripEffect::Off),
            "the sequence still ends with the frame the device echoed"
        );
        let snake = strip_command(StripEffect::Snake, 80, (0, 0x80, 0));
        assert_eq!(snake.len(), DYNAMIC_FRAMES, "a colour per zone, then the effect");
        assert_eq!(&snake[0], &colour_frame(0x00, COLOUR_SLOT, 0, 0x80, 0));
        assert_eq!(
            snake.last().unwrap(),
            &driver_effect_frame(StripEffect::Snake, 80),
            "the class's id goes out in the class's own frame shape"
        );
    }
}

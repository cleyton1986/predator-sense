//! USB HID RGB backend for the 2024+ Predator generation (PH16-72 and
//! similar - see issue #26), reverse-engineered from the official Windows
//! PredatorSense app. This hardware generation moved keyboard and cover-logo
//! RGB off WMI/EC entirely onto plain USB HID feature reports, sent from a
//! `SunrexUSBKeyboard.dll`/`DarfonUSBController.dll` pair the Windows app
//! talks to directly - `facer.c`'s WMI path and `hid_rgb.rs`'s I2C-HID
//! ENEK5130 chip are both unrelated hardware and do not apply here.
//!
//! The wire protocol below was verified byte-for-byte by decompiling two
//! independent app releases (v5.0.1463 and the newer v5.2.45 RC3) - every
//! fixed byte sequence and checksum formula matched exactly between them, so
//! this is documented behavior, not a guess. Every command is up to four
//! 9-byte `hid_send_feature_report`s (report ID always 0x00), ~15ms apart,
//! each ending in a checksum byte that is the bitwise NOT of the wrapped sum
//! of specific preceding bytes (never a two's-complement negation).
//!
//! One thing intentionally was not carried over from the Windows driver: the
//! single-packet "instant off" shortcut (`[00,08,01,00,00,00,00,00,F6]`,
//! triggered by an internal `param_2 == 0` the Windows app never seems to
//! pass through the same call site this was traced from) is skipped in
//! favor of `KeyboardEffect::Off` (wire code 0x40), which runs through the
//! same four-report pipeline as every other effect and was fully traced.
//!
//! The `05AF:766A`-`766E` family (PT14-51, issues #44 and #76) does not show
//! a solid colour through the effect sequence. It takes the driver's per-key
//! LED frame instead (`predator_sense_protocol::sunrex`), confirmed on real
//! `766D` and `766A` keyboards: `set_keyboard_effect` sends that frame for
//! Static and Off there. What that family's other effects take from the same
//! decompile (the init report, the doubled sequence, the brightness range)
//! stays below; whether they light that keyboard is not confirmed.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::i18n::{t, tf};
use super::sunrex_soft;
use predator_sense_protocol::{darfon, sunrex};

/// Every USB HWID this backend has ever shipped for the keyboard, across
/// 2024-2026 hardware ("Sunrex Keyboard" through "Sunrex Keyboard 2026" in
/// Acer's own `RGBDevice.ini`) - all mapped to the same `SunrexUSBKeyboard`
/// driver name there, and confirmed to share byte-identical framing by
/// decompiling both the 2024 and 2025/2026 driver builds. Each base is the
/// first of five sequential product IDs (…A-…E), one per keyboard-layout SKU.
const KEYBOARD_PRODUCT_BASES: &[u16] = &[
    0x666A, 0x766A, 0x866A, // 2024
    0x667A, 0x767A, 0x867A, // 2025
    0x668A, 0x868A, // 2026
];
const KEYBOARD_VENDOR: u16 = 0x05AF;

/// The one confirmed per-key (`MAG_Direct`) product family, a strict subset
/// of `KEYBOARD_PRODUCT_BASES` - issue #44 (PT14-51 / Predator Aethon 700,
/// PID `0x766D`). Ghidra-decompiling `SunrexUSBKeyboard.dll`'s device table
/// (`param_1[0x4b]+0x28` dispatch in the real driver) shows `0x766A`-`0x766E`
/// all resolving to the same internal table id, confirming they share one
/// per-key layout - but every OTHER base in `KEYBOARD_PRODUCT_BASES` (2024's
/// `0x666A`, 2025/2026's `0x667A`/`0x668A`/etc.) resolves to a *different*
/// table id in that same dispatch, meaning they are not necessarily per-key
/// at all and were never confirmed to share this framing. Gating this
/// family's handling (`set_keyboard_effect`) to just this one family, rather
/// than the whole product range the zone/effect protocol already covers, is
/// deliberate.
///
/// Independent cross-check, from a different source entirely: the 5.1
/// Electron app's own model classifier (`re-findings-5.1-RC9/02-modelos/modelos-2025-2026.md`,
/// `Is2025PrekeyDevice()`) lists `PT14-52T` - the direct sibling of G-911's
/// `PT14-51` in the Triton 14 line - as per-key, and explicitly does *not*
/// list `PHN16-73`/`PHN16S-71` there (those are `Is2025Device_PSPrzone`,
/// zone-based, matching what issues #4/#12/#33 already found empirically).
/// Nothing about this PID range specifically, but it corroborates gating it
/// narrowly instead of trusting the whole Sunrex product range.
const DIRECT_KEYBOARD_PRODUCTS: std::ops::RangeInclusive<u16> = sunrex::DIRECT_PRODUCTS;

/// Every USB HWID shipped for the cover logo, same source (`RGBDevice.ini`
/// "Darfon device" through "Darfon device 2026"), all mapped to
/// `DarfonUSBController`/`DarfonUSBLogo`. `0xBA51` is the original chip the
/// issue #26 report's `0d62:ba51` matches; the rest are later revisions.
///
/// The two Darfon bars are NOT one light and NOT one chip: the Windows driver
/// opens them as different device classes (see
/// [`predator_sense_protocol::darfon`]'s module docs), so a chassis with both
/// - the PH18-73 carries `0d62:a01a` and `0d62:a21a` - needs the two product
/// sets kept apart to put a frame on the light the user chose. Before the
/// split this list carried the strip's products too, which made the cover
/// logo's lookup return whichever device the kernel happened to list first.
///
/// Which physical light sits on which chip is a measurement, not a name: on a
/// PH18-73 the `a21a` chip drives the **front strip and hand rest** (§21),
/// while the bar along the rear edge answers on the `a01a` chip - the same one
/// the lid logo is on (§23).
const LOGO_VENDOR: u16 = darfon::VENDOR;
const LOGO_PRODUCTS: &[u16] = darfon::LOGO_PRODUCTS;
/// The rear "Infinity Ring" strip: `AcerUSBInfiniteRing Device` in the
/// official app, its own class in the driver.
const RING_VENDOR: u16 = darfon::VENDOR;
const RING_PRODUCTS: &[u16] = darfon::RING_PRODUCTS;

/// What byte 3 of the keyboard colour report means on this device: either the
/// `MAG_*` flag (the behaviour this project shipped) or a colour **slot**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColourSlot {
    MagFlag,
    Panel,
}

/// What has been measured about one keyboard product's frame grammar. Only
/// `05af:867b` has been measured; every other keyboard keeps the behaviour this
/// project shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyboardQuirks {
    colour_slot: ColourSlot,
    /// The zone whose `08 02 <zone> 0A <percent>` frame carries the panel's
    /// brightness, if the keyboard has one. The app's slider otherwise lands in
    /// byte 5 of the effect report, which this generation ignores: measured on
    /// a PH18-73 on 2026-12-05, that frame at 0 % gave luminance 1.0 and at
    /// 100 % gave 13.5 (repeated in both directions), while the same percent in
    /// the effect report and in the global `88` frame changed nothing.
    brightness_zone: Option<u8>,
    /// The colour slot that carries the **WASD block**, if the keyboard has one.
    /// On `05af:867b` it is `0x01`: an arm that sends nothing but
    /// `14 00 01 00 00 ff 00` over the panel colour lit those four keys blue, and
    /// the next arm, identical except that frame, left them dark - on a machine
    /// where the panel was lit the whole time (findings §30). The vendor captures'
    /// per-zone brightness frame for that zone, `08 02 4F 0A <percent>`, is
    /// deliberately **not** sent: it left the block off at 0 %, 25 % and 100 %,
    /// before the colour write and after it.
    wasd_slot: Option<u8>,
}

const KEYBOARD_QUIRKS: &[(u16, KeyboardQuirks)] = &[(
    0x867B,
    KeyboardQuirks {
        colour_slot: ColourSlot::Panel,
        brightness_zone: Some(0x01),
        wasd_slot: Some(0x01),
    },
)];

fn keyboard_quirks(product: u16) -> KeyboardQuirks {
    match KEYBOARD_QUIRKS.iter().find(|(id, _)| *id == product) {
        Some((_, quirks)) => *quirks,
        None => KeyboardQuirks {
            colour_slot: ColourSlot::MagFlag,
            brightness_zone: None,
            wasd_slot: None,
        },
    }
}

/// The panel brightness frame for a keyboard that addresses brightness per zone:
/// `08 02 <zone> 0A <percent> 00 00 ck`.
fn zone_brightness_frame(zone: u8, percent: u8) -> [u8; REPORT_LEN] {
    let head = [0x08u8, 0x02, zone, 0x0A, percent.min(100), 0x00, 0x00];
    let mut report = [0u8; REPORT_LEN];
    report[1..8].copy_from_slice(&head);
    report[8] = checksum(head.iter().fold(0u8, |acc, byte| acc.wrapping_add(*byte)));
    report
}

const REPORT_LEN: usize = 9;
/// Gap between the reports making up one command. The Windows driver sleeps
/// for this long (in milliseconds) between every `hid_send_feature_report`
/// call in the traced sequence.
const REPORT_GAP: Duration = Duration::from_millis(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceKind {
    Keyboard,
    Logo,
    Ring,
}

/// Keyboard lighting effects, named and wire-coded after the `MAG_*` strings
/// found in `SunrexUSBKeyboard.dll` (its own debug/config strings, not our
/// naming). Ordered by wire code, matching the byte each one sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum KeyboardEffect {
    Off,
    Static,
    Breathing,
    Wave,
    Snake,
    Neon,
    Spot,
    Star,
    Rainbow,
    Slash,
    Zoom,
    Slash1,
    Slash2,
    Slash3,
    Slash4,
    /// Added in the 2025/2026 driver build; absent from the original 2024
    /// release but present in both, byte-identical, since then.
    RowWave,
    /// Added alongside `RowWave`.
    Swiping,
}

impl KeyboardEffect {
    fn wire_code(self) -> u8 {
        match self {
            Self::Off => 0x40,
            Self::Static => 0x41,
            Self::Breathing => 0x42,
            Self::Wave => 0x43,
            Self::Snake => 0x44,
            Self::Neon => 0x45,
            Self::Spot => 0x46,
            Self::Star => 0x47,
            Self::Rainbow => 0x48,
            Self::Slash => 0x49,
            Self::Zoom => 0x4A,
            Self::Slash1 => 0x4B,
            Self::Slash2 => 0x4C,
            Self::Slash3 => 0x4D,
            Self::Slash4 => 0x4E,
            Self::RowWave => 0x50,
            Self::Swiping => 0x51,
        }
    }
}

/// The cover logo only ever confirmed two real effects plus off - it is a
/// single LED/zone, not a multi-zone controller like the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LogoEffect {
    /// `0x01` - watched on a PH18-73: the logo holds the colour written.
    Static,
    /// `0x02` - the driver's class registers this as `BREATHING`, but on this
    /// chip writing it left the logo showing no colour at all (measured
    /// 2026-12-05), which is what "cover logo breathing does not work, instead
    /// stays off" reported. Kept for the models the app has run it on.
    Breathing,
    /// `0x03` - **animates**: the logo's colour cycles on a PH18-73, seen by the
    /// owner on 2026-12-05 (the camera could not resolve it, findings §23, and a
    /// direct look on the machine can).
    Snake,
    /// `0x04` - lights the logo but shows **no animation** on the same machine
    /// and machine state, so the page no longer offers it; kept because a config
    /// written when it was offered still has to parse.
    Wave,
}

impl LogoEffect {
    fn wire_code(self) -> u8 {
        match self {
            Self::Static => 0x01,
            Self::Breathing => 0x02,
            Self::Snake => 0x03,
            Self::Wave => 0x04,
        }
    }
}

fn checksum(sum: u8) -> u8 {
    !sum
}

/// The kernel zero-pads `HID_ID`'s vendor/product fields to 8 hex digits; the
/// real 16-bit ID is always the last 4.
fn last4(s: &str) -> &str {
    s.get(s.len().saturating_sub(4)..).unwrap_or(s)
}

fn parse_hid_id(uevent: &str) -> Option<(u16, u16)> {
    for line in uevent.lines() {
        // `?` must stay scoped to this one line - an early line that isn't
        // `HID_ID=...` (e.g. `DRIVER=...`, always listed first) must not
        // abort the whole scan.
        let parsed = (|| {
            let id = line.strip_prefix("HID_ID=")?;
            let mut fields = id.split(':');
            fields.next()?; // bus type, not needed
            let vendor = u16::from_str_radix(last4(fields.next()?), 16).ok()?;
            let product = u16::from_str_radix(last4(fields.next()?), 16).ok()?;
            Some((vendor, product))
        })();
        if parsed.is_some() {
            return parsed;
        }
    }
    None
}

/// Whether this machine's bar is the Darfon USB strip. False when the model is
/// unknown, so no bar frame goes out on a chassis nobody measured.
fn strip_chassis() -> bool {
    crate::hardware::sysinfo::product_matches(predator_sense_protocol::dmi::DARFON_STRIP_MODELS)
}

/// `strip_chassis` splits the `a2xx` products from the logo: only there are
/// they a bar. Everywhere else they stay cover-logo ids.
fn is_known(kind: DeviceKind, vendor: u16, product: u16, strip_chassis: bool) -> bool {
    match kind {
        DeviceKind::Keyboard => {
            vendor == KEYBOARD_VENDOR
                && KEYBOARD_PRODUCT_BASES
                    .iter()
                    .any(|&base| (base..base + 5).contains(&product))
        }
        DeviceKind::Logo => {
            vendor == LOGO_VENDOR
                && (LOGO_PRODUCTS.contains(&product)
                    || (!strip_chassis && RING_PRODUCTS.contains(&product)))
        }
        DeviceKind::Ring => {
            strip_chassis && vendor == RING_VENDOR && RING_PRODUCTS.contains(&product)
        }
    }
}

/// The usage page of the one HID interface of each device that takes the
/// frames. A Sunrex keyboard exposes four, a Darfon device two or three, and
/// only the vendor collection accepts a feature report - the others answer
/// `EINVAL`.
fn vendor_usage_page(kind: DeviceKind) -> u16 {
    match kind {
        DeviceKind::Keyboard => sunrex::VENDOR_USAGE_PAGE,
        DeviceKind::Logo | DeviceKind::Ring => darfon::VENDOR_USAGE_PAGE,
    }
}

fn find_hidraw_with_product(kind: DeviceKind) -> Option<(PathBuf, u16)> {
    find_in_class(
        Path::new("/sys/class/hidraw"),
        Path::new("/dev"),
        kind,
        strip_chassis(),
    )
}

/// The walk of `class`, with the nodes reported under `dev`, so a test can
/// plant the HID topology of a real chassis: which interfaces a device
/// exposes, and which of them carries the vendor collection that takes the
/// frames.
fn find_in_class(
    class: &Path,
    dev: &Path,
    kind: DeviceKind,
    strip_chassis: bool,
) -> Option<(PathBuf, u16)> {
    let entries = fs::read_dir(class).ok()?;
    let mut first: Option<(PathBuf, u16)> = None;
    for entry in entries.flatten() {
        let uevent_path = entry.path().join("device/uevent");
        let Ok(content) = fs::read_to_string(&uevent_path) else {
            continue;
        };
        let Some((vendor, product)) = parse_hid_id(&content) else {
            continue;
        };
        if !is_known(kind, vendor, product, strip_chassis) {
            continue;
        }
        let path = dev.join(entry.file_name());
        // Prefer the vendor collection the official driver opens, for every
        // device here. For the keyboard that was already the rule; for the
        // Darfon logo and strip it was never applied, and on a PH18-73 it
        // costs everything: the strip's two interfaces both match `0d62:a21a`
        // and the kernel lists the *refusing* one (interface 1) first, so the
        // first-match fallback picks a node on which
        // `HIDIOCSFEATURE` returns `EINVAL` for every frame. Measured on that
        // chassis on 2026-12-04: interface 0 answers `9` and reads the frame
        // back, interfaces 1 and 2 answer `-1`. With no vendor-page node the
        // first match is kept, as before, so a generation whose descriptor
        // differs is left exactly as it was.
        let usage_page = fs::read(entry.path().join("device/report_descriptor"))
            .ok()
            .and_then(|descriptor| sunrex::descriptor_usage_page(&descriptor));
        if usage_page == Some(vendor_usage_page(kind)) {
            return Some((path, product));
        }
        if first.is_none() {
            first = Some((path, product));
        }
    }
    first
}

fn find_hidraw(kind: DeviceKind) -> Option<PathBuf> {
    find_hidraw_with_product(kind).map(|(path, _)| path)
}

pub fn is_keyboard_available() -> bool {
    find_hidraw(DeviceKind::Keyboard).is_some()
}

pub fn is_logo_available() -> bool {
    find_hidraw(DeviceKind::Logo).is_some()
}

/// Whether this chassis carries a Darfon strip chip at all.
///
/// "Strip chip" means the `a2xx` products - not a physical position: measured
/// on a PH18-73, the light on this chip is the **front strip and the hand
/// rest** (§21), and the bar along the rear edge hangs off the logo chip
/// (§23). So this answers "is there a Darfon USB bar to write", which is what
/// the page needs, and never "where is it".
///
/// This is a second light bar, not the one `hardware::light_bar` writes over
/// WMI: that path needs a firmware that answers WMI method 20, which a PH18-73
/// does not - and the two *do* coexist once this app's own `facer` module is
/// loaded on that chassis, because the quirk creates `/dev/acer-gkbbl-0` there
/// (measured 2026-12-05). So they are still asked independently and the answer
/// to ask is the firmware's, not whether a node is present: a caller that
/// treated the node as proof would send bar frames into a WMI interface this
/// firmware ignores.
pub fn is_ring_available() -> bool {
    find_hidraw(DeviceKind::Ring).is_some()
}

/// Whether a node exists for one of the two Darfon strip chips. This is the
/// lookup `set_strip` performs per group, exposed so the page can ask whether a
/// chassis has two bars to choose between before offering the choice.
pub fn is_strip_chip_present(chip: darfon::StripChip) -> bool {
    strip_chip_node(chip).is_some()
}

/// The node the **rear** bar is addressed on, for the diagnostics report: a
/// logo-class chip that is bar-capable (`darfon::BAR_CAPABLE_LOGO_PRODUCTS`).
/// On a PH18-73 this is the same node as the cover logo - one chip carries both
/// lights - and it is a different node from [`ring_node`], which carries the
/// front strip (findings §23).
pub fn rear_bar_node() -> Option<PathBuf> {
    strip_chip_node(darfon::StripChip::Logo)
}

/// Which node the app would actually write for each device kind, as the
/// diagnostics report shows it. Sysfs only: nothing is opened here.
pub fn keyboard_node() -> Option<PathBuf> {
    find_hidraw(DeviceKind::Keyboard)
}

/// See [`keyboard_node`].
pub fn logo_node() -> Option<PathBuf> {
    find_hidraw(DeviceKind::Logo)
}

/// See [`keyboard_node`].
pub fn ring_node() -> Option<PathBuf> {
    find_hidraw(DeviceKind::Ring)
}

/// `darfon`'s reports carry no report ID; on the wire it is a leading zero,
/// as for every other report this module sends.
fn with_report_id(content: [u8; darfon::FEATURE_LEN]) -> [u8; REPORT_LEN] {
    let mut report = [0u8; REPORT_LEN];
    report[1..].copy_from_slice(&content);
    report
}

/// [`darfon::strip_command`]'s reports with the leading report ID this module
/// puts on every wire write, kept grouped by the chip each group belongs to.
fn strip_frames(
    light: darfon::StripLight,
    effect: darfon::StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> Vec<(darfon::StripChip, Vec<[u8; REPORT_LEN]>)> {
    darfon::strip_command(light, effect, brightness, color)
        .into_iter()
        .map(|write| {
            (
                write.chip,
                write.frames.iter().map(|content| with_report_id(*content)).collect(),
            )
        })
        .collect()
}

/// The node a bar address is written to, checked against the products the bar
/// grammar was actually measured on. The device *class* lookup is not enough:
/// `DeviceKind::Logo` finds any Darfon logo chip, and on one that carries no
/// bar those frames are at best ignored and at worst the logo's own per-lamp
/// colour report (`darfon::BAR_CAPABLE_LOGO_PRODUCTS`, findings §23).
fn strip_chip_node(chip: darfon::StripChip) -> Option<PathBuf> {
    strip_chip_node_in(
        Path::new("/sys/class/hidraw"),
        Path::new("/dev"),
        chip,
        strip_chassis(),
    )
}

/// [`strip_chip_node`] over a planted sysfs tree, so a chassis with a logo chip
/// that carries no bar is testable without one.
fn strip_chip_node_in(
    class: &Path,
    dev: &Path,
    chip: darfon::StripChip,
    strip_chassis: bool,
) -> Option<PathBuf> {
    if !strip_chassis {
        return None;
    }
    let (path, product) = find_in_class(class, dev, chip_device(chip), strip_chassis)?;
    chip.products().contains(&product).then_some(path)
}

/// Which of this module's device lookups finds the node a strip address lives
/// on. The strip chip is the one upstream calls the ring device; the rear bar
/// shares the logo chip, so "the strip" is not one node on this chassis.
fn chip_device(chip: darfon::StripChip) -> DeviceKind {
    match chip {
        darfon::StripChip::Strip => DeviceKind::Ring,
        darfon::StripChip::Logo => DeviceKind::Logo,
    }
}

/// Puts `effect` on the strip light `light`, in one colour at `brightness_pct`.
///
/// The strip runs its animation inside its own controller, so a colour write
/// alone cannot stop it - the effect report can. That is the whole point of
/// [`darfon::StripEffect::Off`]: measured on a PH18-73, the strip's own boot
/// animation goes dark on the effect frame and stays dark, while colour
/// writes on their own leave it cycling.
///
/// One light can span two nodes ([`darfon::StripChip`]), so this writes each
/// chip it has a node for. A chassis with only one of the two chips - every
/// model but the PH18-73, as far as has been measured - gets the writes for the
/// chip it has and skips the other; an error is only reported when neither
/// answered, so a missing second bar cannot fail a page.
pub fn set_strip(
    light: darfon::StripLight,
    effect: darfon::StripEffect,
    brightness_pct: u8,
    red: u8,
    green: u8,
    blue: u8,
) -> Result<(), String> {
    let groups = strip_frames(light, effect, brightness_pct, (red, green, blue));
    let mut last_error = None;
    let mut written = 0usize;
    for (chip, frames) in groups {
        let kind = chip_device(chip);
        match strip_chip_node(chip) {
            Some(path) => match open_node(kind, &path) {
                Ok(file) => match send_sequence(kind, &file, &path, &frames) {
                    Ok(()) => written += 1,
                    Err(error) => last_error = Some(error),
                },
                Err(error) => last_error = Some(error),
            },
            None => last_error = Some(format!("no bar-capable {:?} node", kind)),
        }
    }
    if written == 0 {
        return Err(last_error.unwrap_or_else(|| "no strip node to write".to_string()));
    }
    Ok(())
}

fn find_hidraw_direct_keyboard() -> Option<PathBuf> {
    find_hidraw_with_product(DeviceKind::Keyboard)
        .filter(|(_, product)| DIRECT_KEYBOARD_PRODUCTS.contains(product))
        .map(|(path, _)| path)
}

/// Scales the 0-100% the UI uses to the driver's 0..=0x32 range.
fn brightness_byte(brightness_pct: u8) -> u8 {
    sunrex::brightness_byte(brightness_pct)
}

/// The 65-byte output report the driver writes once when it opens the
/// controller, before any other command (`00 41 01` then zeros), followed by
/// a 2 ms pause.
fn init_report() -> [u8; sunrex::OUTPUT_REPORT_LEN] {
    sunrex::init_report()
}

const WRITE_GAP: Duration = sunrex::WRITE_GAP;

fn write_output_report(file: &mut File, path: &Path, packet: &[u8]) -> Result<(), String> {
    file.write_all(packet).map_err(|error| {
        crate::hardware::applog::error(&format!(
            "Keyboard HID write failed on {}: {}",
            path.display(),
            error
        ));
        tf(
            "magic_rgb_err_write_device",
            &[&path.display().to_string(), &error.to_string()],
        )
    })
}

/// Open one already-resolved node, with the app's error wording. Split out
/// because the logo path needs the product id of the node it opened and so
/// resolves it itself.
fn open_node(kind: DeviceKind, path: &std::path::Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| {
            crate::hardware::applog::error(&format!(
                "Cannot open {:?} HID device at {}: {}",
                kind,
                path.display(),
                error
            ));
            tf(
                "magic_rgb_err_open_device",
                &[&path.display().to_string(), &error.to_string()],
            )
        })
}

fn send_sequence(
    kind: DeviceKind,
    file: &File,
    path: &Path,
    reports: &[[u8; REPORT_LEN]],
) -> Result<(), String> {
    for (i, report) in reports.iter().enumerate() {
        let mut buf = *report;
        crate::hardware::hid_rgb::set_feature(file, &mut buf).map_err(|error| {
            crate::hardware::applog::error(&format!(
                "{:?} HID report #{} write failed on {}: {}",
                kind,
                i + 1,
                path.display(),
                error
            ));
            error
        })?;
        if i + 1 != reports.len() {
            std::thread::sleep(REPORT_GAP);
        }
    }
    crate::hardware::applog::info(&format!(
        "{:?} HID lighting command applied via {}",
        kind,
        path.display()
    ));
    Ok(())
}

/// The two fixed "open transaction" headers every command (keyboard or logo,
/// on or off) starts with - constant across every traced sequence, never
/// computed from the caller's arguments.
const HEADER_REPORTS: [[u8; REPORT_LEN]; 2] = [
    [0x00, 0xB1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4E],
    [0x00, 0x08, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF5],
];

/// `per_key_family` selects the `766A`-`766E` wire format of the official
/// `SunrexUSBKeyboard.dll` 5.1.526 (`FUN_1800018b0`, issue #76): byte 6 is
/// `0xE0` only for a random colour (OpenRGB `color_mode` 3), never for the
/// direction, which travels only in byte 7, and Slash (`0x49`) goes out as
/// `0x4C`. The app has no random colour mode, so that byte stays 0 there.
/// Other keyboards keep the bytes that were confirmed on them.
fn keyboard_reports(
    effect: KeyboardEffect,
    brightness_pct: u8,
    speed: u8,
    reverse: bool,
    color: (u8, u8, u8),
    per_key_family: bool,
    quirks: KeyboardQuirks,
) -> Vec<[u8; REPORT_LEN]> {
    let code = if per_key_family && effect == KeyboardEffect::Slash {
        KeyboardEffect::Slash2.wire_code()
    } else {
        effect.wire_code()
    };
    let is_mag = (0x40..=0x4E).contains(&code);
    let dir_flag: u8 = if reverse && !per_key_family { 0xE0 } else { 0x00 };
    let speed_byte = 10u8.saturating_sub(speed.min(9));
    let brightness_byte = brightness_pct.min(100);
    // Only confirmed non-zero for Wave (byte7 = 2nd direction param + 1);
    // every other effect's traced sequences kept this at 0.
    let byte7 = if effect == KeyboardEffect::Wave {
        (reverse as u8) + 1
    } else {
        0
    };

    let mut r3 = [0u8, 0x08, 0x02, code, speed_byte, brightness_byte, dir_flag, byte7, 0];
    let sum3 = speed_byte
        .wrapping_add(dir_flag)
        .wrapping_add(byte7)
        .wrapping_add(brightness_byte)
        .wrapping_add(code)
        .wrapping_add(0x0A);
    r3[8] = checksum(sum3);

    let slot = match quirks.colour_slot {
        // The documented `MAG_*` flag, as the `766A`-`766E` and other
        // Sunrex generations take it.
        ColourSlot::MagFlag => u8::from(is_mag),
        // This generation addresses that byte as a colour slot: `0x00` is the
        // panel, `0x01` the WASD zone. Sending the flag (`1` for a `MAG_*`
        // effect code) writes the WASD zone and leaves the rest of the board
        // showing its previous colour — measured through a camera on a
        // PH18-73 on 2026-12-05 (`docs/PH18-73-FINDINGS.md` §16).
        ColourSlot::Panel => 0x00,
    };
    let mut r4 = [0u8, 0x14, 0x00, slot, color.0, color.1, color.2, 0x00, 0];
    let sum4 = slot
        .wrapping_add(color.0)
        .wrapping_add(color.1)
        .wrapping_add(color.2)
        .wrapping_add(0x14);
    r4[8] = checksum(sum4);

    let mut reports = vec![HEADER_REPORTS[0], HEADER_REPORTS[1]];
    if let Some(zone) = quirks.brightness_zone {
        // `Off` on this keyboard is darkness, not a mode byte: sending effect
        // code `0x40` leaves the panel lit at whatever it was showing, while
        // the zone's own percent at 0 turns it off (measured luminance 1.0
        // against 13.5, both directions, 2026-12-05).
        let percent = if effect == KeyboardEffect::Off { 0 } else { brightness_byte };
        reports.push(zone_brightness_frame(zone, percent));
    }
    // A second colour frame, same colour, in the block's own slot. This keyboard
    // keeps the WASD keys in a colour slot of their own: an arm that sent nothing
    // but that frame lit them, the arm beside it that omitted it left them dark
    // while the panel stayed lit the whole time (findings §30). The vendor
    // captures' per-zone brightness frame for the same zone is not sent - it
    // switched the block off at 0 %, 25 % and 100 %, in both orders.
    let wasd = quirks.wasd_slot.map(|slot| {
        let mut frame = r4;
        frame[3] = slot;
        let sum = slot
            .wrapping_add(color.0)
            .wrapping_add(color.1)
            .wrapping_add(color.2)
            .wrapping_add(0x14);
        frame[8] = checksum(sum);
        frame
    });
    reports.extend([r3, r4]);
    reports.extend(wasd);
    reports
}


/// The per-key frame that shows `effect` on the `766A`-`766E` family, or
/// `None` for an effect that frame cannot show (every animated one, which
/// keeps the effect sequence).
///
/// That family ignores the effect sequence for a solid colour: v0.4.0 sent
/// `08 02 41` there and nothing changed, while the per-key frame lit the
/// whole keyboard (issue #76). Off is the same frame, black at brightness 0.
fn direct_frame_for(
    effect: KeyboardEffect,
    brightness_pct: u8,
    color: (u8, u8, u8),
) -> Option<sunrex::DirectFrame> {
    match effect {
        KeyboardEffect::Static => Some(sunrex::direct_frame(color, brightness_pct)),
        KeyboardEffect::Off => Some(sunrex::direct_frame((0, 0, 0), 0)),
        _ => None,
    }
}

/// Writes a per-key frame without logging a line for it, for the software animation, which
/// sends several a second. Failures still log, through the report writer.
fn write_direct_frame(file: &File, path: &Path, frame: &sunrex::DirectFrame) -> Result<(), String> {
    let mut writer = file.try_clone().map_err(|e| e.to_string())?;
    sunrex::send(
        frame,
        |report| write_output_report(&mut writer, path, report),
        |report| crate::hardware::hid_rgb::set_feature(file, report),
        std::thread::sleep,
    )
}

/// Sends a per-key frame on the keyboard's vendor node, in the driver's order
/// and with its pauses (`sunrex::send`).
fn send_direct_frame(file: &File, path: &Path, frame: &sunrex::DirectFrame) -> Result<(), String> {
    write_direct_frame(file, path, frame).map_err(|error| {
        crate::hardware::applog::error(&format!(
            "Per-key HID lighting frame failed on {}: {}",
            path.display(),
            error
        ));
        error
    })?;
    crate::hardware::applog::info(&format!(
        "Per-key HID lighting frame applied via {}",
        path.display()
    ));
    Ok(())
}

/// The chassis whose `05AF:766A`-`766E` keyboard is animated by the app (issue #76).
const SOFT_ANIMATION_MODELS: &[&str] = &["PT14-51"];

/// Whether `product` on this chassis is a keyboard that gets software animations: the
/// `05AF:766A`-`766E` (`sunrex::is_software_animation_keyboard`) of a PT14-51. Both must hold;
/// the chassis answer comes in so a test can cover every pair.
fn software_animation_for(product: u16, chassis_matches: bool) -> bool {
    chassis_matches && sunrex::is_software_animation_keyboard(KEYBOARD_VENDOR, product)
}

fn software_animation_chassis() -> bool {
    static CHASSIS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CHASSIS.get_or_init(|| crate::hardware::sysinfo::product_matches(SOFT_ANIMATION_MODELS))
}

/// True on a PT14-51 whose keyboard is a `05AF:766A`-`766E`: its animations are drawn by the app,
/// its native effects are never sent, and its backlight is blanked by the app when idle.
/// One line saying whether the app draws this machine's keyboard animations and, if not, which
/// of the three conditions failed, with what was read. Pure: `product` is the id of the
/// keyboard node found (`None` when there is none), `dmi` the DMI product name.
pub fn software_animation_verdict(product: Option<u16>, chassis_matches: bool, dmi: &str) -> String {
    let keyboard = match product {
        Some(p) => format!("{KEYBOARD_VENDOR:04X}:{p:04X}"),
        None => "none found".to_string(),
    };
    let on = product.is_some_and(|p| software_animation_for(p, chassis_matches));
    let accepted = SOFT_ANIMATION_MODELS.join(", ");
    if on {
        return format!(
            "Software animation: ACTIVE (keyboard {keyboard}, DMI product_name {dmi:?})"
        );
    }
    let why = match product {
        None => "no Sunrex keyboard node was found".to_string(),
        Some(p) if !sunrex::is_software_animation_keyboard(KEYBOARD_VENDOR, p) => {
            "the keyboard id is not in 05AF:766A-766E".to_string()
        }
        Some(_) => format!("the DMI product_name has no whole word equal to {accepted}"),
    };
    format!(
        "Software animation: inactive, {why} (keyboard {keyboard}, DMI product_name {dmi:?}, needs 05AF:766A-766E on {accepted})"
    )
}

/// [`software_animation_verdict`] for this machine, as read now.
pub fn software_animation_report() -> String {
    software_animation_verdict(
        find_hidraw_with_product(DeviceKind::Keyboard).map(|(_, product)| product),
        software_animation_chassis(),
        predator_sense_protocol::dmi::product_name(),
    )
}

/// Writes [`software_animation_report`] to the app log, once per start.
pub fn log_software_animation_status() {
    crate::hardware::applog::info(&software_animation_report());
}

pub fn software_animation_keyboard() -> bool {
    software_animation_chassis()
        && find_hidraw_with_product(DeviceKind::Keyboard)
            .is_some_and(|(_, product)| software_animation_for(product, true))
}

/// The one animation running on that keyboard.
static SOFT_ANIMATION: sunrex_soft::Runner = sunrex_soft::Runner::new();

/// The animation a native effect stands for on the keyboard that draws its own: only Breathing
/// and Wave are drawn. Everything else shows the solid colour.
fn soft_look(effect: KeyboardEffect) -> Option<sunrex_soft::Look> {
    match effect {
        KeyboardEffect::Breathing => Some(sunrex_soft::Look::Breathing),
        KeyboardEffect::Wave => Some(sunrex_soft::Look::Wave),
        _ => None,
    }
}

/// What a request becomes on the keyboard that draws its own effects: the animation for
/// Breathing and Wave, Off as it is, and a solid colour for every other effect (never the
/// native sequence, which darkens the keys one seventh at a time). `None` is the frame to send.
fn soft_plan(
    effect: KeyboardEffect,
    brightness_pct: u8,
    speed: u8,
    reverse: bool,
    color: (u8, u8, u8),
) -> Result<sunrex_soft::Params, sunrex::DirectFrame> {
    match (soft_look(effect), effect) {
        (Some(look), _) => Ok(sunrex_soft::Params { look, color, brightness_pct, speed, reverse }),
        (None, KeyboardEffect::Off) => Err(sunrex::direct_frame((0, 0, 0), 0)),
        (None, _) => Err(sunrex::direct_frame(color, brightness_pct)),
    }
}

/// Ends the software animation, if one runs. Called before anything else is written to that
/// keyboard, so that no animation frame lands after it.
pub fn stop_software_animation() {
    SOFT_ANIMATION.stop(false);
}

/// The keyboard's backlight while the idle timer has it dark.
static IDLE_BLANKING: super::blanking::Blanking = super::blanking::Blanking::new();

/// True while the idle watcher holds this keyboard dark.
pub fn idle_is_blanked() -> bool {
    IDLE_BLANKING.is_blanked()
}

/// Turns the keyboard dark for the idle timer, given what it shows (`saved`, the config's
/// record). With no record there is nothing to bring back, so nothing is darkened. The
/// animation, if any, ends first.
pub fn idle_blank(saved: Option<&crate::config::MagicRgbKeyboardState>) -> Result<(), String> {
    IDLE_BLANKING.set(true, || {
        if saved.is_none() {
            return Ok(());
        }
        set_keyboard_effect(KeyboardEffect::Off, 0, 0, false, 0, 0, 0)
    })
}

/// Lights the keyboard again after [`idle_blank`], with what it showed, animation included.
pub fn idle_unblank(saved: Option<&crate::config::MagicRgbKeyboardState>) -> Result<(), String> {
    IDLE_BLANKING.set(false, || match saved {
        None => Ok(()),
        Some(state) => {
            let sent = crate::hardware::lighting_model::magic_keyboard_command(state);
            set_keyboard_effect(
                sent.effect,
                sent.brightness,
                sent.speed,
                sent.reverse,
                sent.red,
                sent.green,
                sent.blue,
            )
        }
    })
}

/// At exit on that keyboard: an animation, or a dark idle blank, would stay as the last frame
/// until the app runs again, so the keyboard gets its saved colour as a solid (an animation's
/// colour, or what the idle timer darkened). A still colour already showing is left alone.
pub fn at_exit(saved: Option<&crate::config::MagicRgbKeyboardState>) {
    if !software_animation_keyboard() {
        return;
    }
    let animated = SOFT_ANIMATION.is_running();
    let dark = IDLE_BLANKING.is_blanked();
    SOFT_ANIMATION.stop(false);
    if !(animated || dark) {
        return;
    }
    let Some(state) = saved else {
        return;
    };
    let sent = crate::hardware::lighting_model::magic_keyboard_command(state);
    let effect = if soft_look(sent.effect).is_some() {
        KeyboardEffect::Static
    } else {
        sent.effect
    };
    if let Err(e) =
        set_keyboard_effect(effect, sent.brightness, 0, false, sent.red, sent.green, sent.blue)
    {
        crate::hardware::applog::error(&format!("exit: the keyboard's colour was not put back: {e}"));
    }
}

/// Apply a keyboard lighting effect. One call fully replaces whatever effect
/// was active before - the controller keeps looping it on its own until the
/// next write, same as the ENEK5130 path in `hid_rgb.rs`.
pub fn set_keyboard_effect(
    effect: KeyboardEffect,
    brightness_pct: u8,
    speed: u8,
    reverse: bool,
    red: u8,
    green: u8,
    blue: u8,
) -> Result<(), String> {
    let (path, product) = find_hidraw_with_product(DeviceKind::Keyboard)
        .ok_or_else(|| t("magic_rgb_err_device_not_found").to_string())?;
    let file = open_node(DeviceKind::Keyboard, &path)?;
    let per_key_family = find_hidraw_direct_keyboard().is_some();
    if software_animation_for(product, software_animation_chassis()) {
        // The PT14-51's 766A-766E: the native effects darken the keys one seventh at a time, so
        // they are never sent. Whatever ran before ends first, then Breathing and Wave are
        // drawn here and everything else is a frame (issue #76).
        SOFT_ANIMATION.stop(false);
        return match soft_plan(effect, brightness_pct, speed, reverse, (red, green, blue)) {
            Err(frame) => send_direct_frame(&file, &path, &frame),
            Ok(params) => {
                let (writer_path, frame_path) = (path.clone(), path);
                SOFT_ANIMATION.start(
                    params,
                    move |frame| write_direct_frame(&file, &writer_path, frame),
                    |line| crate::hardware::applog::error(line),
                );
                crate::hardware::applog::info(&format!(
                    "Software {:?} animation started via {}",
                    params.look,
                    frame_path.display()
                ));
                Ok(())
            }
        };
    }
    if per_key_family {
        if let Some(frame) = direct_frame_for(effect, brightness_pct, (red, green, blue)) {
            return send_direct_frame(&file, &path, &frame);
        }
    }
    // On the 766A-766E family the driver sends the init output report first,
    // sends the whole effect sequence twice 15 ms apart and keeps brightness
    // in 0..=0x32 (issue #76). Other keyboards keep the single sequence that
    // was confirmed on them.
    let brightness = if per_key_family {
        brightness_byte(brightness_pct)
    } else {
        brightness_pct
    };
    let reports = keyboard_reports(effect, brightness, speed, reverse, (red, green, blue), per_key_family, keyboard_quirks(product));
    if per_key_family {
        let mut writer = file.try_clone().map_err(|e| e.to_string())?;
        write_output_report(&mut writer, &path, &init_report())?;
        std::thread::sleep(WRITE_GAP);
        send_sequence(DeviceKind::Keyboard, &file, &path, &reports)?;
        std::thread::sleep(REPORT_GAP);
    }
    send_sequence(DeviceKind::Keyboard, &file, &path, &reports)

}

/// The two grammars a Darfon cover logo is known to be driven with.
///
/// `Sunrex` is what this project shipped before the PH18-73 lane: the
/// keyboard's two transaction headers, then a keyboard-shaped colour report
/// and a keyboard-shaped effect report. It remains the default for every logo
/// product id, because on the machines that carry the others it is the layout
/// they have been running with, and nothing in this lane has measured them.
///
/// `DarfonClass` is what the logo class in `DarfonUSBController.dll`
/// (builder `0x180002020`) sends for its own product: a mode frame, then one
/// colour frame per lamp. It is turned on only for the product that class
/// serves and on whose hardware it was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogoLayout {
    Sunrex,
    DarfonClass,
}

/// The logo products driven with [`LogoLayout::DarfonClass`].
///
/// `0d62:a01a` is the PH18-73's cover logo: the driver whose class was
/// transcribed, and the device where a camera saw the layout work - asking
/// green moved it from red-dominant `(85, 27, 33)` to green-dominant
/// `(13, 49, 34)`, while the `Sunrex` frames left it red and only brighter
/// (`docs/PH18-73-FINDINGS.md` §15). Other Darfon logos may well speak this
/// grammar; the day one reports it, it joins this list rather than replacing
/// it, which is why the dispatch is a product test and not a blanket change.
const CLASS_LAYOUT_LOGO_PRODUCTS: &[u16] = &[0xA01A];

fn logo_layout(product: u16) -> LogoLayout {
    if CLASS_LAYOUT_LOGO_PRODUCTS.contains(&product) {
        LogoLayout::DarfonClass
    } else {
        LogoLayout::Sunrex
    }
}

/// The logo's reports in the `DarfonClass` layout: the class's own mode frame,
/// then one colour report per lamp - see [`darfon::logo_command`].
///
/// `brightness_pct` rides byte 4 of the mode frame, the same slot the ring's
/// driver frame carries its percent in. `speed` has no field in this grammar.
fn class_logo_frames(effect: Option<LogoEffect>, brightness_pct: u8, color: (u8, u8, u8)) -> Vec<[u8; REPORT_LEN]> {
    let (mode, brightness, color) = match effect {
        None => (darfon::LOGO_MODE_OFF, 0, (0, 0, 0)),
        Some(effect) => (effect.wire_code(), brightness_pct.min(100), color),
    };
    darfon::logo_command(mode, brightness, color)
        .into_iter()
        .map(with_report_id)
        .collect()
}

/// The logo's reports in the layout this project shipped before the PH18-73
/// lane, restored verbatim for the products that had it. Its own comments are
/// the upstream ones, kept because they record how the checksum byte was
/// located.
fn logo_reports(effect: LogoEffect, brightness_pct: u8, speed: u8, color: (u8, u8, u8)) -> [[u8; REPORT_LEN]; 4] {
    let code = effect.wire_code();
    let speed_byte = 10u8.saturating_sub(speed.min(9));
    let brightness_byte = brightness_pct.min(100);

    // Color report: unlike the keyboard, this one's checksum lands on byte7,
    // not byte8 - the logo has one fewer meaningful field (no per-zone/MAG
    // flag, it's a single LED), so the whole report is one byte shorter in
    // practice even though it's still sent as a 9-byte buffer.
    let sum_color = color.0.wrapping_add(color.1).wrapping_add(color.2).wrapping_add(0x14);
    let r3 = [
        0x00,
        0x14,
        0x00,
        color.0,
        color.1,
        color.2,
        0x00,
        checksum(sum_color),
        0x00,
    ];

    // Effect+speed report. `param_4` (a 2nd/direction parameter on the
    // keyboard) never has a meaningful value for a single-LED logo, so it's
    // fixed at 0 here - byte7 is always 1 (0 + 1) and the checksum below
    // includes it as a literal to stay traceable against the documented
    // formula (`~(effect_code + 9 + param_4 + 1 + brightness + speed_byte)`).
    let param4: u8 = 0;
    let sum_effect = code
        .wrapping_add(9)
        .wrapping_add(param4)
        .wrapping_add(1)
        .wrapping_add(brightness_byte)
        .wrapping_add(speed_byte);
    let r4 = [
        0x00,
        0x08,
        0x00,
        code,
        speed_byte,
        brightness_byte,
        0x01,
        param4 + 1,
        checksum(sum_effect),
    ];

    [HEADER_REPORTS[0], HEADER_REPORTS[1], r3, r4]
}

/// The logo's dedicated "off" sequence - unlike the keyboard (which turns
/// itself off by name), this device has one, and it is what a PH16-72 report
/// recorded as leaving the logo dark.
const LOGO_OFF_REPORTS: [[u8; REPORT_LEN]; 4] = [
    HEADER_REPORTS[0],
    HEADER_REPORTS[1],
    [0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xEB],
    [0x00, 0x08, 0x00, 0x01, 0x01, 0x00, 0x01, 0x00, 0xF4],
];

fn logo_frames(effect: Option<LogoEffect>, brightness_pct: u8, speed: u8, color: (u8, u8, u8), layout: LogoLayout) -> Vec<[u8; REPORT_LEN]> {
    match layout {
        LogoLayout::DarfonClass => class_logo_frames(effect, brightness_pct, color),
        LogoLayout::Sunrex => match effect {
            None => LOGO_OFF_REPORTS.to_vec(),
            Some(effect) => logo_reports(effect, brightness_pct, speed, color).to_vec(),
        },
    }
}

/// Whether the logo here has the `Snake` effect: watched on `0d62:a01a` only.
pub fn logo_has_snake() -> bool {
    find_hidraw_with_product(DeviceKind::Logo)
        .is_some_and(|(_, product)| logo_layout(product) == LogoLayout::DarfonClass)
}

/// Applies a logo effect, or turns it off (`effect: None`).
///
/// The grammar is chosen from the product id of the node actually opened, so a
/// PH18-73 gets the class layout and every other Darfon logo keeps the
/// sequence it had before this lane.
pub fn set_logo(effect: Option<LogoEffect>, brightness_pct: u8, speed: u8, color: (u8, u8, u8)) -> Result<(), String> {
    let (path, product) = find_hidraw_with_product(DeviceKind::Logo)
        .ok_or_else(|| t("magic_rgb_err_device_not_found").to_string())?;
    let file = open_node(DeviceKind::Logo, &path)?;
    let reports = logo_frames(effect, brightness_pct, speed, color, logo_layout(product));
    send_sequence(DeviceKind::Logo, &file, &path, &reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verdict_names_which_condition_failed() {
        let on = software_animation_verdict(Some(0x766A), true, "Predator PT14-51");
        assert!(on.contains("ACTIVE") && on.contains("05AF:766A"), "{on}");
        let no_node = software_animation_verdict(None, true, "PT14-51");
        assert!(no_node.contains("inactive") && no_node.contains("no Sunrex keyboard"), "{no_node}");
        let wrong_id = software_animation_verdict(Some(0x666A), true, "PT14-51");
        assert!(wrong_id.contains("not in 05AF:766A-766E") && wrong_id.contains("05AF:666A"), "{wrong_id}");
        let wrong_dmi = software_animation_verdict(Some(0x766D), false, "Predator PT14-52T");
        assert!(wrong_dmi.contains("DMI product_name has no whole word"), "{wrong_dmi}");
        assert!(wrong_dmi.contains("Predator PT14-52T"), "{wrong_dmi}");
    }

    #[test]
    fn software_animation_needs_the_766_family_and_a_pt14_51_chassis() {
        // the pairs: 766D measured, 766A reported (issue #76)
        for product in 0x766A..=0x766E {
            assert!(software_animation_for(product, true), "{product:#x}");
            assert!(!software_animation_for(product, false), "{product:#x}");
        }
        // right keyboard, wrong chassis (a 766D in another model keeps the native path)
        assert!(!software_animation_for(0x766D, false));
        // right chassis, any other keyboard of the family or of another generation
        for product in [
            0x666A, 0x666D, 0x866D, 0x767D, 0x867D, 0x668A, 0x7669, 0x766F,
        ] {
            assert!(!software_animation_for(product, true), "{product:#x}");
            assert!(!software_animation_for(product, false), "{product:#x}");
        }
        // the chassis list is exactly the PT14-51 (no PT14-52T, no look-alike)
        assert_eq!(SOFT_ANIMATION_MODELS, &["PT14-51"]);
        assert!(predator_sense_protocol::dmi::matches_model("PT14-51", SOFT_ANIMATION_MODELS));
        assert!(!predator_sense_protocol::dmi::matches_model("PT14-52T", SOFT_ANIMATION_MODELS));
        assert!(!predator_sense_protocol::dmi::matches_model("PT14-510", SOFT_ANIMATION_MODELS));
    }

    #[test]
    fn on_the_766d_only_breathing_and_wave_animate_and_nothing_native_is_sent() {
        let red = (200, 10, 20);
        for effect in [KeyboardEffect::Breathing, KeyboardEffect::Wave] {
            let params = soft_plan(effect, 70, 4, true, red).expect("animates");
            assert_eq!(
                (params.color, params.brightness_pct, params.speed, params.reverse),
                (red, 70, 4, true)
            );
        }
        // Off is the dark frame, every other effect the solid colour: a frame, never `08 02`
        assert_eq!(
            soft_plan(KeyboardEffect::Off, 70, 4, false, red).unwrap_err(),
            sunrex::direct_frame((0, 0, 0), 0)
        );
        for effect in [
            KeyboardEffect::Static,
            KeyboardEffect::Snake,
            KeyboardEffect::Neon,
            KeyboardEffect::Spot,
            KeyboardEffect::Star,
            KeyboardEffect::Rainbow,
            KeyboardEffect::Slash,
            KeyboardEffect::Zoom,
            KeyboardEffect::Slash1,
            KeyboardEffect::Slash2,
            KeyboardEffect::Slash3,
            KeyboardEffect::Slash4,
            KeyboardEffect::RowWave,
            KeyboardEffect::Swiping,
        ] {
            assert_eq!(
                soft_plan(effect, 70, 4, false, red).unwrap_err(),
                sunrex::direct_frame(red, 70),
                "{effect:?}"
            );
        }
    }

    #[test]
    fn the_other_per_key_keyboards_still_get_the_native_sequence_for_animated_effects() {
        // `direct_frame_for` is what they use: a frame only for Static and Off
        for effect in [KeyboardEffect::Breathing, KeyboardEffect::Wave, KeyboardEffect::Neon] {
            assert!(direct_frame_for(effect, 50, (1, 2, 3)).is_none());
        }
    }

    #[test]
    fn parses_hid_id_from_a_real_uevent_block() {
        let uevent = "DRIVER=hid-generic\nHID_ID=0003:000005AF:0000666A\nHID_NAME=Sunrex\n";
        assert_eq!(parse_hid_id(uevent), Some((0x05AF, 0x666A)));
    }

    #[test]
    fn recognizes_every_documented_keyboard_generation() {
        for base in KEYBOARD_PRODUCT_BASES {
            for offset in 0..5u16 {
                assert!(is_known(DeviceKind::Keyboard, KEYBOARD_VENDOR, base + offset, true));
            }
        }
        assert!(!is_known(DeviceKind::Keyboard, KEYBOARD_VENDOR, 0x0117, true)); // AcerUSBController, different device
        assert!(!is_known(DeviceKind::Keyboard, 0x0D62, 0x666A, true)); // right PID, wrong vendor
    }

    // Issues #44/#76 (G-911, PT14-51/Aethon 700): what that family's effects
    // take from the decompile of SunrexUSBKeyboard.dll.

    #[test]
    fn brightness_scales_percent_to_the_driver_range() {
        assert_eq!(brightness_byte(0), 0);
        assert_eq!(brightness_byte(100), 0x32);
        assert_eq!(brightness_byte(60), 0x1E);
        assert_eq!(brightness_byte(250), 0x32);
    }

    #[test]
    fn init_report_is_65_bytes_41_01() {
        let r = init_report();
        assert_eq!(r.len(), 65);
        assert_eq!(&r[..4], &[0x00, 0x41, 0x01, 0x00]);
        assert!(r[3..].iter().all(|b| *b == 0));
    }

    #[test]
    fn descriptor_usage_page_reads_the_first_global_item() {
        // 06 02 FF = Usage Page (0xFF02), 09 01 = Usage, A1 01 = Collection.
        assert_eq!(
            sunrex::descriptor_usage_page(&[0x06, 0x02, 0xFF, 0x09, 0x01, 0xA1, 0x01]),
            Some(0xFF02)
        );
        // 05 01 = Usage Page (Generic Desktop), one data byte.
        assert_eq!(
            sunrex::descriptor_usage_page(&[0x05, 0x01, 0x09, 0x06]),
            Some(0x0001)
        );
        assert_eq!(sunrex::descriptor_usage_page(&[]), None);
        // A long item is not parsed.
        assert_eq!(sunrex::descriptor_usage_page(&[0xFE, 0x01, 0x02]), None);
    }

    #[test]
    fn direct_keyboard_family_is_the_confirmed_766_range_only() {
        for product in 0x766A..0x766F {
            assert!(DIRECT_KEYBOARD_PRODUCTS.contains(&product));
        }
        // The other confirmed zone/effect-only bases must NOT be treated as
        // per-key - sending a 552-byte Direct buffer sized for a different
        // physical layout to one of these would light up the wrong keys.
        for base in [0x666Au16, 0x667A, 0x668A, 0x866A, 0x867A, 0x868A] {
            assert!(!DIRECT_KEYBOARD_PRODUCTS.contains(&base));
        }
    }

    #[test]
    fn the_766_family_shows_static_and_off_through_the_per_key_frame() {
        // Static: the colour on every key, at the page's brightness.
        let frame = direct_frame_for(KeyboardEffect::Static, 100, (0, 0, 255)).unwrap();
        assert_eq!(frame, sunrex::direct_frame((0, 0, 255), 100));
        assert_eq!(&frame.leds[0][1..5], &[0x00, 0x00, 0x00, 0xFF]);
        assert_eq!(frame.terminator, [0x00, 0x08, 0x02, 0x33, 0x05, 0x32, 0x08, 0x01, !(0x4Bu8 + 0x32)]);
        // Off: the same frame, black and at brightness 0.
        let off = direct_frame_for(KeyboardEffect::Off, 80, (255, 255, 255)).unwrap();
        assert_eq!(off, sunrex::direct_frame((0, 0, 0), 0));
        // Animated effects keep the effect sequence.
        for effect in [KeyboardEffect::Breathing, KeyboardEffect::Wave, KeyboardEffect::Rainbow] {
            assert_eq!(direct_frame_for(effect, 100, (255, 0, 0)), None);
        }
    }



    /// The hotkey service replays the PH18-73 keyboard from the protocol
    /// crate's own copy of this sequence (`sunrex::ph18_73_effect_reports`).
    /// The two must stay byte-identical, and the saved effect name must map
    /// to the same wire code, for every effect and parameter.
    #[test]
    fn the_protocol_crates_ph18_73_sequence_equals_the_guis() {
        use KeyboardEffect::*;
        let all = [
            Off, Static, Breathing, Wave, Snake, Neon, Spot, Star, Rainbow, Slash, Zoom, Slash1,
            Slash2, Slash3, Slash4, RowWave, Swiping,
        ];
        for effect in all {
            let code = sunrex::effect_wire_code(&format!("{effect:?}"))
                .unwrap_or_else(|| panic!("{effect:?} has no protocol wire code"));
            assert_eq!(code, effect.wire_code(), "{effect:?}");
            for (brightness, speed, reverse, color) in [
                (0, 0, false, (0, 0, 0)),
                (62, 4, true, (10, 20, 30)),
                (100, 9, false, (255, 0, 128)),
                (130, 15, true, (255, 255, 255)),
            ] {
                let gui = keyboard_reports(effect, brightness, speed, reverse, color, false, keyboard_quirks(0x867B));
                let protocol = sunrex::ph18_73_effect_reports(code, brightness, speed, reverse, color);
                assert_eq!(gui, protocol, "{effect:?} {brightness} {speed} {reverse}");
            }
        }
    }

    #[test]
    fn the_keyboard_lookup_takes_the_vendor_interface_of_a_four_interface_board() {
        // A planted `05af:867b` with the four interfaces this chassis really
        // has, listed in the order the kernel reports them: the lookup must
        // land on the `0xFF02` one, because that is where this generation's
        // headers, brightness and colour frames are accepted. Pinning this
        // also pins `sunrex::VENDOR_USAGE_PAGE` as a runtime lever, not a
        // comment - an arm that changes it must go red here.
        let root = std::env::temp_dir().join(format!("psense-kbif-{}", std::process::id()));
        let class = root.join("sys");
        let dev = root.join("dev");
        std::fs::create_dir_all(&dev).unwrap();
        let uevent = "HID_ID=0003:000005AF:0000867B\n";
        for (name, page) in [
            ("hidraw0", [0x06u8, 0x89, 0xFF]),
            ("hidraw1", [0x06, 0x00, 0xFF]),
            ("hidraw2", [0x05, 0xFF, 0x09]),
            ("hidraw3", [0x06, 0x02, 0xFF]),
        ] {
            let dir = class.join(name);
            std::fs::create_dir_all(dir.join("device")).unwrap();
            std::fs::write(dir.join("device/uevent"), uevent).unwrap();
            std::fs::write(dir.join("device/report_descriptor"), page).unwrap();
        }
        let found = find_in_class(&class, &dev, DeviceKind::Keyboard, false).expect("a keyboard interface");
        assert_eq!(found.0, dev.join("hidraw3"));
        assert_eq!(found.1, 0x867B);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_measured_keyboard_addresses_a_colour_slot_not_the_mag_flag() {
        // `Static` is `MAG_STATIC` (0x41), so the flag law would put a `1` in
        // byte 3 - the WASD colour slot on this device.
        assert_eq!(keyboard_quirks(0x867B).colour_slot, ColourSlot::Panel);
        assert_eq!(keyboard_quirks(0x867B).brightness_zone, Some(0x01));
        for product in [0x766Au16, 0x766E, 0x666A] {
            assert_eq!(keyboard_quirks(product).colour_slot, ColourSlot::MagFlag, "{product:#06x}");
        }
        let panel = keyboard_reports(KeyboardEffect::Static, 100, 0, false, (0, 0, 255), false, keyboard_quirks(0x867B));
        let flagged = keyboard_reports(KeyboardEffect::Static, 100, 0, false, (0, 0, 255), false, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        // The 0x867B sequence carries the per-zone brightness frame the other
        // keyboards do not, so its colour report is the fifth frame.
        assert_eq!(panel[4][3], 0x00, "panel colour slot");
        assert_eq!(flagged[3][3], 0x01, "the MAG_* flag, unchanged elsewhere");
        assert_eq!(&panel[4][..3], &flagged[3][..3]);
        assert_eq!(&panel[4][4..8], &flagged[3][4..8], "only byte 3 may differ, plus the checksum that covers it");
        // The checksum follows the byte it covers: the two frames cannot share one.
        assert_ne!(panel[4][8], flagged[3][8]);
    }

    #[test]
    fn the_colour_slot_fix_reproduces_the_frame_the_camera_saw_work() {
        // The frame whose whole-board effect is shown in docs/PH18-73-FINDINGS.md
        // §16, byte for byte: `14 00 00 00 ff 00 00` plus `!sum`.
        let reports = keyboard_reports(KeyboardEffect::Static, 100, 0, false, (0, 0xFF, 0), false, keyboard_quirks(0x867B));
        // checksum: 0x14 + 0xFF wraps to 0x13, complement 0xEC
        assert_eq!(reports[4], [0x00, 0x14, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0xEC]);
    }

    #[test]
    fn off_on_a_zone_brightness_keyboard_is_zero_percent_not_a_mode_byte() {
        let on = keyboard_reports(KeyboardEffect::Static, 70, 0, false, (10, 20, 30), false, keyboard_quirks(0x867B));
        let off = keyboard_reports(KeyboardEffect::Off, 70, 0, false, (10, 20, 30), false, keyboard_quirks(0x867B));
        assert_eq!(on[2][5], 70, "the slider's percent rides the zone frame");
        assert_eq!(off[2][5], 0, "and Off drives it to zero");
        assert_eq!(&off[..2], &on[..2], "the headers stay");
    }

    #[test]
    fn the_brightness_frame_is_the_one_the_camera_measured() {
        // `08 02 01 0A <pct> 00 00 ck` sits between the headers and the effect
        // report, and only for the product that needs it.
        let reports = keyboard_reports(KeyboardEffect::Static, 62, 0, false, (0, 0, 0), false, keyboard_quirks(0x867B));
        assert_eq!(reports.len(), 6, "headers, brightness, effect, panel colour, WASD colour");
        assert_eq!(reports[2], [0x00, 0x08, 0x02, 0x01, 0x0A, 62, 0x00, 0x00, 0xAC]);
        let plain = keyboard_reports(KeyboardEffect::Static, 62, 0, false, (0, 0, 0), false, keyboard_quirks(0x766A));
        assert_eq!(plain.len(), 4, "other keyboards send what they always sent");
        assert_eq!(plain[2], [0x00, 0x08, 0x02, 0x41, 10, 62, 0x00, 0x00, 0x6C]);
    }

    #[test]
    fn the_wasd_block_gets_the_same_colour_in_its_own_slot() {
        // Seen on the machine, 2026-12-05 (findings §30): an arm that wrote nothing
        // but `14 00 01 00 00 ff 00` over a lit panel made the four keys blue, and
        // the arm beside it - identical except for that one frame - left them dark.
        let reports = keyboard_reports(
            KeyboardEffect::Static,
            100,
            0,
            false,
            (0x00, 0x00, 0xFF),
            false,
            keyboard_quirks(0x867B),
        );
        assert_eq!(reports.len(), 6, "one colour frame per colour slot");
        let (panel, wasd) = (&reports[4], &reports[5]);
        assert_eq!(&panel[..3], &wasd[..3], "same report shape");
        assert_eq!(&panel[4..7], &wasd[4..7], "and the same colour");
        assert_eq!(panel[3], 0x00, "the panel slot");
        assert_eq!(wasd[3], 0x01, "the block's own slot");
        for frame in [panel, wasd] {
            let sum = frame[1..8].iter().fold(0u8, |acc, byte| acc.wrapping_add(*byte));
            assert_eq!(frame[8], !sum, "each frame checksums its own slot byte");
        }
        // The vendor captures' per-zone brightness frame for that zone is measured
        // to switch the block off - at 0 %, 25 % and 100 %, before or after the
        // colour - so nothing in the sent sequence may be that frame.
        assert!(
            !reports
                .iter()
                .any(|f| f[1] == 0x08 && f[2] == 0x02 && f[3] == 0x4F),
            "zone-4F frames stay unsent"
        );
        let other = keyboard_reports(
            KeyboardEffect::Static,
            100,
            0,
            false,
            (0, 0, 0xFF),
            false,
            keyboard_quirks(0x766A),
        );
        assert_eq!(other.len(), 4, "no second colour frame for a keyboard never measured to need one");
    }

    #[test]
    fn the_logo_mode_bytes_are_the_class_table_and_the_watched_ones() {
        // 0x01 holds a colour (watched), 0x02 is the class's BREATHING and left
        // the logo showing nothing on a PH18-73 (which is the "breathing stays
        // off" report), 0x03 and 0x04 light it; the colour cycling this file
        // once recorded for those two has not been reproduced under the
        // corrected window design, and is marked unconfirmed rather than
        // asserted (findings §23). Off is not a mode here: the logo's dark
        // state is written by `darfon::LOGO_MODE_OFF` with black lamp frames.
        assert_eq!(LogoEffect::Static.wire_code(), 0x01);
        assert_eq!(LogoEffect::Breathing.wire_code(), 0x02);
        assert_eq!(LogoEffect::Snake.wire_code(), 0x03);
        assert_eq!(LogoEffect::Wave.wire_code(), 0x04);
        // And they reach the wire through the class layout unchanged.
        let frames = logo_frames(Some(LogoEffect::Snake), 100, 0, (0xff, 0, 0), LogoLayout::DarfonClass);
        assert_eq!(frames[0], with_report_id(darfon::logo_mode_frame(0x03, 100)));
        assert_eq!(frames.len(), darfon::LOGO_FRAMES);
    }

    #[test]
    fn the_logo_grammar_is_chosen_by_product_id() {
        // The class layout is on for the product it was transcribed from and
        // verified on, and for nothing else: a PH18-73 gets the per-lamp
        // frames, every other Darfon logo keeps the pre-lane sequence.
        assert_eq!(logo_layout(0xA01A), LogoLayout::DarfonClass);
        for product in LOGO_PRODUCTS {
            if *product != 0xA01A {
                assert_eq!(logo_layout(*product), LogoLayout::Sunrex, "{product:#06x}");
            }
        }
    }

    #[test]
    fn the_two_logo_layouts_are_actually_different_bytes() {
        // Guards the dispatch: if both layouts ever produce the same sequence
        // the product test stops meaning anything and this lane is a no-op.
        let class = logo_frames(Some(LogoEffect::Static), 100, 0, (0, 255, 0), LogoLayout::DarfonClass);
        let sunrex = logo_frames(Some(LogoEffect::Static), 100, 0, (0, 255, 0), LogoLayout::Sunrex);
        assert_eq!(class.len(), darfon::LOGO_FRAMES);
        assert_eq!(sunrex.len(), 4);
        assert_ne!(class, sunrex);
        assert_ne!(class[0], sunrex[0]);
    }

    // The pre-lane layout, pinned to the bytes upstream shipped so the
    // scoping above can be read as "unchanged for other models".
    #[test]
    fn logo_static_cyan_matches_a_hand_computed_sequence() {
        let reports = logo_reports(LogoEffect::Static, 100, 0, (0, 220, 255));
        assert_eq!(reports[0], HEADER_REPORTS[0]);
        assert_eq!(reports[1], HEADER_REPORTS[1]);
        // Checksum on byte7, not byte8 (see logo_reports doc comment).
        // Hand-computed and written as literals here: upstream's version of
        // this cell recomputed the expectation with the same `!sum` expression
        // the code uses, so it could not fail if the formula changed.
        //   colour: 0 + 220 + 255 = 475 -> 219, + 0x14 = 239 -> !239 = 0x10
        //   effect: 1 + 9 + 0 + 1 + 100 + 10 = 121 -> !121 = 0x86
        assert_eq!(reports[2], [0x00, 0x14, 0x00, 0x00, 0xDC, 0xFF, 0x00, 0x10, 0x00]);
        assert_eq!(reports[3], [0x00, 0x08, 0x00, 0x01, 0x0A, 0x64, 0x01, 0x01, 0x86]);
    }

    #[test]
    fn logo_off_sends_the_four_fixed_packets() {
        assert_eq!(LOGO_OFF_REPORTS[0], HEADER_REPORTS[0]);
        assert_eq!(LOGO_OFF_REPORTS[1], HEADER_REPORTS[1]);
        assert_eq!(LOGO_OFF_REPORTS[2], [0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xEB]);
        assert_eq!(LOGO_OFF_REPORTS[3], [0x00, 0x08, 0x00, 0x01, 0x01, 0x00, 0x01, 0x00, 0xF4]);
    }

    #[test]
    fn recognizes_every_documented_logo_generation() {
        for product in LOGO_PRODUCTS {
            assert!(is_known(DeviceKind::Logo, LOGO_VENDOR, *product, true));
        }
        assert!(!is_known(DeviceKind::Logo, LOGO_VENDOR, 0xBA50, true));
    }

    #[test]
    fn header_reports_match_the_traced_fixed_bytes() {
        assert_eq!(HEADER_REPORTS[0], [0x00, 0xB1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4E]);
        assert_eq!(HEADER_REPORTS[1], [0x00, 0x08, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF5]);
    }

    #[test]
    fn keyboard_static_white_matches_a_hand_computed_sequence() {
        let reports = keyboard_reports(KeyboardEffect::Static, 100, 4, false, (255, 255, 255), false, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        assert_eq!(reports[0], HEADER_REPORTS[0]);
        assert_eq!(reports[1], HEADER_REPORTS[1]);
        // byte3=0x41 (Static), byte4=10-4=6, byte5=100, byte6=0 (not reversed),
        // byte7=0 (not Wave). checksum = !(6+0+0+100+0x41+0x0A) = !0xB5 = 0x4A.
        assert_eq!(reports[2], [0x00, 0x08, 0x02, 0x41, 0x06, 100, 0x00, 0x00, 0x4A]);
        // is_mag=1 (0x41 in 0x40..=0x4E). checksum = !(1+255+255+255+0x14) = !0x184 truncated to u8 math.
        let sum4: u8 = 1u8.wrapping_add(255).wrapping_add(255).wrapping_add(255).wrapping_add(0x14);
        assert_eq!(reports[3], [0x00, 0x14, 0x00, 0x01, 255, 255, 255, 0x00, !sum4]);
    }

    #[test]
    fn keyboard_wave_reversed_sets_direction_flag_and_byte7() {
        let reports = keyboard_reports(KeyboardEffect::Wave, 50, 9, true, (0, 200, 230), false, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        // byte6 = 0xE0 (reversed), byte7 = reverse(1) + 1 = 2, byte4 = 10-9 = 1.
        assert_eq!(reports[2][4], 1);
        assert_eq!(reports[2][6], 0xE0);
        assert_eq!(reports[2][7], 2);
        let sum3: u8 = 1u8.wrapping_add(0xE0).wrapping_add(2).wrapping_add(50).wrapping_add(0x43).wrapping_add(0x0A);
        assert_eq!(reports[2][8], !sum3);
    }

    #[test]
    fn per_key_family_wave_reversed_keeps_byte6_clear_like_the_official_driver() {
        // SunrexUSBKeyboard.dll FUN_1800018b0: byte6 = 0xE0 only for a random
        // colour; the direction is byte7 = direction + 1 on Wave.
        let reports = keyboard_reports(KeyboardEffect::Wave, 50, 9, true, (0, 200, 230), true, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        let sum3: u8 = 1u8.wrapping_add(0).wrapping_add(2).wrapping_add(50).wrapping_add(0x43).wrapping_add(0x0A);
        assert_eq!(reports[2], [0x00, 0x08, 0x02, 0x43, 1, 50, 0x00, 2, !sum3]);
        let forward = keyboard_reports(KeyboardEffect::Wave, 50, 9, false, (0, 200, 230), true, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        assert_eq!(forward[2][6], 0x00);
        assert_eq!(forward[2][7], 1);
    }

    #[test]
    fn per_key_family_reverse_never_sets_byte6_on_any_effect() {
        let effects = [
            KeyboardEffect::Breathing,
            KeyboardEffect::Snake,
            KeyboardEffect::Neon,
            KeyboardEffect::Rainbow,
            KeyboardEffect::Slash,
            KeyboardEffect::Zoom,
            KeyboardEffect::RowWave,
        ];
        for effect in effects {
            let reports = keyboard_reports(effect, 30, 5, true, (10, 20, 30), true, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
            assert_eq!(reports[2][6], 0x00, "{effect:?}");
            assert_eq!(reports[2][7], 0x00, "{effect:?}");
        }
    }

    #[test]
    fn per_key_family_sends_slash_as_0x4c_like_the_official_driver() {
        // FUN_1800018b0: `case 'I': case 'L': cVar4 = 'L'`.
        let reports = keyboard_reports(KeyboardEffect::Slash, 40, 4, false, (255, 0, 0), true, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        let sum3: u8 = 6u8.wrapping_add(40).wrapping_add(0x4C).wrapping_add(0x0A);
        assert_eq!(reports[2], [0x00, 0x08, 0x02, 0x4C, 6, 40, 0x00, 0x00, !sum3]);
        assert_eq!(reports[3][3], 1);
        let slash2 = keyboard_reports(KeyboardEffect::Slash2, 40, 4, false, (255, 0, 0), true, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        assert_eq!(reports, slash2);
    }

    #[test]
    fn other_keyboards_keep_their_confirmed_slash_and_reverse_bytes() {
        let reports = keyboard_reports(KeyboardEffect::Slash, 40, 4, true, (255, 0, 0), false, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        assert_eq!(reports[2][3], 0x49);
        assert_eq!(reports[2][6], 0xE0);
    }

    #[test]
    fn keyboard_off_is_still_a_full_four_report_command() {
        // Off (0x40) is still in the MAG_* range, so byte3 of report 4 stays 1
        // - it is not the same thing as the single-packet instant-off shortcut
        // this module deliberately does not implement (see module docs).
        let reports = keyboard_reports(KeyboardEffect::Off, 0, 0, false, (0, 0, 0), false, KeyboardQuirks { colour_slot: ColourSlot::MagFlag, brightness_zone: None, wasd_slot: None });
        assert_eq!(reports[2][3], 0x40);
        assert_eq!(reports[3][3], 1);
    }

    #[test]
    fn the_logo_writes_the_class_mode_frame_then_one_colour_per_lamp() {
        let frames = logo_frames(
            Some(LogoEffect::Static),
            80,
            0,
            (0x00, 0xAE, 0xC7),
            LogoLayout::DarfonClass,
        );
        assert_eq!(frames.len(), darfon::LOGO_FRAMES);
        assert_eq!(frames[0], with_report_id(darfon::logo_mode_frame(0x01, 80)));
        assert_eq!(frames[0][5], 80, "the percent rides byte 4 of the mode report");
        for (index, lamp) in darfon::LOGO_LAMPS.iter().enumerate() {
            assert_eq!(
                frames[index + 1],
                with_report_id(darfon::logo_lamp_frame(*lamp, 0x00, 0xAE, 0xC7)),
                "lamp {lamp}"
            );
        }
    }

    #[test]
    fn turning_the_logo_off_uses_the_class_off_mode_and_no_colour() {
        let frames = logo_frames(None, 70, 0, (0xFF, 0x00, 0x00), LogoLayout::DarfonClass);
        assert_eq!(
            frames[0],
            with_report_id(darfon::logo_mode_frame(darfon::LOGO_MODE_OFF, 0))
        );
        assert!(
            frames[1..].iter().all(|f| (f[4], f[5], f[6]) == (0, 0, 0)),
            "an off write must not carry the previous colour"
        );
        assert_eq!(
            logo_frames(None, 70, 0, (0xFF, 0x00, 0x00), LogoLayout::Sunrex),
            LOGO_OFF_REPORTS.to_vec(),
            "the products that keep the old layout must keep its fixed off sequence too"
        );
    }

    // The Darfon strip of a PH18-73: what the 0d62 vendor id covers, which of
    // its interfaces takes a frame, and the sequence measured there.

    #[test]
    fn a_chassis_with_both_darfon_devices_keeps_them_apart() {
        // The PH18-73 carries a01a (logo) and a21a (strip) at once. Before the
        // split both were `Logo`, so the lookup returned whichever device the
        // kernel listed first and a logo write could land on the strip.
        for product in darfon::LOGO_PRODUCTS {
            assert!(is_known(DeviceKind::Logo, LOGO_VENDOR, *product, true), "{product:#06x}");
            assert!(!is_known(DeviceKind::Ring, LOGO_VENDOR, *product, true), "{product:#06x}");
        }
        for product in darfon::RING_PRODUCTS {
            assert!(is_known(DeviceKind::Ring, RING_VENDOR, *product, true), "{product:#06x}");
            assert!(!is_known(DeviceKind::Logo, RING_VENDOR, *product, true), "{product:#06x}");
        }
    }

    #[test]
    fn off_the_strip_chassis_an_a2xx_is_still_a_logo_and_there_is_no_bar() {
        for product in darfon::RING_PRODUCTS {
            assert!(is_known(DeviceKind::Logo, LOGO_VENDOR, *product, false));
            assert!(!is_known(DeviceKind::Ring, RING_VENDOR, *product, false));
        }
        let scratch = tempfile::tempdir().unwrap();
        let class = scratch.path().join("class");
        let dev = scratch.path().join("dev");
        plant_interface(&class, &dev, "hidraw1", 0xA21A, STRIP_PAGE);
        plant_interface(&class, &dev, "hidraw3", 0xA01A, STRIP_PAGE);
        for chip in [darfon::StripChip::Strip, darfon::StripChip::Logo] {
            assert_eq!(strip_chip_node_in(&class, &dev, chip, false), None);
        }
    }

    /// Plant `class/hidraw<name>/device/{uevent,report_descriptor}` and the
    /// matching `dev/hidraw<name>` node, as sysfs and devtmpfs present them.
    fn plant_interface(
        class: &Path,
        dev: &Path,
        name: &str,
        product: u16,
        descriptor: &[u8],
    ) -> std::path::PathBuf {
        let dir = class.join(name);
        fs::create_dir_all(dir.join("device")).unwrap();
        fs::write(
            dir.join("device/uevent"),
            format!(
                "DRIVER=hid-generic\nHID_ID=0003:00000D62:{:08X}\nHID_NAME=Darfon\n",
                product
            ),
        )
        .unwrap();
        fs::write(dir.join("device/report_descriptor"), descriptor).unwrap();
        fs::create_dir_all(dev).unwrap();
        let node = dev.join(name);
        fs::write(&node, "").unwrap();
        node
    }

    const STRIP_PAGE: &[u8] = &[0x06, 0x01, 0xFF, 0x09, 0x01, 0xA1, 0x01];
    const OTHER_PAGE: &[u8] = &[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01];

    #[test]
    fn the_vendor_page_interface_wins_even_when_sysfs_lists_it_second() {
        let scratch = tempfile::tempdir().unwrap();
        let class = scratch.path().join("class");
        let dev = scratch.path().join("dev");
        // As on the machine: the refusing interface is the one read_dir
        // returns first, and the writable vendor collection comes after it.
        plant_interface(&class, &dev, "hidraw6", 0xA21A, OTHER_PAGE);
        let wanted = plant_interface(&class, &dev, "hidraw5", 0xA21A, STRIP_PAGE);
        assert_eq!(
            find_in_class(&class, &dev, DeviceKind::Ring, true).map(|(path, _)| path),
            Some(wanted),
            "the node whose feature reports the device answers"
        );
    }

    #[test]
    fn with_no_vendor_page_node_the_first_match_is_kept_as_before() {
        // A generation whose descriptor differs must not be locked out by the
        // new rule - it keeps exactly yesterday's behaviour.
        let scratch = tempfile::tempdir().unwrap();
        let class = scratch.path().join("class");
        let dev = scratch.path().join("dev");
        let only = plant_interface(&class, &dev, "hidraw2", 0xBA51, OTHER_PAGE);
        assert_eq!(
            find_in_class(&class, &dev, DeviceKind::Logo, true).map(|(path, _)| path),
            Some(only)
        );
        assert_eq!(find_in_class(&class, &dev, DeviceKind::Ring, true), None);
    }

    #[test]
    fn a_logo_chip_that_carries_no_bar_is_never_written_to_as_a_bar() {
        // The class lookup finds any Darfon logo chip; the bar grammar has only
        // been measured on `A01A`. On a chassis whose logo is `BA51` next to a
        // strip chip, a bar write aimed at "the logo chip" would land on a logo
        // device - and `14 01 …` there is a per-lamp colour frame (findings
        // §23). So the bar lookup checks the product, not just the class.
        let scratch = tempfile::tempdir().unwrap();
        let class = scratch.path().join("class");
        let dev = scratch.path().join("dev");
        plant_interface(&class, &dev, "hidraw1", 0xA21A, STRIP_PAGE);
        let logo_only = plant_interface(&class, &dev, "hidraw2", 0xBA51, STRIP_PAGE);
        assert_eq!(
            strip_chip_node_in(&class, &dev, darfon::StripChip::Strip, true),
            find_in_class(&class, &dev, DeviceKind::Ring, true).map(|(path, _)| path),
            "the strip chip is addressed as before"
        );
        assert_eq!(
            strip_chip_node_in(&class, &dev, darfon::StripChip::Logo, true),
            None,
            "the `BA51` node is a logo, not a bar: {logo_only:?}"
        );

        // Same chassis with the product that was measured: now it is addressable.
        let scratch2 = tempfile::tempdir().unwrap();
        let class2 = scratch2.path().join("class");
        let dev2 = scratch2.path().join("dev");
        plant_interface(&class2, &dev2, "hidraw1", 0xA21A, STRIP_PAGE);
        let bar_capable = plant_interface(&class2, &dev2, "hidraw3", 0xA01A, STRIP_PAGE);
        assert_eq!(
            strip_chip_node_in(&class2, &dev2, darfon::StripChip::Logo, true),
            Some(bar_capable)
        );
    }

    #[test]
    fn the_strip_sequence_is_the_one_the_device_echoed_back() {
        // Off at brightness 0 on a PH18-73. The frame pinned for the strip chip
        // is the one whose write the camera attributed to the front zone (§21),
        // and the one pinned for the logo chip is the one whose write lit the
        // rear bar (§23). That a node answers `HIDIOCGFEATURE` with exactly the
        // last frame it was given is measured separately (§13), so these bytes
        // are stored device state, not only this module's arithmetic.
        let groups = strip_frames(darfon::StripLight::All, darfon::StripEffect::Off, 0, (0, 0, 0));
        assert_eq!(groups.len(), 2, "the two bars are two nodes on this chassis");
        let total: usize = groups.iter().map(|(_, frames)| frames.len()).sum();
        assert_eq!(total, darfon::frames_for(darfon::StripLight::All));
        for (chip, frames) in &groups {
            assert_eq!(frames.len(), 4, "one address per chip on this board");
            assert_eq!(frames[0][1], 0x08, "zone brightness goes first");
            assert_eq!(frames[1][1], 0x14, "then the colour, in both slots");
            assert_eq!(frames[2][1], 0x14);
            assert!(frames.iter().all(|frame| frame[0] == 0x00), "report ID leads");
            // A group must address its own chip's zone and no other: the wire
            // frame carries a leading report ID, so the address byte sits one
            // later than in `darfon`'s content, at byte 2 for a colour frame
            // (`14 <zone> <slot> …`) and byte 3 for the others.
            let zone = darfon::StripLight::All
                .addresses()
                .iter()
                .find(|(c, _)| c == chip)
                .map(|(_, z)| *z)
                .expect("the group's chip is one of All's addresses");
            let zone_of = |frame: &[u8; REPORT_LEN]| {
                if frame[1] == 0x14 {
                    frame[2]
                } else {
                    frame[3]
                }
            };
            assert!(
                frames.iter().all(|frame| zone_of(frame) == zone),
                "the {chip:?} group addresses zone {zone:#04x} in every frame: {frames:?}"
            );
        }
        assert_eq!(groups[0].0, darfon::StripChip::Strip);
        assert_eq!(groups[1].0, darfon::StripChip::Logo);
        assert_eq!(
            groups[0].1[3],
            [0x00, 0x08, 0x05, 0x01, 0x05, 0x00, 0x40, 0x01, 0xAB],
            "front strip: the zone the camera attributed to it"
        );
        assert_eq!(
            groups[1].1[3],
            [0x00, 0x08, 0x05, 0x01, 0x05, 0x00, 0x40, 0x01, 0xAB],
            "rear bar: the logo chip's LAMP zone - at 0x5D an effect frame starts a rainbow that ignores the colour (findings §34)"
        );
    }

    #[test]
    fn the_strip_effect_report_of_the_front_zone_is_the_measured_bytes() {
        let groups = strip_frames(darfon::StripLight::All, darfon::StripEffect::Off, 0, (0, 0, 0));
        assert_eq!(groups[0].1[3], [0x00, 0x08, 0x05, 0x01, 0x05, 0x00, 0x40, 0x01, 0xAB]);
    }

    #[test]
    fn a_strip_address_names_exactly_one_node_of_this_chassis() {
        // The dispatch `set_strip` performs, without opening anything: an
        // address's chip must resolve to a different device lookup, or the
        // grouping above would put the rear bar's bytes on the front's node.
        assert_eq!(chip_device(darfon::StripChip::Strip), DeviceKind::Ring);
        assert_eq!(chip_device(darfon::StripChip::Logo), DeviceKind::Logo);
        assert_ne!(
            darfon::StripChip::Strip.products(),
            darfon::StripChip::Logo.products()
        );
    }
}

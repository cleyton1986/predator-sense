//! The per-key LED frame of the Sunrex keyboard on the PT14-51 family
//! (`05AF:766A`-`766E`, issues #44 and #76), as plain data.
//!
//! Every byte comes from the decompile of `SunrexUSBKeyboard.dll`, and the
//! sequence [`direct_frame`] builds is the one a PT14-51 owner replayed by
//! hand on a `766D` keyboard: it turned the whole keyboard red, then blue
//! (issue #76, 2026-11-08). The same frame through the old "Apply Direct"
//! button also lit a `766A` keyboard. The effect sequence
//! (`08 02 <effect>`) does nothing visible on this family.
//!
//! Shared by the GUI (the Lighting page) and the hotkey service (the replay at
//! login and on resume), so that both send the same bytes. Nothing here opens
//! a device: [`send`] takes the two writes as closures.

use std::ops::RangeInclusive;
use std::time::Duration;

/// USB vendor of the Sunrex keyboards.
pub const VENDOR: u16 = 0x05AF;

/// The one product family the per-key frame is confirmed on: one product id
/// per keyboard layout SKU, all resolving to the same internal table in the
/// Windows driver. Other Sunrex bases (`0x666A`, `0x667A`, ...) resolve to a
/// different table and are not per-key as far as anyone knows.
pub const DIRECT_PRODUCTS: RangeInclusive<u16> = 0x766A..=0x766E;

/// Usage page of the vendor collection the Windows driver opens; one USB
/// keyboard exposes four hidraw nodes and only this one takes the frame.
pub const VENDOR_USAGE_PAGE: u16 = 0xFF02;

/// Feature reports: report id 0 plus 8 bytes.
pub const FEATURE_REPORT_LEN: usize = 9;
/// Output reports: report id 0 plus 64 bytes.
pub const OUTPUT_REPORT_LEN: usize = 65;

/// Brightness range of every mode in the driver's tables: 0..=0x32. The
/// terminator carries it; 0 is a black frame.
pub const BRIGHTNESS_MAX: u8 = 0x32;

/// The priming feature report sent before a non-Direct LED frame. Byte 1 and
/// byte 8 move together (`0x12`/`0xE5`; Direct `0x4F` would be `0x13`/`0xE4`).
pub const PRIMING: [u8; FEATURE_REPORT_LEN] =
    [0x00, 0x12, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0xE5];

/// 126 slots of `[00, R, G, B]`, 504 bytes, written as 8 output reports of
/// 64 bytes (the last one padded). Only slots `0..=MAX_VALID_SLOT` land on a
/// key on this family; the rest are sent as zero.
pub const BUFFER_SLOTS: usize = 126;
pub const MAX_VALID_SLOT: usize = 101;

/// Mode byte the terminator carries for a non-Direct LED frame.
pub const FRAME_MODE: u8 = 0x33;

/// Pause after the init report and after each LED report.
pub const WRITE_GAP: Duration = Duration::from_millis(2);
/// Pause after the priming report and before the terminator.
pub const REPORT_GAP: Duration = Duration::from_millis(15);

/// Whether a keyboard with this id takes the per-key frame.
pub fn is_direct_keyboard(vendor: u16, product: u16) -> bool {
    vendor == VENDOR && DIRECT_PRODUCTS.contains(&product)
}

/// The vendor and product of a hidraw node's `uevent` (`HID_ID=bus:vendor:product`,
/// each zero-padded to 8 hex digits).
pub fn parse_hid_id(uevent: &str) -> Option<(u16, u16)> {
    uevent.lines().find_map(|line| {
        let mut fields = line.strip_prefix("HID_ID=")?.trim().split(':');
        fields.next()?;
        let last4 = |s: &str| s.get(s.len().saturating_sub(4)..).unwrap_or(s).to_string();
        let vendor = u16::from_str_radix(&last4(fields.next()?), 16).ok()?;
        let product = u16::from_str_radix(&last4(fields.next()?), 16).ok()?;
        Some((vendor, product))
    })
}

/// Usage page of the first top-level item in a HID report descriptor, or
/// `None` if it cannot be parsed.
pub fn descriptor_usage_page(descriptor: &[u8]) -> Option<u16> {
    let mut i = 0;
    while i < descriptor.len() {
        let prefix = descriptor[i];
        // Long items (0xFE) are not used by lighting collections; give up.
        if prefix == 0xFE {
            return None;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => n as usize,
        };
        let item_type = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        // Global item, tag 0 = Usage Page.
        if item_type == 1 && tag == 0 {
            let data = descriptor.get(i + 1..i + 1 + size)?;
            return match data {
                [a] => Some(u16::from(*a)),
                [a, b, ..] => Some(u16::from_le_bytes([*a, *b])),
                [] => None,
            };
        }
        i += 1 + size;
    }
    None
}

/// Scales the 0-100 % the app uses to the driver's 0..=0x32.
/// Usage page of the HID interface that carries this keyboard's **panel**
/// colours. It is not the collection the app writes today: on the PH18-73's
/// `05af:867b` the `0xFF02` vendor interface (the fourth of four) takes the
/// transaction headers, the `88 <percent>` brightness frame and the WASD zone,
/// while the whole-panel colours live on the `0xFF89` interface. Sending the
/// pipeline to `0xFF02` alone is exactly the symptom "only WASD changes"
/// (`PH18-73-FINDINGS.md` §16).
pub const PANEL_USAGE_PAGE: u16 = 0xFF89;

/// The static-colour frames the panel interface needs, as complete wire reports
/// (report ID `00` included, checksum last) — the five frames the keyboard
/// controller on that chassis sends to interface 0 for one held colour:
///
/// ```text
/// 00 14 01 00 R G B 00 ck     zone 1, sub-slot 0x00
/// 00 14 01 05 R G B 00 ck     zone 1, sub-slot 0x05
/// 00 14 01 00 R G B 00 ck     0x00 again (the recipe writes it twice)
/// 00 08 05 01 05 <pct> 00 01 ck   effect: mode 0 = static
/// 00 08 00 01 05 <pct> 00 01 ck   that zone's own brightness
/// ```
///
/// These are byte-for-byte the grammar `darfon` documents for the rear strip —
/// same `14 <zone> <slot> R G B 00 ck`, same `08 <sub> <zone> 05 <percent>
/// <mode> 01 ck`, same `!sum` checksum — which is why the controller that works
/// on this machine drives the Sunrex keyboard and the two Darfon lights through
/// one set of frame helpers. Note also that a byte-exact replay of the vendor's
/// *captured* keyboard frames leaves this panel dark (the recipe says so, and it
/// is why these bytes come from what worked, not from the capture).
pub fn panel_static_frames(color: (u8, u8, u8), brightness_pct: u8) -> [[u8; FEATURE_REPORT_LEN]; 5] {
    let (red, green, blue) = color;
    let percent = brightness_pct.min(100);
    let colour = |slot: u8| {
        let head = [0x14u8, 0x01, slot, red, green, blue, 0x00];
        sealed(head)
    };
    let mode = |sub: u8| {
        let head = [0x08u8, sub, 0x01, 0x05, percent, 0x00, 0x01];
        sealed(head)
    };
    [
        colour(0x00),
        colour(0x05),
        colour(0x00),
        mode(0x05),
        mode(0x00),
    ]
}

/// One frame's wire form: report ID `00`, the seven content bytes, then the
/// checksum at index 8 — the same `!sum` rule the rest of this generation uses.
fn sealed(head: [u8; 7]) -> [u8; FEATURE_REPORT_LEN] {
    let mut report = [0u8; FEATURE_REPORT_LEN];
    report[1..8].copy_from_slice(&head);
    report[8] = !head.iter().fold(0u8, |acc, byte| acc.wrapping_add(*byte));
    report
}

/// The static-colour frames the **vendor** interface takes, unchanged from the
/// keyboard sequence this project already shipped: headers, brightness, WASD
/// zone. Kept as a comment-anchor because the panel frames above are additive -
/// a split-interface keyboard needs both halves, in either order.
pub fn brightness_byte(brightness_pct: u8) -> u8 {
    ((u16::from(brightness_pct.min(100)) * u16::from(BRIGHTNESS_MAX)) / 100) as u8
}

/// The 65-byte output report the driver writes once when it opens the
/// controller, before any other command: `00 41 01`, then zeros.
pub fn init_report() -> [u8; OUTPUT_REPORT_LEN] {
    let mut report = [0u8; OUTPUT_REPORT_LEN];
    report[1] = 0x41;
    report[2] = 0x01;
    report
}

/// The terminator feature report after the LED frame: mode, brightness
/// (clamped to [`BRIGHTNESS_MAX`]), and the NOT of the sum of bytes 1..=7
/// (`0x18 + mode + brightness`).
pub fn terminator(mode: u8, brightness: u8) -> [u8; FEATURE_REPORT_LEN] {
    let brightness = brightness.min(BRIGHTNESS_MAX);
    [
        0x00,
        0x08,
        0x02,
        mode,
        0x05,
        brightness,
        0x08,
        0x01,
        !0x18u8.wrapping_add(mode).wrapping_add(brightness),
    ]
}

/// The 8 LED output reports for one colour on every key: report id 0, then
/// 64 bytes of the 504-byte slot buffer each.
pub fn led_reports(color: (u8, u8, u8)) -> Vec<[u8; OUTPUT_REPORT_LEN]> {
    let mut buffer = vec![0u8; BUFFER_SLOTS * 4];
    for slot in 0..=MAX_VALID_SLOT {
        buffer[slot * 4 + 1] = color.0;
        buffer[slot * 4 + 2] = color.1;
        buffer[slot * 4 + 3] = color.2;
    }
    buffer
        .chunks(OUTPUT_REPORT_LEN - 1)
        .map(|chunk| {
            let mut report = [0u8; OUTPUT_REPORT_LEN];
            report[1..=chunk.len()].copy_from_slice(chunk);
            report
        })
        .collect()
}

/// One whole per-key frame, in sending order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectFrame {
    pub init: [u8; OUTPUT_REPORT_LEN],
    pub priming: [u8; FEATURE_REPORT_LEN],
    pub leds: Vec<[u8; OUTPUT_REPORT_LEN]>,
    pub terminator: [u8; FEATURE_REPORT_LEN],
}

/// The frame that shows `color` on every key at `brightness_pct` (0-100).
/// Black at 0 % is how this family is turned off: the same frame, dark.
pub fn direct_frame(color: (u8, u8, u8), brightness_pct: u8) -> DirectFrame {
    DirectFrame {
        init: init_report(),
        priming: PRIMING,
        leds: led_reports(color),
        terminator: terminator(FRAME_MODE, brightness_byte(brightness_pct)),
    }
}

/// Sends `frame` in the driver's order and with its pauses: init (output),
/// 2 ms, priming (feature), 15 ms, each LED report (output) followed by 2 ms,
/// 15 ms, terminator (feature). Stops at the first failed write.
pub fn send<E>(
    frame: &DirectFrame,
    mut write_output: impl FnMut(&[u8]) -> Result<(), E>,
    mut set_feature: impl FnMut(&mut [u8]) -> Result<(), E>,
    mut sleep: impl FnMut(Duration),
) -> Result<(), E> {
    write_output(&frame.init)?;
    sleep(WRITE_GAP);
    set_feature(&mut frame.priming.clone())?;
    sleep(REPORT_GAP);
    for report in &frame.leds {
        write_output(report)?;
        sleep(WRITE_GAP);
    }
    sleep(REPORT_GAP);
    set_feature(&mut frame.terminator.clone())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_panel_frames_are_the_grammar_the_working_controller_sends() {
        // Bytes from `acer-rgb kb` on a PH18-73, colour cyan as the vendor
        // capture spells it (00 ae c7) and brightness 100.
        let frames = panel_static_frames((0x00, 0xAE, 0xC7), 100);
        // Checksums hand-computed here (0x14+0x01+0x00+0x00+0xAE+0xC7 = 0x18A
        // -> !0x8A = 0x75) rather than copied from the recipe's own helper.
        assert_eq!(frames[0], [0x00, 0x14, 0x01, 0x00, 0x00, 0xAE, 0xC7, 0x00, 0x75]);
        assert_eq!(frames[1], [0x00, 0x14, 0x01, 0x05, 0x00, 0xAE, 0xC7, 0x00, 0x70]);
        assert_eq!(frames[2], frames[0], "the recipe writes sub-slot 0x00 twice");
        assert_eq!(frames[3], [0x00, 0x08, 0x05, 0x01, 0x05, 0x64, 0x00, 0x01, 0x87]);
        assert_eq!(frames[4], [0x00, 0x08, 0x00, 0x01, 0x05, 0x64, 0x00, 0x01, 0x8C]);
    }

    #[test]
    fn the_panel_frames_carry_their_colour_and_percent_in_the_same_slots_as_the_strip() {
        // If these two grammars ever drift apart the shared helper is wrong
        // for one of them; the equality is the claim, not an accident.
        let frames = panel_static_frames((0xFF, 0x00, 0x00), 42);
        assert_eq!(&frames[0][4..7], &[0xFF, 0x00, 0x00]);
        assert_eq!(frames[3][5], 42);
        assert_eq!(frames[4][5], 42);
        // The strip's own `14 <zone> <slot> R G B 00 ck` for the same zone,
        // slot and colour — transcribed here so the comparison does not make
        // one module depend on the other.
        let strip_head = [0x14u8, 0x01, 0x00, 0xFF, 0x00, 0x00, 0x00];
        let strip_ck = !strip_head.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        let strip: [u8; 8] = [strip_head[0], strip_head[1], strip_head[2], strip_head[3],
                              strip_head[4], strip_head[5], strip_head[6], strip_ck];
        assert_eq!(&frames[0][1..], &strip[..], "same frame, panel interface");
    }

    use super::*;

    #[test]
    fn only_the_766a_to_766e_family_is_direct() {
        for product in 0x766A..=0x766E {
            assert!(is_direct_keyboard(VENDOR, product));
        }
        assert!(!is_direct_keyboard(VENDOR, 0x7669));
        assert!(!is_direct_keyboard(VENDOR, 0x766F));
        for base in [0x666Au16, 0x667A, 0x668A, 0x866A, 0x867A, 0x868A, 0x767A] {
            assert!(!is_direct_keyboard(VENDOR, base));
        }
        assert!(
            !is_direct_keyboard(0x0D62, 0x766A),
            "right product, wrong vendor"
        );
    }

    #[test]
    fn hid_id_and_descriptor_of_the_reported_nodes() {
        // PargsZ's and G-911's nodes (issue #76): the frame node is 06 02 FF.
        assert_eq!(
            parse_hid_id("DRIVER=hid-generic\nHID_ID=0003:000005AF:0000766A\n"),
            Some((0x05AF, 0x766A))
        );
        assert_eq!(parse_hid_id("HID_NAME=x\n"), None);
        let page = |bytes: &[u8]| descriptor_usage_page(bytes);
        assert_eq!(
            page(&[0x06, 0x02, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x09]),
            Some(0xFF02)
        );
        assert_eq!(
            page(&[0x06, 0x89, 0xFF, 0x09, 0x10, 0xA1, 0x01, 0x85]),
            Some(0xFF89)
        );
        assert_eq!(
            page(&[0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x09]),
            Some(0xFF00)
        );
        assert_eq!(
            page(&[0x05, 0xFF, 0x09, 0x80, 0xA1, 0x01, 0x85, 0x01]),
            Some(0x00FF)
        );
        assert_eq!(page(&[]), None);
        assert_eq!(page(&[0xFE, 0x01, 0x02]), None);
    }

    #[test]
    fn priming_is_checksummed() {
        let sum = PRIMING[1..8]
            .iter()
            .fold(0u8, |acc, b| acc.wrapping_add(*b));
        assert_eq!(PRIMING[8], !sum);
        assert_eq!(
            PRIMING,
            [0x00, 0x12, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0xE5]
        );
    }

    #[test]
    fn init_report_is_00_41_01_then_zeros() {
        let r = init_report();
        assert_eq!(r.len(), 65);
        assert_eq!(&r[..3], &[0x00, 0x41, 0x01]);
        assert!(r[3..].iter().all(|b| *b == 0));
    }

    #[test]
    fn terminator_carries_brightness_and_the_driver_checksum() {
        let t = terminator(FRAME_MODE, 0x1E);
        assert_eq!(
            t,
            [
                0x00,
                0x08,
                0x02,
                0x33,
                0x05,
                0x1E,
                0x08,
                0x01,
                !(0x4Bu8 + 0x1E)
            ]
        );
        let sum = t[1..8].iter().fold(0u8, |acc, b| acc.wrapping_add(*b));
        assert_eq!(t[8], !sum);
        assert_eq!(terminator(FRAME_MODE, 0x7F)[5], BRIGHTNESS_MAX, "clamped");
        assert_eq!(terminator(FRAME_MODE, 0)[5], 0);
    }

    #[test]
    fn brightness_scales_percent_to_the_driver_range() {
        assert_eq!(brightness_byte(0), 0);
        assert_eq!(brightness_byte(60), 0x1E);
        assert_eq!(brightness_byte(100), 0x32);
        assert_eq!(brightness_byte(250), 0x32);
    }

    #[test]
    fn led_reports_are_8_of_65_bytes_with_102_lit_slots() {
        let reports = led_reports((0x11, 0x22, 0x33));
        assert_eq!(reports.len(), 8);
        // Concatenating the payloads gives back the 504-byte slot buffer,
        // padded to 512 by the last report.
        let payload: Vec<u8> = reports.iter().flat_map(|r| r[1..].to_vec()).collect();
        assert!(reports.iter().all(|r| r[0] == 0x00), "report id 0");
        for slot in 0..BUFFER_SLOTS {
            let expected = if slot <= MAX_VALID_SLOT {
                [0x00, 0x11, 0x22, 0x33]
            } else {
                [0; 4]
            };
            assert_eq!(payload[slot * 4..slot * 4 + 4], expected, "slot {slot}");
        }
        assert!(payload[BUFFER_SLOTS * 4..].iter().all(|b| *b == 0));
        // First report starts 00 | 00 R G B | 00 R G B ...
        assert_eq!(
            &reports[0][..9],
            &[0x00, 0x00, 0x11, 0x22, 0x33, 0x00, 0x11, 0x22, 0x33]
        );
    }

    /// The exact sequence G-911 replayed by hand on a `766D` (issue #76):
    /// init, priming, 8 LED reports, terminator `08 02 33 05 <b> 08 01 <csum>`,
    /// with the driver's pauses between them.
    #[test]
    fn send_writes_the_replayed_sequence_in_order() {
        #[derive(Debug, PartialEq)]
        enum Op {
            Out(Vec<u8>),
            Feature(Vec<u8>),
            Sleep(Duration),
        }
        let frame = direct_frame((255, 0, 0), 100);
        let ops = std::cell::RefCell::new(Vec::new());
        send::<()>(
            &frame,
            |r| {
                ops.borrow_mut().push(Op::Out(r.to_vec()));
                Ok(())
            },
            |r| {
                ops.borrow_mut().push(Op::Feature(r.to_vec()));
                Ok(())
            },
            |d| ops.borrow_mut().push(Op::Sleep(d)),
        )
        .unwrap();
        let ops = ops.into_inner();

        let mut expected = vec![
            Op::Out(init_report().to_vec()),
            Op::Sleep(WRITE_GAP),
            Op::Feature(PRIMING.to_vec()),
            Op::Sleep(REPORT_GAP),
        ];
        for report in led_reports((255, 0, 0)) {
            expected.push(Op::Out(report.to_vec()));
            expected.push(Op::Sleep(WRITE_GAP));
        }
        expected.push(Op::Sleep(REPORT_GAP));
        expected.push(Op::Feature(vec![
            0x00,
            0x08,
            0x02,
            0x33,
            0x05,
            0x32,
            0x08,
            0x01,
            !(0x4Bu8 + 0x32),
        ]));
        assert_eq!(ops, expected);
    }

    #[test]
    fn send_stops_at_the_first_failed_write() {
        let frame = direct_frame((0, 0, 255), 50);
        let mut outputs = 0;
        let mut features = 0;
        let result = send(
            &frame,
            |_| {
                outputs += 1;
                Ok(())
            },
            |_| {
                features += 1;
                Err("priming refused")
            },
            |_| {},
        );
        assert_eq!(result, Err("priming refused"));
        assert_eq!(
            (outputs, features),
            (1, 1),
            "no LED report after a failed priming"
        );
    }

    #[test]
    fn off_is_the_same_frame_dark() {
        let off = direct_frame((0, 0, 0), 0);
        assert!(off.leds.iter().all(|r| r.iter().all(|b| *b == 0)));
        assert_eq!(off.terminator[5], 0);
        assert_eq!(off.terminator[3], FRAME_MODE);
    }
}

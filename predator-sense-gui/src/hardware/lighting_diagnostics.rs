//! `predator-sense --diagnose-lighting`: a read-only report of the HID nodes
//! and lighting device files this machine exposes, in plain text meant to be
//! pasted into an issue.
//!
//! It only reads sysfs and lists `/dev`. It never opens a `/dev/hidraw*`
//! node, never issues an ioctl and never sends a feature report.
//!
//! The point is the EC lighting controller of the PredatorSense 5.x
//! generation: the official app does not look it up by vendor/product ID but
//! by the top-level Usage Page `0xFF5A` of each HID interface. On an I2C-HID
//! EC (`1025:174B`) that collection would sit on the same hidraw node as the
//! mode key, so only parsing the report descriptor tells whether it exists.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Command-line switch that prints this report and exits.
pub const DIAGNOSE_LIGHTING_ARGUMENT: &str = "--diagnose-lighting";

/// Usage Page of the EC lighting controller the PredatorSense 5.x lighting
/// libraries accept (`HIDP_CAPS.UsagePage == 0xFF5A`).
pub const EC_LIGHTING_USAGE_PAGE: u16 = 0xFF5A;

/// Usage Page of the EC status collection the official lighting service
/// opens on `1025:174B` (mode key, not lighting).
pub const EC_STATUS_USAGE_PAGE: u16 = 0xFF05;

const HIDRAW_CLASS: &str = "/sys/class/hidraw";
const DMI_DIR: &str = "/sys/class/dmi/id";
const GKBBL_PREFIX: &str = "acer-gkbbl-";

/// What the item walk found in one report descriptor.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DescriptorSummary {
    /// Every Usage Page the descriptor names, in first-seen order: the
    /// global Usage Page item and the page half of 32-bit extended usages.
    pub usage_pages: Vec<u16>,
    /// `(usage page, usage)` of each top-level Application collection.
    pub application_collections: Vec<(u16, u16)>,
    /// `(report ID, size in bytes)` of each feature report, report ID 0 when
    /// the descriptor uses none. The size excludes the report ID byte.
    pub feature_reports: Vec<(u8, usize)>,
    /// The descriptor ended inside an item, or an item was malformed. What
    /// was parsed up to that point is still reported.
    pub malformed: bool,
}

impl DescriptorSummary {
    pub fn has_usage_page(&self, page: u16) -> bool {
        self.usage_pages.contains(&page)
    }
}

#[derive(Clone, Copy, Default)]
struct GlobalState {
    usage_page: u16,
    report_id: u8,
    report_size: u32,
    report_count: u32,
}

/// Walks the HID 1.11 item stream (6.2.2.2 short items, 6.2.2.3 long items)
/// of `descriptor`. Never panics: a truncated item or a bad size stops the
/// walk and sets [`DescriptorSummary::malformed`].
pub fn parse_report_descriptor(descriptor: &[u8]) -> DescriptorSummary {
    let mut summary = DescriptorSummary::default();
    let mut global = GlobalState::default();
    let mut global_stack: Vec<GlobalState> = Vec::new();
    // Local Usage items since the last main item: (explicit page, usage).
    let mut local_usages: Vec<(Option<u16>, u16)> = Vec::new();
    let mut depth: u32 = 0;
    // Feature bits per report ID, in first-seen order.
    let mut feature_bits: Vec<(u8, u64)> = Vec::new();

    let mut i = 0;
    while i < descriptor.len() {
        let prefix = descriptor[i];
        if prefix == 0xFE {
            // Long item: 0xFE, bDataSize, bLongItemTag, data. No long item
            // tags are defined, so skip it whole.
            let Some(&size) = descriptor.get(i + 1) else {
                summary.malformed = true;
                break;
            };
            let end = i + 3 + usize::from(size);
            if descriptor.get(i + 2).is_none() || end > descriptor.len() {
                summary.malformed = true;
                break;
            }
            i = end;
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => usize::from(n),
        };
        let Some(data) = descriptor.get(i + 1..i + 1 + size) else {
            summary.malformed = true;
            break;
        };
        i += 1 + size;
        let value = data
            .iter()
            .rev()
            .fold(0u32, |acc, &byte| (acc << 8) | u32::from(byte));
        let item_type = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;

        match item_type {
            // Main items.
            0 => {
                match tag {
                    // Collection.
                    0xA => {
                        if depth == 0 && value == 0x01 {
                            let (page, usage) = match local_usages.first() {
                                Some(&(Some(page), usage)) => (page, usage),
                                Some(&(None, usage)) => (global.usage_page, usage),
                                None => (global.usage_page, 0),
                            };
                            summary.application_collections.push((page, usage));
                        }
                        depth += 1;
                    }
                    // End Collection.
                    0xC => {
                        if depth == 0 {
                            summary.malformed = true;
                        } else {
                            depth -= 1;
                        }
                    }
                    // Feature.
                    0xB => {
                        let bits = u64::from(global.report_size) * u64::from(global.report_count);
                        match feature_bits
                            .iter_mut()
                            .find(|(id, _)| *id == global.report_id)
                        {
                            Some((_, total)) => *total = total.saturating_add(bits),
                            None => feature_bits.push((global.report_id, bits)),
                        }
                    }
                    _ => {}
                }
                local_usages.clear();
            }
            // Global items.
            1 => match tag {
                0x0 => {
                    global.usage_page = value as u16;
                    push_page(&mut summary.usage_pages, global.usage_page);
                }
                0x7 => global.report_size = value,
                0x8 => global.report_id = value as u8,
                0x9 => global.report_count = value,
                // Push / Pop.
                0xA => global_stack.push(global),
                0xB => match global_stack.pop() {
                    Some(saved) => global = saved,
                    None => summary.malformed = true,
                },
                _ => {}
            },
            // Local items.
            2 => {
                if tag == 0x0 {
                    if size == 4 {
                        let page = (value >> 16) as u16;
                        push_page(&mut summary.usage_pages, page);
                        local_usages.push((Some(page), value as u16));
                    } else {
                        local_usages.push((None, value as u16));
                    }
                }
            }
            // Reserved item type.
            _ => summary.malformed = true,
        }
    }

    summary.feature_reports = feature_bits
        .into_iter()
        .map(|(id, bits)| (id, bits.div_ceil(8) as usize))
        .collect();
    summary
}

fn push_page(pages: &mut Vec<u16>, page: u16) {
    if !pages.contains(&page) {
        pages.push(page);
    }
}

fn page_label(page: u16) -> Option<&'static str> {
    match page {
        EC_LIGHTING_USAGE_PAGE => Some("EC lighting controller (PredatorSense 5.x)"),
        EC_STATUS_USAGE_PAGE => Some("EC status (mode key)"),
        _ => None,
    }
}

/// One hidraw node as read from sysfs.
pub struct HidrawNode {
    pub name: String,
    pub hid_id: Option<String>,
    pub hid_name: Option<String>,
    pub descriptor: Option<Vec<u8>>,
}

fn uevent_value(uevent: &str, key: &str) -> Option<String> {
    uevent.lines().find_map(|line| {
        line.strip_prefix(key)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::to_string)
    })
}

/// Formats one node's section of the report.
pub fn format_node(node: &HidrawNode, out: &mut String) {
    let _ = writeln!(out, "{}:", node.name);
    let _ = writeln!(
        out,
        "  HID_ID={}",
        node.hid_id.as_deref().unwrap_or("(unreadable)")
    );
    // This report is meant to be pasted into a public issue. A Bluetooth device's name is
    // often the owner's own ("Alice's headphones"), and it never matters for lighting, so
    // it is left out for bus 0005.
    let bluetooth = node
        .hid_id
        .as_deref()
        .is_some_and(|id| id.starts_with("0005:"));
    let _ = writeln!(
        out,
        "  HID_NAME={}",
        if bluetooth {
            "(Bluetooth device, name not shown)"
        } else {
            node.hid_name.as_deref().unwrap_or("(unreadable)")
        }
    );
    let Some(descriptor) = node.descriptor.as_deref() else {
        let _ = writeln!(out, "  report_descriptor: (unreadable)");
        return;
    };
    let summary = parse_report_descriptor(descriptor);
    let _ = writeln!(
        out,
        "  report_descriptor: {} bytes{}",
        descriptor.len(),
        if summary.malformed {
            " (malformed, partial parse)"
        } else {
            ""
        }
    );
    let pages: Vec<String> = summary
        .usage_pages
        .iter()
        .map(|page| format!("0x{page:04X}"))
        .collect();
    let _ = writeln!(
        out,
        "  usage pages: {}",
        if pages.is_empty() {
            "(none)".to_string()
        } else {
            pages.join(", ")
        }
    );
    for &(page, usage) in &summary.application_collections {
        let label = page_label(page)
            .map(|l| format!("  <- {l}"))
            .unwrap_or_default();
        let _ = writeln!(out, "  collection 0x{page:04X}:0x{usage:04X}{label}");
    }
    if summary.has_usage_page(EC_LIGHTING_USAGE_PAGE) {
        let _ = writeln!(out, "  ** EC lighting controller (PredatorSense 5.x) **");
        for &(id, size) in &summary.feature_reports {
            let _ = writeln!(out, "  feature report 0x{id:02X}: {size} bytes");
        }
        let _ = writeln!(out, "  descriptor hex:");
        for chunk in descriptor.chunks(16) {
            let line: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let _ = writeln!(out, "    {}", line.join(" "));
        }
    }
}

fn read_trimmed(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "(unreadable)".to_string())
}

fn hidraw_index(name: &str) -> u32 {
    name.trim_start_matches("hidraw")
        .parse()
        .unwrap_or(u32::MAX)
}

/// Builds the whole report from sysfs and `/dev`.
pub fn report() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Predator Sense lighting diagnostics (read-only)");
    let _ = writeln!(out, "app version: {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        out,
        "DMI product_name: {}",
        read_trimmed(Path::new(DMI_DIR).join("product_name"))
    );
    let _ = writeln!(
        out,
        "DMI board_name: {}",
        read_trimmed(Path::new(DMI_DIR).join("board_name"))
    );

    let mut gkbbl: Vec<String> = fs::read_dir("/dev")
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.starts_with(GKBBL_PREFIX))
                .map(|name| format!("/dev/{name}"))
                .collect()
        })
        .unwrap_or_default();
    gkbbl.sort();
    let _ = writeln!(
        out,
        "/dev/{GKBBL_PREFIX}*: {}",
        if gkbbl.is_empty() {
            "(none)".to_string()
        } else {
            gkbbl.join(", ")
        }
    );
    let _ = writeln!(out);

    let mut names: Vec<String> = fs::read_dir(HIDRAW_CLASS)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|name| hidraw_index(name));
    if names.is_empty() {
        let _ = writeln!(out, "no hidraw nodes in {HIDRAW_CLASS}");
    }
    let mut lighting_nodes = 0;
    for name in names {
        let device = Path::new(HIDRAW_CLASS).join(&name).join("device");
        let uevent = fs::read_to_string(device.join("uevent")).ok();
        let node = HidrawNode {
            hid_id: uevent.as_deref().and_then(|u| uevent_value(u, "HID_ID")),
            hid_name: uevent.as_deref().and_then(|u| uevent_value(u, "HID_NAME")),
            descriptor: fs::read(device.join("report_descriptor")).ok(),
            name,
        };
        if node
            .descriptor
            .as_deref()
            .is_some_and(|d| parse_report_descriptor(d).has_usage_page(EC_LIGHTING_USAGE_PAGE))
        {
            lighting_nodes += 1;
        }
        format_node(&node, &mut out);
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "EC lighting controller nodes (usage page 0xFF5A): {lighting_nodes}"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vendor collection 0xFF5A with feature reports A1 (10 bytes) and
    /// A4 (10 bytes), modelled on the PredatorSense 5.x EC lighting layout.
    const WITH_FF5A: &[u8] = &[
        0x06, 0x5A, 0xFF, // Usage Page (0xFF5A)
        0x09, 0x01, // Usage (1)
        0xA1, 0x01, // Collection (Application)
        0x85, 0xA1, //   Report ID (0xA1)
        0x09, 0x41, //   Usage (0x41)
        0x15, 0x00, //   Logical Minimum (0)
        0x26, 0xFF, 0x00, //   Logical Maximum (255)
        0x75, 0x08, //   Report Size (8)
        0x95, 0x0A, //   Report Count (10)
        0xB1, 0x02, //   Feature (Data,Var,Abs)
        0x85, 0xA4, //   Report ID (0xA4)
        0x09, 0x42, //   Usage (0x42)
        0x95, 0x0A, //   Report Count (10)
        0xB1, 0x02, //   Feature
        0xC0, // End Collection
    ];

    /// Generic Desktop keyboard plus the EC status page 0xFF05, no 0xFF5A.
    const WITHOUT_FF5A: &[u8] = &[
        0x05, 0x01, // Usage Page (Generic Desktop)
        0x09, 0x06, // Usage (Keyboard)
        0xA1, 0x01, // Collection (Application)
        0x85, 0x01, //   Report ID (1)
        0x75, 0x01, //   Report Size (1)
        0x95, 0x08, //   Report Count (8)
        0x81, 0x02, //   Input
        0xC0, // End Collection
        0x06, 0x05, 0xFF, // Usage Page (0xFF05)
        0x09, 0x01, // Usage (1)
        0xA1, 0x01, // Collection (Application)
        0x85, 0x02, //   Report ID (2)
        0x75, 0x08, 0x95, 0x02, //   8 bits x 2
        0x81, 0x02, //   Input
        0xC0, // End Collection
    ];

    #[test]
    fn finds_the_ec_lighting_page_and_its_feature_reports() {
        let summary = parse_report_descriptor(WITH_FF5A);
        assert!(!summary.malformed);
        assert_eq!(summary.usage_pages, vec![0xFF5A]);
        assert_eq!(summary.application_collections, vec![(0xFF5A, 0x0001)]);
        assert_eq!(summary.feature_reports, vec![(0xA1, 10), (0xA4, 10)]);
        assert!(summary.has_usage_page(EC_LIGHTING_USAGE_PAGE));
    }

    #[test]
    fn a_descriptor_without_ff5a_is_not_flagged() {
        let summary = parse_report_descriptor(WITHOUT_FF5A);
        assert!(!summary.malformed);
        assert_eq!(summary.usage_pages, vec![0x0001, 0xFF05]);
        assert_eq!(
            summary.application_collections,
            vec![(0x0001, 0x0006), (0xFF05, 0x0001)]
        );
        assert!(!summary.has_usage_page(EC_LIGHTING_USAGE_PAGE));
        assert!(summary.feature_reports.is_empty());
    }

    #[test]
    fn data_bytes_that_look_like_ff5a_are_not_a_usage_page() {
        // 5A FF appears only as Logical Maximum data, never as Usage Page.
        let descriptor = [0x05, 0x01, 0x27, 0x06, 0x5A, 0xFF, 0x00, 0x09, 0x02];
        let summary = parse_report_descriptor(&descriptor);
        assert!(!summary.malformed);
        assert!(!summary.has_usage_page(EC_LIGHTING_USAGE_PAGE));
    }

    #[test]
    fn long_items_are_skipped_whole() {
        // Long item whose data holds 06 5A FF, then the real page 0x0001.
        let descriptor = [0xFE, 0x03, 0x00, 0x06, 0x5A, 0xFF, 0x05, 0x01];
        let summary = parse_report_descriptor(&descriptor);
        assert!(!summary.malformed);
        assert_eq!(summary.usage_pages, vec![0x0001]);
    }

    #[test]
    fn extended_usage_names_its_page() {
        // Usage (0xFF5A0001) as a 4-byte local item, then Collection.
        let descriptor = [0x0B, 0x01, 0x00, 0x5A, 0xFF, 0xA1, 0x01, 0xC0];
        let summary = parse_report_descriptor(&descriptor);
        assert_eq!(summary.usage_pages, vec![0xFF5A]);
        assert_eq!(summary.application_collections, vec![(0xFF5A, 0x0001)]);
    }

    #[test]
    fn push_and_pop_restore_the_usage_page() {
        let descriptor = [
            0x05, 0x01, 0xA4, 0x06, 0x5A, 0xFF, 0xB4, 0x09, 0x06, 0xA1, 0x01, 0xC0,
        ];
        let summary = parse_report_descriptor(&descriptor);
        assert!(!summary.malformed);
        assert_eq!(summary.application_collections, vec![(0x0001, 0x0006)]);
    }

    #[test]
    fn truncated_and_invalid_input_never_panics() {
        let cases: &[&[u8]] = &[
            &[],
            &[0x06],
            &[0x06, 0x5A],
            &[0x07, 0x5A, 0xFF, 0x00],
            &[0xFE],
            &[0xFE, 0xFF],
            &[0xFE, 0xFF, 0x00, 0x01],
            &[0xC0, 0xC0, 0xB4],
            &[0x0C, 0x1C, 0xFF],
        ];
        for case in cases {
            let summary = parse_report_descriptor(case);
            if !case.is_empty() {
                assert!(summary.malformed, "{case:02x?} should be malformed");
            }
        }
        // Huge size times count does not overflow.
        let big = [
            0x77, 0xFF, 0xFF, 0xFF, 0xFF, 0x97, 0xFF, 0xFF, 0xFF, 0xFF, 0xB1, 0x02,
        ];
        let summary = parse_report_descriptor(&big);
        assert_eq!(summary.feature_reports.len(), 1);
        // A full descriptor followed by garbage keeps what was parsed.
        let mut partial = WITH_FF5A.to_vec();
        partial.extend_from_slice(&[0x26, 0xFF]);
        let summary = parse_report_descriptor(&partial);
        assert!(summary.malformed);
        assert!(summary.has_usage_page(EC_LIGHTING_USAGE_PAGE));
    }

    #[test]
    fn the_node_section_marks_the_lighting_controller() {
        let node = HidrawNode {
            name: "hidraw0".into(),
            hid_id: Some("0018:00001025:0000174B".into()),
            hid_name: Some("i2c-1025174B:00".into()),
            descriptor: Some(WITH_FF5A.to_vec()),
        };
        let mut out = String::new();
        format_node(&node, &mut out);
        assert!(out.contains("HID_ID=0018:00001025:0000174B"));
        assert!(out.contains("usage pages: 0xFF5A"));
        assert!(out.contains("EC lighting controller (PredatorSense 5.x)"));
        assert!(out.contains("feature report 0xA4: 10 bytes"));
        assert!(out.contains("06 5a ff"));

        let plain = HidrawNode {
            descriptor: Some(WITHOUT_FF5A.to_vec()),
            ..node
        };
        let mut out = String::new();
        format_node(&plain, &mut out);
        assert!(!out.contains("EC lighting controller"));
        assert!(out.contains("EC status (mode key)"));
        assert!(!out.contains("descriptor hex"));
    }

    /// The report goes into public issues: a Bluetooth device's name, often its owner's,
    /// is left out; other buses keep theirs.
    #[test]
    fn a_bluetooth_device_name_is_not_shown() {
        let headphones = HidrawNode {
            name: "hidraw5".into(),
            hid_id: Some("0005:0000004C:00000314".into()),
            hid_name: Some("Alice's Headphones".into()),
            descriptor: None,
        };
        let mut out = String::new();
        format_node(&headphones, &mut out);
        assert!(!out.contains("Alice"), "{out}");
        assert!(out.contains("HID_ID=0005:0000004C:00000314"));
        assert!(out.contains("(Bluetooth device, name not shown)"));

        let usb = HidrawNode {
            hid_id: Some("0003:000025A7:0000FA61".into()),
            hid_name: Some("Compx 2.4G Receiver".into()),
            ..headphones
        };
        let mut out = String::new();
        format_node(&usb, &mut out);
        assert!(out.contains("HID_NAME=Compx 2.4G Receiver"));
    }

    #[test]
    fn uevent_values_are_read_by_exact_key() {
        let uevent = "HID_ID=0018:00001025:0000174B\nHID_NAME=i2c-1025174B:00\nHID_PHYS=x";
        assert_eq!(
            uevent_value(uevent, "HID_ID").as_deref(),
            Some("0018:00001025:0000174B")
        );
        assert_eq!(
            uevent_value(uevent, "HID_NAME").as_deref(),
            Some("i2c-1025174B:00")
        );
        assert_eq!(uevent_value(uevent, "HID_UNIQ"), None);
    }
}

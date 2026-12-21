//! `predator-sense --diagnose-lighting`: a read-only report of the HID nodes
//! and lighting device files this machine exposes, in plain text meant to be
//! pasted into an issue.
//!
//! By default it only reads sysfs and lists `/dev`. It never opens a
//! `/dev/hidraw*` node, never issues an ioctl and never sends a feature
//! report.
//!
//! With `--probe` (explicit, usually as root) it also opens, read-only, the
//! hidraw nodes whose report descriptor has the usage page `0xFF5A` and
//! declares feature report `A1`, and issues one `HIDIOCGFEATURE` for `A1` on
//! each: the target list the official app reads first. No `HIDIOCSFEATURE`,
//! no `write()`, no output report, on any node.
//!
//! The point is the EC lighting controller of the PredatorSense 5.x
//! generation: the official app does not look it up by vendor/product ID but
//! by the top-level Usage Page `0xFF5A` of each HID interface. On an I2C-HID
//! EC (`1025:174B`) that collection would sit on the same hidraw node as the
//! mode key, so only parsing the report descriptor tells whether it exists.

use predator_sense_protocol::ec_lighting;
use predator_sense_protocol::{darfon, sunrex};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// Command-line switch that prints this report and exits.
pub const DIAGNOSE_LIGHTING_ARGUMENT: &str = "--diagnose-lighting";

/// Second switch: also read feature report `A1` of the `0xFF5A` nodes.
pub const PROBE_ARGUMENT: &str = "--probe";

/// How the probe asks to be run again when the node is root-only.
const PROBE_AS_ROOT: &str = "sudo /opt/predator-sense/predator-sense --diagnose-lighting --probe";

/// Largest `A1` buffer the probe asks for (report ID included). Real target
/// lists are a few bytes; this only bounds a bogus descriptor.
const PROBE_MAX_LEN: usize = 1 + 255;

/// Usage Page of the EC lighting controller the PredatorSense 5.x lighting
/// libraries accept (`HIDP_CAPS.UsagePage == 0xFF5A`).
pub const EC_LIGHTING_USAGE_PAGE: u16 = ec_lighting::USAGE_PAGE;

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
    /// Usage page of every collection at any depth and of any type
    /// (Physical, Application, Logical, ...), without duplicates.
    pub collection_pages: Vec<u16>,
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
                        let (page, usage) = match local_usages.first() {
                            Some(&(Some(page), usage)) => (page, usage),
                            Some(&(None, usage)) => (global.usage_page, usage),
                            None => (global.usage_page, 0),
                        };
                        push_page(&mut summary.collection_pages, page);
                        if depth == 0 && value == 0x01 {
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
                // Usage (0), Usage Minimum (1) and Usage Maximum (2) carry
                // the usage page in their upper 16 bits when the item is 32
                // bits wide (HID 1.11, 6.2.2.8). Every such page is recorded,
                // so a hostile descriptor cannot hide a keyboard page there.
                if size == 4 && tag <= 0x2 {
                    let page = (value >> 16) as u16;
                    push_page(&mut summary.usage_pages, page);
                    if tag == 0x0 {
                        local_usages.push((Some(page), value as u16));
                    }
                } else if tag == 0x0 {
                    local_usages.push((None, value as u16));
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
        darfon::VENDOR_USAGE_PAGE => Some("Darfon lighting (cover logo / Infinity Ring)"),
        sunrex::VENDOR_USAGE_PAGE => Some("Sunrex keyboard"),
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

pub(crate) fn uevent_value(uevent: &str, key: &str) -> Option<String> {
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
    // For a Darfon device the report has to say which of its two or three
    // interfaces can actually be written. On a PH18-73 the vendor collection
    // sits on interface 0 while the kernel lists interface 1 first, and a
    // frame sent to that node is refused - the difference between "no
    // lighting on this machine" and a working strip in an issue report.
    if node
        .hid_id
        .as_deref()
        .is_some_and(|id| id.contains(&format!("{:08X}", darfon::VENDOR)))
    {
        let _ = writeln!(
            out,
            "  Darfon lighting: {}",
            if summary.has_usage_page(darfon::VENDOR_USAGE_PAGE) {
                "this interface takes feature reports"
            } else {
                "no vendor collection here - a frame sent to this node is refused"
            }
        );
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

/// What reading feature report `A1` of one `0xFF5A` node gave.
#[derive(Debug)]
pub enum ProbeOutcome {
    /// The descriptor declares no feature report `A1`: nothing was opened.
    NoTargetListReport,
    /// The node name is not `hidraw<N>`: nothing was opened.
    UnexpectedName,
    /// Opening `/dev/hidrawN` read-only failed.
    OpenFailed(io::Error),
    /// `HIDIOCGFEATURE` failed.
    ReadFailed(io::Error),
    /// The bytes the kernel returned, report ID first.
    Reply(Vec<u8>),
}

/// Size in bytes of feature report `A1` declared by `summary`, report ID
/// byte included, or `None` when the descriptor declares no `A1`.
fn target_list_len(summary: &DescriptorSummary) -> Option<usize> {
    summary
        .feature_reports
        .iter()
        .find(|&&(id, _)| id == ec_lighting::REPORT_TARGET_LIST)
        .map(|&(_, size)| (1 + size).clamp(2, PROBE_MAX_LEN))
}

fn is_hidraw_name(name: &str) -> bool {
    name.strip_prefix("hidraw")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Opens `/dev/<name>` read-only and issues one `HIDIOCGFEATURE` for `A1`.
/// Nothing is written to the node.
fn probe_node(name: &str, summary: &DescriptorSummary) -> ProbeOutcome {
    let Some(len) = target_list_len(summary) else {
        return ProbeOutcome::NoTargetListReport;
    };
    if !is_hidraw_name(name) {
        return ProbeOutcome::UnexpectedName;
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(Path::new("/dev").join(name))
    {
        Ok(file) => file,
        Err(e) => return ProbeOutcome::OpenFailed(e),
    };
    let mut buffer = vec![0u8; len];
    buffer[0] = ec_lighting::REPORT_TARGET_LIST;
    // SAFETY: `buffer` is `len` bytes long and the request encodes `len`, so
    // the kernel writes at most `len` bytes into it.
    let ret = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            crate::hardware::hid_rgb::hid_feature_ioctl(0x07, len),
            buffer.as_mut_ptr(),
        )
    };
    if ret < 0 {
        return ProbeOutcome::ReadFailed(io::Error::last_os_error());
    }
    buffer.truncate((ret as usize).min(len));
    ProbeOutcome::Reply(buffer)
}

/// Formats the probe result of one node.
pub fn format_probe(outcome: &ProbeOutcome, out: &mut String) {
    let _ = writeln!(out, "  probe (feature report 0xA1, read only):");
    match outcome {
        ProbeOutcome::NoTargetListReport => {
            let _ = writeln!(
                out,
                "    not probed: the descriptor declares no feature report 0xA1"
            );
        }
        ProbeOutcome::UnexpectedName => {
            let _ = writeln!(out, "    not probed: unexpected node name");
        }
        ProbeOutcome::OpenFailed(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = writeln!(out, "    not probed: permission denied, run it as root:");
            let _ = writeln!(out, "    {PROBE_AS_ROOT}");
        }
        ProbeOutcome::OpenFailed(e) => {
            let _ = writeln!(out, "    open failed: {e}");
        }
        ProbeOutcome::ReadFailed(e) => {
            let _ = writeln!(out, "    HIDIOCGFEATURE failed: {e}");
        }
        ProbeOutcome::Reply(reply) => {
            let hex: Vec<String> = reply.iter().map(|b| format!("{b:02x}")).collect();
            let _ = writeln!(out, "    reply ({} bytes): {}", reply.len(), hex.join(" "));
            match ec_lighting::parse_target_list(reply) {
                Ok(targets) => {
                    let _ = writeln!(out, "    targets: {}", targets.len());
                    for &target in &targets {
                        let _ = writeln!(
                            out,
                            "      0x{target:02X} {}",
                            ec_lighting::target_name(target).unwrap_or("(unknown)")
                        );
                    }
                    let _ = writeln!(
                        out,
                        "    cover logo (0x83): {}",
                        if targets.contains(&ec_lighting::TARGET_COVER_LOGO) {
                            "listed"
                        } else {
                            "not listed"
                        }
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "    not a target list: {e}");
                }
            }
        }
    }
}

/// What this app's own lookups decide about the machine it is running on.
///
/// The node listing above answers "what is connected"; this answers "what the
/// app would do about it", which is the question an issue report usually needs:
/// a chassis can have the right devices and still be driven through the wrong
/// interface, and that is invisible in a plain sysfs dump. Computed from the
/// same functions the app uses, and it only reads sysfs - nothing is opened
/// and no ioctl is issued, so the default report keeps that promise.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DetectionSummary {
    /// The bar transport the app picks (`light_bar::transport()`).
    pub bar_transport: Option<&'static str>,
    /// The node a strip write would go to.
    pub strip_node: Option<String>,
    /// The node the rear bar is written on - a bar-capable logo chip. None on a
    /// chassis without one; on the PH18-73 it is the same node as `logo_node`,
    /// because one chip carries the logo and that bar.
    pub rear_bar_node: Option<String>,
    /// The node a cover-logo write would go to.
    pub logo_node: Option<String>,
    /// The node a keyboard write would go to.
    pub keyboard_node: Option<String>,
    /// Whether an ENEK5130 I2C-HID controller is present at all. Which targets
    /// it advertises is a `--probe` question.
    pub hid_rgb_present: bool,
}

/// [`DetectionSummary`] as the app's own code computes it on this machine.
pub fn detect_for_report() -> DetectionSummary {
    let shown = |path: Option<std::path::PathBuf>| path.map(|p| p.display().to_string());
    DetectionSummary {
        bar_transport: crate::hardware::light_bar::transport().map(|t| t.label()),
        strip_node: shown(crate::hardware::magic_rgb::ring_node()),
        rear_bar_node: shown(crate::hardware::magic_rgb::rear_bar_node()),
        logo_node: shown(crate::hardware::magic_rgb::logo_node()),
        keyboard_node: shown(crate::hardware::magic_rgb::keyboard_node()),
        hid_rgb_present: crate::hardware::hid_rgb::is_available(),
    }
}

fn format_detection(summary: &DetectionSummary, out: &mut String) {
    let _ = writeln!(out, "what this app would drive:");
    let _ = writeln!(
        out,
        "  light bar: {}",
        summary.bar_transport.unwrap_or("no transport it can reach")
    );
    for (label, node) in [
        ("USB front strip and hand rest", &summary.strip_node),
        ("USB rear bar", &summary.rear_bar_node),
        ("USB cover logo", &summary.logo_node),
        ("USB keyboard", &summary.keyboard_node),
    ] {
        let _ = writeln!(out, "  {label}: {}", node.as_deref().unwrap_or("(no device)"));
    }
    if summary.rear_bar_node.is_some() && summary.rear_bar_node == summary.logo_node {
        // Not a duplicate line: on this chassis one Darfon chip carries the lid
        // logo *and* the rear bar, while the front strip is a second chip
        // (`docs/PH18-73-FINDINGS.md` §23). Saying so beats a reader assuming a bug.
        let _ = writeln!(
            out,
            "    (the rear bar and the cover logo share that node and its lamp zone 0x01 - one light group: a colour written for one paints both; the front strip is a different chip)"
        );
    }
    let _ = writeln!(
        out,
        "  ENEK5130 I2C-HID: {}",
        if summary.hid_rgb_present {
            "present (which targets it advertises needs --probe)"
        } else {
            "absent"
        }
    );
    let _ = writeln!(out);
}

/// Builds the whole report from sysfs and `/dev`. With `probe`, also reads
/// feature report `A1` of each `0xFF5A` node (see [`probe_node`]).
pub fn report(probe: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Predator Sense lighting diagnostics (read-only)");
    let _ = writeln!(
        out,
        "probe: {}",
        if probe {
            "on (reads feature report 0xA1 of 0xFF5A nodes, writes nothing)"
        } else {
            "off (sysfs only, no device opened)"
        }
    );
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
    let _ = writeln!(out, "{}", crate::hardware::magic_rgb::software_animation_report());
    let _ = writeln!(out);

    format_detection(&detect_for_report(), &mut out);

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
        format_node(&node, &mut out);
        let summary = node.descriptor.as_deref().map(parse_report_descriptor);
        if let Some(summary) = summary.filter(|s| s.has_usage_page(EC_LIGHTING_USAGE_PAGE)) {
            lighting_nodes += 1;
            if probe {
                format_probe(&probe_node(&node.name, &summary), &mut out);
            }
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "EC lighting controller nodes (usage page 0xFF5A): {lighting_nodes}"
    );
    if lighting_nodes > 0 && !probe {
        let _ = writeln!(
            out,
            "to read their target list (feature report 0xA1, read only): {PROBE_AS_ROOT}"
        );
    }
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

    /// The strip's real descriptor, read off a PH18-73's interface 0
    /// (`/sys/class/hidraw/hidraw5/device/report_descriptor`) on 2026-12-04:
    /// Usage Page 0xFF01, Usage 0x01, a 64-byte input report, a 64-byte output
    /// report and an 8-byte feature report.
    const STRIP_INTERFACE: [u8; 31] = [
        0x06, 0x01, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
        0x40, 0x09, 0x20, 0x81, 0x02, 0x09, 0x21, 0x91, 0x02, 0x09, 0x22, 0x95, 0x08, 0xB1, 0x02,
        0xC0,
    ];

    #[test]
    fn a_darfon_interface_says_whether_it_takes_a_frame() {
        let strip = HidrawNode {
            name: "hidraw5".into(),
            hid_id: Some("0003:00000D62:0000A21A".into()),
            hid_name: Some("Darfon InfiniteRing".into()),
            descriptor: Some(STRIP_INTERFACE.to_vec()),
        };
        let mut out = String::new();
        format_node(&strip, &mut out);
        assert!(out.contains("usage pages: 0xFF01"), "{out}");
        assert!(
            out.contains("Darfon lighting (cover logo / Infinity Ring)"),
            "{out}"
        );
        assert!(
            out.contains("this interface takes feature reports"),
            "{out}"
        );

        // The same product's other interface: no vendor collection, so the
        // report says the frame would be refused there.
        let other = HidrawNode {
            descriptor: Some(vec![0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0]),
            ..strip
        };
        let mut out = String::new();
        format_node(&other, &mut out);
        assert!(
            out.contains("a frame sent to this node is refused"),
            "{out}"
        );
        assert!(!out.contains("takes feature reports"), "{out}");
    }

    #[test]
    fn the_detection_section_names_the_transport_and_the_nodes() {
        // The fixture is the shape a PH18-73 actually produces (measured
        // 2026-12-04): no WMI node, the strip on hidraw5, the logo on hidraw9,
        // the keyboard on hidraw3, and an ENEK5130 present.
        let mut out = String::new();
        format_detection(
            &DetectionSummary {
                bar_transport: Some("USB strip (no WMI node on this chassis)"),
                strip_node: Some("/dev/hidraw5".into()),
                rear_bar_node: Some("/dev/hidraw9".into()),
                logo_node: Some("/dev/hidraw9".into()),
                keyboard_node: Some("/dev/hidraw3".into()),
                hid_rgb_present: true,
            },
            &mut out,
        );
        assert!(
            out.contains("USB strip (no WMI node on this chassis)"),
            "{out}"
        );
        assert!(out.contains("/dev/hidraw5"), "{out}");
        assert!(out.contains("/dev/hidraw9"), "{out}");
        // The two bars are named as two lights, and the strip chip is not
        // labelled the rear one - that was the wrong claim this module used to
        // print, and a report is what a maintainer triages from.
        assert!(
            out.contains("USB front strip and hand rest") && out.contains("USB rear bar"),
            "{out}"
        );
        assert!(
            !out.contains("USB strip (rear)"),
            "the old label called the front chip the rear bar: {out}"
        );
        assert!(out.contains("share that node"), "{out}");
        assert!(out.contains("needs --probe"), "{out}");

        // A machine the app cannot drive says so plainly.
        let mut empty = String::new();
        format_detection(&DetectionSummary::default(), &mut empty);
        assert!(empty.contains("no transport it can reach"), "{empty}");
        assert!(empty.contains("(no device)"), "{empty}");
        assert!(empty.contains("absent"), "{empty}");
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
    fn the_probe_buffer_is_sized_from_the_descriptor() {
        let summary = parse_report_descriptor(WITH_FF5A);
        // A1 is 10 bytes plus the report ID.
        assert_eq!(target_list_len(&summary), Some(11));
        assert_eq!(
            target_list_len(&parse_report_descriptor(WITHOUT_FF5A)),
            None
        );
        let huge = DescriptorSummary {
            feature_reports: vec![(0xA1, 100_000)],
            ..DescriptorSummary::default()
        };
        assert_eq!(target_list_len(&huge), Some(PROBE_MAX_LEN));
    }

    #[test]
    fn only_hidraw_node_names_are_probed() {
        assert!(is_hidraw_name("hidraw0"));
        assert!(is_hidraw_name("hidraw12"));
        assert!(!is_hidraw_name("hidraw"));
        assert!(!is_hidraw_name("hidraw1/../mem"));
        assert!(!is_hidraw_name("mem"));
        // No A1 in the descriptor: nothing is opened, whatever the name.
        let summary = parse_report_descriptor(WITHOUT_FF5A);
        assert!(matches!(
            probe_node("hidraw0", &summary),
            ProbeOutcome::NoTargetListReport
        ));
        let summary = parse_report_descriptor(WITH_FF5A);
        assert!(matches!(
            probe_node("../mem", &summary),
            ProbeOutcome::UnexpectedName
        ));
    }

    #[test]
    fn a_target_list_with_the_cover_logo_is_decoded() {
        let reply = vec![0xA1, 3, 0x65, 0x25, 0x83, 0, 0, 0, 0, 0, 0];
        let mut out = String::new();
        format_probe(&ProbeOutcome::Reply(reply), &mut out);
        assert!(out.contains("reply (11 bytes): a1 03 65 25 83 00"), "{out}");
        assert!(out.contains("targets: 3"));
        assert!(out.contains("0x65 ModeKeyLED"));
        assert!(out.contains("0x25 RearLightbar"));
        assert!(out.contains("0x83 CoverLogoLED"));
        assert!(out.contains("cover logo (0x83): listed"));
    }

    #[test]
    fn a_target_list_without_the_cover_logo_says_so() {
        let mut out = String::new();
        format_probe(&ProbeOutcome::Reply(vec![0xA1, 2, 0x20, 0x99]), &mut out);
        assert!(out.contains("0x20 Lightbar"));
        assert!(out.contains("0x99 (unknown)"));
        assert!(out.contains("cover logo (0x83): not listed"));
    }

    #[test]
    fn a_bad_reply_is_shown_raw_and_not_decoded() {
        let mut out = String::new();
        format_probe(&ProbeOutcome::Reply(vec![0xA1, 9, 0x83]), &mut out);
        assert!(out.contains("reply (3 bytes): a1 09 83"));
        assert!(out.contains("not a target list: reply lists 9 targets"));
        assert!(!out.contains("cover logo"));
    }

    #[test]
    fn permission_denied_says_how_to_run_as_root() {
        let mut out = String::new();
        format_probe(
            &ProbeOutcome::OpenFailed(io::Error::from(io::ErrorKind::PermissionDenied)),
            &mut out,
        );
        assert!(out.contains("permission denied"));
        assert!(out.contains("sudo /opt/predator-sense/predator-sense --diagnose-lighting --probe"));

        let mut out = String::new();
        format_probe(
            &ProbeOutcome::ReadFailed(io::Error::from_raw_os_error(libc::EIO)),
            &mut out,
        );
        assert!(out.contains("HIDIOCGFEATURE failed"));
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

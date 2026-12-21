//! `predator-sense --diagnose-hotkey [--seconds N]`: a read-only listener that
//! shows which input node reacts when the PredatorSense key is pressed, for
//! models where the key does not arrive as a standard evdev key event.
//!
//! Safety rules, all enforced before any device is opened:
//!
//! - Nothing happens without the explicit `--diagnose-hotkey` switch.
//! - Nodes are opened read-only (`O_RDONLY | O_NONBLOCK`). No `write()`, no
//!   ioctl, no feature or output report is ever sent.
//! - Only hidraw nodes whose descriptor uses vendor-defined usage pages
//!   (`>= 0xFF00`) and nothing else are read: every usage page and every
//!   collection, at any depth, must be vendor-defined. A node that also
//!   carries a standard page (keyboard, keypad, mouse, touchpad, consumer
//!   control, ...) is never opened.
//! - The evdev list is only read from sysfs; no `/dev/input` node is opened.
//! - The listener asks for explicit consent on the terminal and needs a
//!   terminal on stdin, so it cannot run unattended.
//! - It runs for a bounded time (default 15 s, at most 60 s).

use crate::hardware::lighting_diagnostics::{
    parse_report_descriptor, uevent_value, DescriptorSummary,
};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

/// Command-line switch that starts the listener.
pub const DIAGNOSE_HOTKEY_ARGUMENT: &str = "--diagnose-hotkey";

/// Optional second switch: how long to listen, in seconds.
pub const SECONDS_ARGUMENT: &str = "--seconds";

pub const DEFAULT_SECONDS: u64 = 15;
pub const MAX_SECONDS: u64 = 60;

/// Most bytes of one report that are printed.
pub const MAX_PRINTED_BYTES: usize = 64;

/// Read buffer: larger than any sane report, so none is cut by the kernel.
const READ_BUFFER_LEN: usize = 4096;

/// A node that streams reports (a sensor, say) must not flood the terminal.
const MAX_REPORTS_PER_NODE: usize = 100;

/// First vendor-defined usage page (HID 1.11, section 5.1).
const VENDOR_PAGE_START: u16 = 0xFF00;
const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
const USAGE_KEYBOARD: u16 = 0x06;
const USAGE_KEYPAD: u16 = 0x07;
const USAGE_PAGE_KEYBOARD_KEYPAD: u16 = 0x07;

const HIDRAW_CLASS: &str = "/sys/class/hidraw";
const INPUT_CLASS: &str = "/sys/class/input";
const RUN_AS_ROOT: &str = "sudo /opt/predator-sense/predator-sense --diagnose-hotkey";

/// Parses what follows `--diagnose-hotkey`: nothing, or `--seconds N` with
/// `N` between 1 and [`MAX_SECONDS`].
pub fn parse_seconds(arguments: &[String]) -> Result<u64, String> {
    match arguments {
        [] => Ok(DEFAULT_SECONDS),
        [flag, value] if flag == SECONDS_ARGUMENT => match value.parse::<u64>() {
            Ok(n) if (1..=MAX_SECONDS).contains(&n) => Ok(n),
            _ => Err(format!(
                "{SECONDS_ARGUMENT} takes a whole number from 1 to {MAX_SECONDS}, got {value:?}"
            )),
        },
        [other, ..] => Err(format!(
            "unknown option {other:?} after {DIAGNOSE_HOTKEY_ARGUMENT}, only {SECONDS_ARGUMENT} <N> is accepted"
        )),
    }
}

/// Why a hidraw node is, or is not, read.
#[derive(Debug, PartialEq, Eq)]
pub enum Eligibility {
    /// Every top-level collection is vendor-defined and there is no keyboard usage.
    Vendor,
    /// A vendor page is present but so is a standard keyboard or keypad.
    RefusedKeyboard,
    /// Not purely vendor-defined (standard or mixed input device): never opened.
    RefusedNoVendorPage,
    /// The descriptor could not be parsed to the end: when in doubt, closed.
    RefusedMalformed,
}

/// The one gate every node goes through before it is opened.
pub fn eligibility(summary: &DescriptorSummary) -> Eligibility {
    if summary.malformed {
        return Eligibility::RefusedMalformed;
    }
    let keyboard_page = summary.has_usage_page(USAGE_PAGE_KEYBOARD_KEYPAD);
    let keyboard_collection = summary
        .application_collections
        .iter()
        .any(|&(page, usage)| {
            page == USAGE_PAGE_GENERIC_DESKTOP && (usage == USAGE_KEYBOARD || usage == USAGE_KEYPAD)
        });
    if keyboard_page || keyboard_collection {
        return Eligibility::RefusedKeyboard;
    }
    // Everything the descriptor mentions must be vendor-defined: every usage
    // page anywhere (a standard page such as 0x01 or 0x0C is refused too) and
    // every collection of any type or depth, not only the top-level
    // Application ones. A node that also carries a mouse, touchpad or
    // consumer-control part is a general input device.
    let all_vendor = !summary.application_collections.is_empty()
        && summary
            .application_collections
            .iter()
            .all(|&(page, _)| page >= VENDOR_PAGE_START)
        && summary
            .collection_pages
            .iter()
            .all(|&page| page >= VENDOR_PAGE_START)
        && summary
            .usage_pages
            .iter()
            .all(|&page| page >= VENDOR_PAGE_START);
    if all_vendor {
        Eligibility::Vendor
    } else {
        Eligibility::RefusedNoVendorPage
    }
}

/// `"0003:000004F2:00000117"` (kernel `HID_ID`: bus, vendor, product) to
/// `"04F2:0117"`.
pub fn vid_pid_from_hid_id(hid_id: &str) -> Option<String> {
    let mut parts = hid_id.split(':');
    let _bus = parts.next()?;
    let vendor = u32::from_str_radix(parts.next()?, 16).ok()?;
    let product = u32::from_str_radix(parts.next()?, 16).ok()?;
    if parts.next().is_some() || vendor > 0xFFFF || product > 0xFFFF {
        return None;
    }
    Some(format!("{vendor:04X}:{product:04X}"))
}

/// One printed line for a report: seconds since the start, node, length and
/// up to [`MAX_PRINTED_BYTES`] bytes in hex.
pub fn format_report(elapsed: Duration, node: &str, bytes: &[u8]) -> String {
    let shown = &bytes[..bytes.len().min(MAX_PRINTED_BYTES)];
    let hex: Vec<String> = shown.iter().map(|b| format!("{b:02x}")).collect();
    let more = if bytes.len() > shown.len() {
        format!(" (+{} bytes not shown)", bytes.len() - shown.len())
    } else {
        String::new()
    };
    format!(
        "[{:6.3}s] {node} len={}: {}{more}",
        elapsed.as_secs_f64(),
        bytes.len(),
        hex.join(" ")
    )
}

/// Drops control characters (ESC, CR, ...) from text a device supplied, so a
/// hostile name cannot drive the terminal of the user running this as root,
/// and cannot garble the output that is pasted into an issue.
pub fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// One hidraw node as listed, with the decision taken for it.
struct Listed {
    /// Raw `HID_ID` and descriptor as read, kept to detect a node that was
    /// replaced between the listing and the open.
    hid_id: Option<String>,
    descriptor: Option<Vec<u8>>,
    name: String,
    vid_pid: String,
    hid_name: String,
    pages: String,
    eligibility: Eligibility,
}

fn hidraw_index(name: &str) -> u32 {
    name.trim_start_matches("hidraw")
        .parse()
        .unwrap_or(u32::MAX)
}

fn is_hidraw_name(name: &str) -> bool {
    name.strip_prefix("hidraw")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn list_hidraw() -> Vec<Listed> {
    let mut names: Vec<String> = fs::read_dir(HIDRAW_CLASS)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| is_hidraw_name(name))
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|name| hidraw_index(name));
    names.into_iter().map(inspect_hidraw).collect()
}

/// Reads one hidraw node from sysfs and decides whether it may be opened.
/// `name` must already be a validated `hidraw<digits>`.
fn inspect_hidraw(name: String) -> Listed {
    let device = Path::new(HIDRAW_CLASS).join(&name).join("device");
    let uevent = fs::read_to_string(device.join("uevent")).ok();
    let hid_id = uevent.as_deref().and_then(|u| uevent_value(u, "HID_ID"));
    let bluetooth = hid_id.as_deref().is_some_and(|id| id.starts_with("0005:"));
    let hid_name = if bluetooth {
        "(Bluetooth device, name not shown)".to_string()
    } else {
        uevent
            .as_deref()
            .and_then(|u| uevent_value(u, "HID_NAME"))
            .map(|n| printable(&n))
            .unwrap_or_else(|| "(unreadable)".to_string())
    };
    let vid_pid = hid_id
        .as_deref()
        .and_then(vid_pid_from_hid_id)
        .unwrap_or_else(|| "(unknown)".to_string());
    let descriptor = fs::read(device.join("report_descriptor")).ok();
    let summary = descriptor.as_deref().map(parse_report_descriptor);
    let (pages, eligibility) = match &summary {
        Some(summary) => (
            summary
                .usage_pages
                .iter()
                .map(|p| format!("0x{p:04X}"))
                .collect::<Vec<_>>()
                .join(", "),
            eligibility(summary),
        ),
        None => (
            "(descriptor unreadable)".to_string(),
            Eligibility::RefusedMalformed,
        ),
    };
    Listed {
        hid_id,
        descriptor,
        name,
        vid_pid,
        hid_name,
        pages,
        eligibility,
    }
}

/// True when `now`, read again just before the open, is the node that was
/// listed and approved: same `HID_ID`, byte-identical descriptor, still
/// eligible. A `hidrawN` number can be reused by another device while the
/// prompt waits for a person.
fn still_the_listed_node(listed: &Listed, now: &Listed) -> bool {
    now.eligibility == Eligibility::Vendor
        && listed.hid_id.is_some()
        && listed.hid_id == now.hid_id
        && listed.descriptor.is_some()
        && listed.descriptor == now.descriptor
}

/// The evdev nodes the kernel lists, from sysfs only. Nothing is opened.
fn list_evdev() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(INPUT_CLASS)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| {
                    name.strip_prefix("event")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|n| {
        n.trim_start_matches("event")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    names
        .into_iter()
        .map(|name| {
            let device = Path::new(INPUT_CLASS).join(&name).join("device");
            let read = |file: &str| {
                fs::read_to_string(device.join(file))
                    .map(|s| printable(s.trim()))
                    .ok()
            };
            let bus = read("id/bustype").unwrap_or_default();
            let vid_pid = match (read("id/vendor"), read("id/product")) {
                (Some(v), Some(p)) => format!("{}:{}", v.to_uppercase(), p.to_uppercase()),
                _ => "(unknown)".to_string(),
            };
            let label = if bus == "0005" {
                "(Bluetooth device, name not shown)".to_string()
            } else {
                read("name").unwrap_or_else(|| "(unreadable)".to_string())
            };
            format!("{name}  {vid_pid}  {label}")
        })
        .collect()
}

/// The inventory printed before anything is opened.
fn format_inventory(listed: &[Listed], evdev: &[String]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Predator Sense hotkey diagnostics (read-only)");
    let _ = writeln!(out, "app version: {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(out);
    let _ = writeln!(out, "hidraw nodes:");
    if listed.is_empty() {
        let _ = writeln!(out, "  (none in {HIDRAW_CLASS})");
    }
    for node in listed {
        let verdict = match node.eligibility {
            Eligibility::Vendor => "will be read (vendor-only collections)",
            Eligibility::RefusedKeyboard => "never opened (also a keyboard or keypad)",
            Eligibility::RefusedNoVendorPage => "never opened (not a vendor-only node)",
            Eligibility::RefusedMalformed => "never opened (descriptor unreadable or malformed)",
        };
        let _ = writeln!(
            out,
            "  {}  {}  {}  usage pages: {}  -> {verdict}",
            node.name,
            node.vid_pid,
            node.hid_name,
            if node.pages.is_empty() {
                "(none)"
            } else {
                &node.pages
            }
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "evdev nodes (listed from sysfs, never opened):");
    if evdev.is_empty() {
        let _ = writeln!(out, "  (none in {INPUT_CLASS})");
    }
    for line in evdev {
        let _ = writeln!(out, "  {line}");
    }
    out
}

/// What the user is told, and must accept, before any node is opened.
fn consent_text(seconds: u64, nodes: usize) -> String {
    format!(
        "\nThis will open {nodes} hidraw node(s) read-only for {seconds} s and print the bytes of\n\
         every report they send. It writes nothing to any device.\n\
         Only nodes that declare vendor-defined usages and nothing else are opened.\n\
         Nodes that are also a keyboard, mouse, touchpad or consumer control are never opened.\n\
         Even so, a vendor-only node can carry data from other peripherals (macro or\n\
         analog keyboards, wireless receivers), so avoid typing while it listens and\n\
         read the output before you paste it anywhere public.\n\
         Press the PredatorSense key a few times while it listens.\n\
         Press Enter to start, or Ctrl+C to cancel: "
    )
}

/// `read_line` returns 0 at end of input (Ctrl+D, closed terminal): that is
/// not an answer, only Enter is.
fn consent_given(bytes_read: usize) -> Result<(), String> {
    if bytes_read == 0 {
        Err("no answer (end of input), cancelled; nothing was opened".into())
    } else {
        Ok(())
    }
}

/// Asks for the Enter key. Refuses without a terminal, so a script cannot
/// start the listener without a person seeing the notice.
fn ask_consent(seconds: u64, nodes: usize) -> Result<(), String> {
    if !io::stdin().is_terminal() {
        return Err("needs a terminal on stdin to ask for consent; run it from a shell".into());
    }
    print!("{}", consent_text(seconds, nodes));
    let _ = io::Write::flush(&mut io::stdout());
    let mut line = String::new();
    let read = io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("could not read the answer: {e}"))?;
    consent_given(read)
}

/// poll() reports an error, hang-up or invalid fd with nothing left to read.
fn node_is_gone(revents: i16) -> bool {
    revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 && revents & libc::POLLIN == 0
}

struct Open {
    name: String,
    file: fs::File,
    printed: usize,
    suppressed_noted: bool,
    reports: usize,
}

/// Runs the listener and returns the process exit code.
pub fn run(seconds: u64) -> i32 {
    let listed = list_hidraw();
    let evdev = list_evdev();
    print!("{}", format_inventory(&listed, &evdev));

    let candidates: Vec<&Listed> = listed
        .iter()
        .filter(|n| n.eligibility == Eligibility::Vendor)
        .collect();
    if candidates.is_empty() {
        println!("\nno hidraw node with a vendor usage page: nothing to listen to.");
        return 0;
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        println!(
            "\nreading these nodes needs root. Run it again with:\n  {RUN_AS_ROOT}{}",
            if seconds == DEFAULT_SECONDS {
                String::new()
            } else {
                format!(" {SECONDS_ARGUMENT} {seconds}")
            }
        );
        return 1;
    }
    if let Err(e) = ask_consent(seconds, candidates.len()) {
        eprintln!("predator-sense: {e}");
        return 1;
    }

    let mut open: Vec<Open> = Vec::new();
    for node in &candidates {
        // The name was validated by `list_hidraw`: `hidraw<digits>`. The
        // prompt can wait for a person for any time, and the kernel may reuse
        // the number for another device meanwhile: read the node again and
        // open it only if it is still the one that was approved.
        if !still_the_listed_node(node, &inspect_hidraw(node.name.clone())) {
            println!(
                "{}: changed since it was listed (replaced or no longer vendor-only), not opened.",
                node.name
            );
            continue;
        }
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(Path::new("/dev").join(&node.name))
        {
            Ok(file) => {
                // Checked again after the open, so a swap during it is caught
                // too: nothing was read yet, the file is dropped and closed.
                if !still_the_listed_node(node, &inspect_hidraw(node.name.clone())) {
                    println!("{}: changed while opening, closed unread.", node.name);
                    continue;
                }
                open.push(Open {
                    name: node.name.clone(),
                    file,
                    printed: 0,
                    suppressed_noted: false,
                    reports: 0,
                });
            }
            Err(e) => println!("{}: could not open read-only: {e}", node.name),
        }
    }
    if open.is_empty() {
        println!("no node could be opened.");
        return 1;
    }

    println!(
        "\nlistening for {seconds} s on: {}. Press the PredatorSense key now.\n",
        open.iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut buffer = vec![0u8; READ_BUFFER_LEN];
    loop {
        let now = Instant::now();
        if now >= deadline || open.is_empty() {
            break;
        }
        let wait_ms = (deadline - now).as_millis().min(250) as i32;
        let mut fds: Vec<libc::pollfd> = open
            .iter()
            .map(|o| libc::pollfd {
                fd: o.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: `fds` is a live slice of `fds.len()` pollfd structs.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!(
                "predator-sense: poll failed: {}",
                io::Error::last_os_error()
            );
            return 1;
        }
        let mut gone: Vec<String> = Vec::new();
        for (node, fd) in open.iter_mut().zip(&fds) {
            if node_is_gone(fd.revents) {
                // Unplugged or revoked: poll would return at once forever.
                println!("{}: the node went away, no longer listened to.", node.name);
                gone.push(node.name.clone());
                continue;
            }
            if fd.revents & libc::POLLIN == 0 {
                continue;
            }
            match (&node.file).read(&mut buffer) {
                Ok(0) => {}
                Ok(n) => {
                    node.reports += 1;
                    if node.printed < MAX_REPORTS_PER_NODE {
                        node.printed += 1;
                        println!(
                            "{}",
                            format_report(start.elapsed(), &node.name, &buffer[..n])
                        );
                    } else if !node.suppressed_noted {
                        node.suppressed_noted = true;
                        println!("{}: more than {MAX_REPORTS_PER_NODE} reports, the rest are counted, not shown", node.name);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => println!("{}: read failed: {e}", node.name),
            }
            // Data and a hang-up can arrive together: the data was read above,
            // the next poll reports the hang-up alone and removes the node.
        }
        // A closed fd must not stay in the next poll.
        open.retain_mut(|node| !gone.contains(&node.name));
    }

    println!("\nsummary:");
    for node in &open {
        println!("  {}: {} report(s)", node.name, node.reports);
    }
    if open.iter().all(|o| o.reports == 0) {
        println!(
            "no node reacted. Paste this output in the issue anyway: it rules these nodes out."
        );
    } else {
        println!("paste this whole output in the issue, and say which presses were the PredatorSense key.");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(pages: &[u16], apps: &[(u16, u16)]) -> DescriptorSummary {
        DescriptorSummary {
            usage_pages: pages.to_vec(),
            application_collections: apps.to_vec(),
            collection_pages: apps.iter().map(|&(page, _)| page).collect(),
            ..Default::default()
        }
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_vendor_page_node_is_read() {
        assert_eq!(
            eligibility(&summary(&[0xFF5A], &[(0xFF5A, 1)])),
            Eligibility::Vendor
        );
        assert_eq!(
            eligibility(&summary(&[0xFF00, 0xFF01], &[(0xFF00, 1)])),
            Eligibility::Vendor
        );
    }

    #[test]
    fn the_first_vendor_page_is_ff00_and_the_page_below_is_not() {
        assert_eq!(
            eligibility(&summary(&[0xFEFF], &[(0xFEFF, 1)])),
            Eligibility::RefusedNoVendorPage
        );
        assert_eq!(
            eligibility(&summary(&[0xFF00], &[(0xFF00, 1)])),
            Eligibility::Vendor
        );
    }

    #[test]
    fn a_standard_keyboard_is_never_read() {
        assert_eq!(
            eligibility(&summary(&[0x01, 0x07, 0x08], &[(0x01, 0x06)])),
            Eligibility::RefusedKeyboard
        );
    }

    #[test]
    fn a_vendor_page_does_not_unlock_a_node_that_is_also_a_keyboard() {
        // A composite descriptor: vendor collection and boot keyboard on one node.
        assert_eq!(
            eligibility(&summary(
                &[0xFF05, 0x01, 0x07],
                &[(0xFF05, 1), (0x01, 0x06)]
            )),
            Eligibility::RefusedKeyboard
        );
        // Keyboard collection without the key usage page named separately.
        assert_eq!(
            eligibility(&summary(&[0xFF05, 0x01], &[(0xFF05, 1), (0x01, 0x07)])),
            Eligibility::RefusedKeyboard
        );
        // Key usage page alone, with no keyboard collection.
        assert_eq!(
            eligibility(&summary(&[0xFF05, 0x07], &[(0xFF05, 1)])),
            Eligibility::RefusedKeyboard
        );
    }

    #[test]
    fn mice_and_consumer_nodes_without_a_vendor_page_are_not_read() {
        assert_eq!(
            eligibility(&summary(&[0x01, 0x09], &[(0x01, 0x02)])),
            Eligibility::RefusedNoVendorPage
        );
        assert_eq!(
            eligibility(&summary(&[0x0C], &[(0x0C, 0x01)])),
            Eligibility::RefusedNoVendorPage
        );
        assert_eq!(
            eligibility(&summary(&[], &[])),
            Eligibility::RefusedNoVendorPage
        );
    }

    #[test]
    fn a_node_that_mixes_vendor_and_pointer_or_consumer_collections_is_not_read() {
        // Wireless receiver: mouse, consumer control and vendor collections.
        assert_eq!(
            eligibility(&summary(
                &[0x01, 0x09, 0x0C, 0xFF01],
                &[(0x01, 0x02), (0x0C, 0x01), (0xFF01, 1)]
            )),
            Eligibility::RefusedNoVendorPage
        );
        // Touchpad: digitizer plus a vendor collection.
        assert_eq!(
            eligibility(&summary(
                &[0x01, 0x0D, 0xFF00],
                &[(0x0D, 0x05), (0xFF00, 1)]
            )),
            Eligibility::RefusedNoVendorPage
        );
        // No collection at all: nothing proves it is vendor-only.
        assert_eq!(
            eligibility(&summary(&[0xFF5A], &[])),
            Eligibility::RefusedNoVendorPage
        );
    }

    #[test]
    fn any_standard_page_anywhere_refuses_the_node() {
        // A standard page next to a vendor application collection.
        for page in [0x01u16, 0x0C, 0x09, 0x0D, 0x00, 0xFEFF] {
            assert_eq!(
                eligibility(&summary(&[0xFF00, page], &[(0xFF00, 1)])),
                Eligibility::RefusedNoVendorPage,
                "page {page:#06x}"
            );
        }
        // A standard collection that is not a top-level Application one.
        let mut s = summary(&[0xFF00], &[(0xFF00, 1)]);
        s.collection_pages.push(0x0C);
        assert_eq!(eligibility(&s), Eligibility::RefusedNoVendorPage);
        // Same through the parser: a Physical mouse collection nested in a
        // vendor application collection, and a top-level Physical one.
        let nested: &[u8] = &[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x05, 0x01, 0x09, 0x02, 0xA1, 0x00, 0xC0,
            0xC0,
        ];
        assert_eq!(
            eligibility(&parse_report_descriptor(nested)),
            Eligibility::RefusedNoVendorPage
        );
        let top_physical: &[u8] = &[
            0x05, 0x0C, 0x09, 0x01, 0xA1, 0x00, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01,
            0xC0,
        ];
        assert_eq!(
            eligibility(&parse_report_descriptor(top_physical)),
            Eligibility::RefusedNoVendorPage
        );
    }

    #[test]
    fn a_malformed_descriptor_closes_the_gate() {
        let mut s = summary(&[0xFF5A], &[(0xFF5A, 1)]);
        s.malformed = true;
        assert_eq!(eligibility(&s), Eligibility::RefusedMalformed);
    }

    #[test]
    fn a_real_descriptor_goes_through_the_parser_and_the_gate() {
        // Vendor page 0xFF5A, one input report: readable.
        let vendor: &[u8] = &[
            0x06, 0x5A, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x02, 0x15, 0x00, 0x26,
            0xFF, 0x00, 0x75, 0x08, 0x95, 0x04, 0x81, 0x02, 0xC0,
        ];
        assert_eq!(
            eligibility(&parse_report_descriptor(vendor)),
            Eligibility::Vendor
        );
        // Boot keyboard: Generic Desktop / Keyboard, Keyboard page.
        let keyboard: &[u8] = &[
            0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00,
            0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0xC0,
        ];
        assert_eq!(
            eligibility(&parse_report_descriptor(keyboard)),
            Eligibility::RefusedKeyboard
        );
    }

    #[test]
    fn a_keyboard_page_hidden_in_a_32_bit_usage_range_closes_the_gate() {
        // Vendor application collection whose Usage Minimum / Maximum are
        // 32-bit items naming page 0x07 in their upper half.
        let hostile: &[u8] = &[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x1B, 0x04, 0x00, 0x07, 0x00, 0x2B, 0xE7,
            0x00, 0x07, 0x00, 0x81, 0x02, 0xC0,
        ];
        let parsed = parse_report_descriptor(hostile);
        assert!(parsed.has_usage_page(0x07));
        assert_eq!(eligibility(&parsed), Eligibility::RefusedKeyboard);
        // Only the Maximum carries the page.
        let max_only: &[u8] = &[
            0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x19, 0x04, 0x2B, 0xE7, 0x00, 0x07, 0x00,
            0x81, 0x02, 0xC0,
        ];
        assert_eq!(
            eligibility(&parse_report_descriptor(max_only)),
            Eligibility::RefusedKeyboard
        );
    }

    fn listed(hid_id: Option<&str>, descriptor: Option<&[u8]>, e: Eligibility) -> Listed {
        Listed {
            hid_id: hid_id.map(str::to_string),
            descriptor: descriptor.map(<[u8]>::to_vec),
            name: "hidraw4".into(),
            vid_pid: String::new(),
            hid_name: String::new(),
            pages: String::new(),
            eligibility: e,
        }
    }

    #[test]
    fn a_node_replaced_before_the_open_is_not_opened() {
        let id = "0003:00001025:0000174B";
        let d: &[u8] = &[0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0];
        let approved = listed(Some(id), Some(d), Eligibility::Vendor);
        // Same node.
        assert!(still_the_listed_node(
            &approved,
            &listed(Some(id), Some(d), Eligibility::Vendor)
        ));
        // Another device took the number: other HID_ID.
        assert!(!still_the_listed_node(
            &approved,
            &listed(Some("0003:000004F2:00000117"), Some(d), Eligibility::Vendor)
        ));
        // Same id, other descriptor.
        let other: &[u8] = &[0x06, 0x01, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0];
        assert!(!still_the_listed_node(
            &approved,
            &listed(Some(id), Some(other), Eligibility::Vendor)
        ));
        // No longer eligible, vanished (unreadable) or never readable.
        assert!(!still_the_listed_node(
            &approved,
            &listed(Some(id), Some(d), Eligibility::RefusedKeyboard)
        ));
        assert!(!still_the_listed_node(
            &approved,
            &listed(None, None, Eligibility::RefusedMalformed)
        ));
        let unreadable = listed(None, None, Eligibility::Vendor);
        assert!(!still_the_listed_node(&unreadable, &unreadable));
    }

    #[test]
    fn end_of_input_is_not_consent() {
        assert!(consent_given(0).is_err());
        assert!(consent_given(1).is_ok());
    }

    #[test]
    fn control_characters_from_a_device_are_dropped() {
        assert_eq!(printable("Evil\x1b[2J\rKeyboard\x07\n"), "Evil[2JKeyboard");
        assert_eq!(printable("Acer ACPI0C50"), "Acer ACPI0C50");
    }

    #[test]
    fn a_vanished_node_is_dropped_but_pending_data_is_read_first() {
        assert!(node_is_gone(libc::POLLERR));
        assert!(node_is_gone(libc::POLLHUP));
        assert!(node_is_gone(libc::POLLNVAL));
        assert!(node_is_gone(libc::POLLERR | libc::POLLHUP));
        assert!(!node_is_gone(libc::POLLIN));
        assert!(!node_is_gone(libc::POLLIN | libc::POLLHUP));
        assert!(!node_is_gone(0));
    }

    #[test]
    fn seconds_default_and_bounds() {
        assert_eq!(parse_seconds(&[]), Ok(15));
        assert_eq!(parse_seconds(&args(&["--seconds", "1"])), Ok(1));
        assert_eq!(parse_seconds(&args(&["--seconds", "60"])), Ok(60));
        assert!(parse_seconds(&args(&["--seconds", "0"])).is_err());
        assert!(parse_seconds(&args(&["--seconds", "61"])).is_err());
        assert!(parse_seconds(&args(&["--seconds", "-3"])).is_err());
        assert!(parse_seconds(&args(&["--seconds", "x"])).is_err());
        assert!(parse_seconds(&args(&["--seconds"])).is_err());
        assert!(parse_seconds(&args(&["--probe"])).is_err());
        assert!(parse_seconds(&args(&["--seconds", "5", "extra"])).is_err());
    }

    #[test]
    fn vid_pid_comes_from_the_kernel_hid_id() {
        assert_eq!(
            vid_pid_from_hid_id("0003:000004F2:00000117").as_deref(),
            Some("04F2:0117")
        );
        assert_eq!(
            vid_pid_from_hid_id("0018:00001025:0000174B").as_deref(),
            Some("1025:174B")
        );
        assert_eq!(vid_pid_from_hid_id("garbage"), None);
        assert_eq!(vid_pid_from_hid_id("0003:zz:00000117"), None);
        assert_eq!(vid_pid_from_hid_id("0003:00010000:00000117"), None);
        assert_eq!(vid_pid_from_hid_id("0003:000004F2:00000117:1"), None);
    }

    #[test]
    fn a_report_line_has_time_node_length_and_hex() {
        let line = format_report(Duration::from_millis(3412), "hidraw3", &[0x05, 0x01, 0xAB]);
        assert_eq!(line, "[ 3.412s] hidraw3 len=3: 05 01 ab");
    }

    #[test]
    fn a_long_report_is_cut_at_64_bytes_and_says_so() {
        let bytes = vec![0xEE; 70];
        let line = format_report(Duration::from_secs(0), "hidraw0", &bytes);
        assert!(line.contains("len=70:"));
        assert!(line.ends_with("(+6 bytes not shown)"));
        assert_eq!(line.matches("ee").count(), 64);
    }

    #[test]
    fn the_consent_text_says_read_only_and_no_keyboard() {
        let text = consent_text(15, 2);
        assert!(text.contains("read-only"));
        assert!(text.contains("never opened"));
        assert!(text.contains("read the output before you paste"));
        assert!(!text.contains("not recorded"));
        assert!(text.contains("2 hidraw node(s)"));
        assert!(text.contains("15 s"));
    }

    #[test]
    fn the_inventory_marks_what_is_opened_and_what_is_not() {
        let listed = vec![
            Listed {
                hid_id: None,
                descriptor: None,
                name: "hidraw1".into(),
                vid_pid: "1025:174B".into(),
                hid_name: "ACPI0C50".into(),
                pages: "0xFF05".into(),
                eligibility: Eligibility::Vendor,
            },
            Listed {
                hid_id: None,
                descriptor: None,
                name: "hidraw2".into(),
                vid_pid: "04F2:0117".into(),
                hid_name: "Chicony".into(),
                pages: "0x0001, 0x0007".into(),
                eligibility: Eligibility::RefusedKeyboard,
            },
        ];
        let text = format_inventory(&listed, &["event3  0001:0001  AT keyboard".into()]);
        assert!(text.contains("hidraw1  1025:174B"));
        assert!(text.contains("will be read"));
        assert!(text.contains("never opened (also a keyboard or keypad)"));
        assert!(text.contains("never opened"));
        assert!(text.contains("event3"));
    }
}

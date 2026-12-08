use crate::constants::hardware::{
    self, EcRegister, FanPreset, BATTERY_LIMIT_DISABLED, BATTERY_LIMIT_DISABLED_PERCENT,
    BATTERY_LIMIT_ENABLED, BATTERY_LIMIT_ENABLED_PERCENT,
};
use crate::constants::{command as external, path};
use crate::process::command_exists;
use crate::AppResult;
use predator_sense_hidraw::HidrawDevice;
use predator_sense_protocol::backlight;
use predator_sense_protocol::base64_lite;
use predator_sense_protocol::grub_splash;
use predator_sense_protocol::battery;
use predator_sense_protocol::coolboost;
use predator_sense_protocol::cover_logo;
use predator_sense_protocol::dmi;
use predator_sense_protocol::helper::{
    Action as HelperAction, CpuGovernor, EnergyPreference, Switch, OPTIONAL_VALUE_SKIP,
};
use predator_sense_protocol::internal;
use predator_sense_protocol::keyboard;
use predator_sense_protocol::process as bounded;
use predator_sense_protocol::temp_limit::{self, Bound, Capability};
use predator_sense_protocol::thermal_profile;
use serde::Deserialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

const CPUFREQ_RELATIVE_DIR: &str = "devices/system/cpu/cpufreq";
const SCALING_DRIVER: &str = "scaling_driver";
const SCALING_GOVERNOR: &str = "scaling_governor";
const AVAILABLE_GOVERNORS: &str = "scaling_available_governors";
const ENERGY_PREFERENCE: &str = "energy_performance_preference";
const AVAILABLE_ENERGY_PREFERENCES: &str = "energy_performance_available_preferences";
const INTEL_PSTATE_STATUS: &str = "devices/system/cpu/intel_pstate/status";
const INTEL_PSTATE_NO_TURBO: &str = "devices/system/cpu/intel_pstate/no_turbo";
const INTEL_PSTATE_MIN_PERF: &str = "devices/system/cpu/intel_pstate/min_perf_pct";
const CPU_PROFILE_LOCK: &str = "/run/lock/predator-sense-cpu-profile.lock";
const CPU_PROFILE_FIXTURE_LOCK: &str = "predator-sense-cpu-profile.lock";
const CPU_PROFILE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const CPU_PROFILE_LOCK_RETRY: Duration = Duration::from_millis(50);
// charge_control_end_threshold has no fixed path: the battery is BAT1 on some
// models and BAT0 on others, so it is discovered at runtime (battery_threshold
// below) instead of being a constant. These two do have fixed paths. All three
// come from the shared protocol crate so the GUI resolves them identically.
const BATTERY_CALIBRATION: &str = battery::WMI_CALIBRATION_MODE;
const BACKLIGHT_TIMEOUT: &str = "devices/platform/acer-wmi/backlight_timeout";
/// UNCONFIRMED on real hardware - see the doc comment on
/// `HelperAction::DiscreteGpuMode` and `discrete_gpu_mode` in facer.c.
const DISCRETE_GPU_MODE: &str = "devices/platform/acer-wmi/discrete_gpu_mode";
/// The flag facer flips on each press of the physical Predator/Turbo key - see
/// `HelperAction::TurboStateOff`/`TurboStateOn` and `turbo_state_store` in
/// facer.c.
const TURBO_STATE: &str = "devices/platform/acer-wmi/turbo_state";
// Root-only by kernel design (0400) unlike product_name/board_name (0444),
// hence a dedicated privileged read instead of the unprivileged sysfs path
// most other settings-page fields use.
const DMI_SERIAL: &str = "class/dmi/id/product_serial";

// Chicony USB-HID gaming keyboard, found on the Helios 300/PH317-56
// generation (a different chip/protocol from both the WMI path in facer.c
// and the 2024+ Sunrex/Darfon USB HID backend in the GUI's magic_rgb.rs).
// Protocol confirmed by community reverse engineering (github.com/NT411/
// Acer-Predator-Fan-RGB-Controller-Linux, MIT-equivalent, no license
// restriction on reimplementing the wire format it documents), verified
// against real PH317-56 hardware, where it went over a USB control transfer
// (rusb) rather than a hidraw feature report, and that older 7-colour family
// (`chicony-rgb`) still does.
//
// The 24-bit command family (PH16-71) is the GUI's own over the keyboard's
// hidraw node when the user can open it (`chicony_hid.rs`); these actions are
// its fallback. They go over the same node, which root opens whatever the
// udev rule says, and over rusb only when the node cannot be found
// (`chicony_24bit`). The reports are built in
// `predator_sense_protocol::keyboard` and the node is found and written by
// the `predator_sense_hidraw` crate, so both processes send the same bytes
// the same way.
const CHICONY_VENDOR_ID: u16 = 0x04F2;
const CHICONY_PRODUCT_ID: u16 = 0x0117;
const CHICONY_INTERFACE: u8 = 3;
const CHICONY_ENDPOINT: u8 = 0x04;
const CHICONY_TERMINATOR: u8 = 0xBE;
/// bmRequestType: host-to-device, class, interface recipient.
const CHICONY_REQUEST_TYPE: u8 = 0x21;
/// bRequest: HID SET_REPORT.
const CHICONY_SET_REPORT: u8 = 0x09;
/// bRequest: HID GET_REPORT (read with bmRequestType 0xA1).
const CHICONY_GET_REPORT: u8 = 0x01;
/// wValue: report type 3 (Feature) in the high byte, report ID 0 in the low
/// byte - this device does not use numbered reports.
const CHICONY_REPORT_VALUE: u16 = 0x0300;

fn chicony_rgb_apply(effect: u8, brightness: u8, color: u8, speed: u8) -> AppResult {
    chicony_send(&[
        0x08,
        0x00,
        effect,
        speed,
        brightness,
        color,
        0x00,
        CHICONY_TERMINATOR,
    ])
}

/// Effect opcode for a solid colour.
const CHICONY_EFFECT_STATIC: u8 = 0x01;

/// Solid 24-bit colour on the whole keyboard.
///
/// The `0x08` effect packet can only name a colour by index into a fixed
/// 7-entry palette - a limit of that command, not of the hardware. A `0x14`
/// packet stages a real RGB triple, but on its own it changes nothing: the
/// controller needs a preamble first and an effect packet afterwards to apply
/// what was staged, all three in one command (over USB, one claimed
/// session: separate claim/release cycles do not take effect). Confirmed on
/// real hardware (PH16-71): colours outside the 7-entry palette render
/// correctly.
/// Wire format cross-checked against CPT-Dawn/Arch-Sense and
/// Order52/ph16-71-rgb, which target this exact keyboard.
fn chicony_color_apply(red: u8, green: u8, blue: u8, brightness: u8) -> AppResult {
    chicony_effect_apply(
        CHICONY_EFFECT_STATIC,
        0,
        brightness,
        red,
        green,
        blue,
        1,
    )
}

fn chicony_effect_apply(
    opcode: u8,
    speed: u8,
    brightness: u8,
    red: u8,
    green: u8,
    blue: u8,
    direction: u8,
) -> AppResult {
    chicony_send_24bit(&keyboard::effect_packets(
        opcode, speed, brightness, red, green, blue, direction,
    ))
}

/// A `chicony-effect` opcode: a byte, and one the controller is known to
/// take (`keyboard::EFFECT_OPCODES`). Anything else would reach its firmware
/// as root as an untested command.
fn parse_effect_opcode(value: &str) -> AppResult<u8> {
    let opcode = parse_u16("opcode", value, 0, 255)? as u8;
    if keyboard::is_effect_opcode(opcode) {
        Ok(opcode)
    } else {
        Err(fail(format!(
            "opcode: {opcode:#04x} is not a keyboard effect"
        )))
    }
}

/// What `chicony-effect-read` prints for `reply`: the protocol's line
/// (`EffectReading::to_line`), which `EffectReading::parse` reads back.
fn effect_read_line(reply: &[u8; 8]) -> String {
    keyboard::EffectReading::from_reply(reply).to_line()
}

/// Writes one mode-key cycle to facer. `skip` leaves the list untouched; an
/// empty value clears it, which returns the key to the driver's built-in
/// ladder. Values are validated as plain u8s here so a malformed config can
/// never push junk at a kernel interface.
fn write_mode_cycle(sysfs: &Path, attribute: &str, value: &str) -> AppResult {
    if value == "skip" {
        return Ok(());
    }
    let mut indices = Vec::new();
    for field in value.split(',').filter(|field| !field.trim().is_empty()) {
        let index: u8 = field
            .trim()
            .parse()
            .map_err(|_| fail(format!("mode-cycle: '{field}' is not a profile index")))?;
        indices.push(index.to_string());
    }
    let path = sysfs.join("devices/platform/acer-wmi").join(attribute);
    fs::write(&path, format!("{}\n", indices.join(",")))
        .map_err(|error| fail(format!("mode-cycle: writing {}: {error}", path.display())))
}

/// One packet of the older 7-colour family, over USB.
fn chicony_send(payload: &[u8; 8]) -> AppResult {
    chicony_session(|handle| chicony_set_reports(handle, &[*payload]))
}

/// Every packet in one claimed session: this controller expects a preamble and
/// an apply packet around a colour packet, and splitting them across separate
/// claim/release cycles does not take effect.
fn chicony_set_reports(
    handle: &rusb::DeviceHandle<rusb::GlobalContext>,
    packets: &[[u8; 8]],
) -> rusb::Result<()> {
    for packet in packets {
        chicony_set_report(handle, packet)?;
    }
    Ok(())
}

/// The keyboard's lighting interface node, if it can be found. Tests never
/// find the real one: the machine running them may well have this keyboard.
fn keyboard_node() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    predator_sense_hidraw::find()
}

/// `transfer` on the node at `path`, from `keyboard_node`, opened for it
/// (checked against sysfs after the open, `HidrawDevice::open_found`) and
/// closed after.
fn on_keyboard_node<T>(
    path: &Path,
    transfer: impl FnOnce(&mut HidrawDevice) -> io::Result<T>,
) -> AppResult<T> {
    let class = Path::new(predator_sense_hidraw::SYSFS_CLASS);
    let mut device = HidrawDevice::open_found(path, class).map_err(|error| {
        fail(format!(
            "cannot open the keyboard's hidraw node {}: {error}",
            path.display()
        ))
    })?;
    transfer(&mut device)
        .map_err(|error| fail(format!("keyboard (hidraw {}): {error}", path.display())))
}

/// Refuses a 24-bit command on a chassis not in
/// `dmi::CHICONY_24BIT_MODELS` (`product` is its DMI name), as the GUI does:
/// the Helios 300 generation's keyboard shares the USB id and speaks the
/// older family.
fn require_24bit_keyboard(product: &str) -> AppResult {
    if dmi::matches_model(product, dmi::CHICONY_24BIT_MODELS) {
        Ok(())
    } else {
        Err(fail(format!(
            "the 24-bit keyboard commands are only for {:?}; this is '{product}'",
            dmi::CHICONY_24BIT_MODELS
        )))
    }
}

/// Picks where CoolBoost lives on this machine (`product` is its DMI name),
/// with the same rule as the GUI (`coolboost::backend`). The facer
/// `coolboost` attribute wins when it exists: it wraps the WMI call the
/// Windows app uses and facer creates it only where the firmware answers.
/// Without it, the raw EC write at offset 0x10 is allowed only on
/// `dmi::COOLBOOST_EC_MODELS`; on another EC generation it rewrites a byte of
/// unknown meaning (issue #103), and the read is refused too, since a value
/// from that byte says nothing about CoolBoost. The write goes through
/// pkexec, which clears the environment, and `dmi::product_name` ignores
/// `PREDATOR_SENSE_FORCE_MODEL` as root anyway, so the override cannot widen
/// it.
fn coolboost_backend(sysfs: &Path, product: &str) -> AppResult<coolboost::Backend> {
    coolboost::backend(sysfs.join(coolboost::SYSFS_ATTR).exists(), product).ok_or_else(|| {
        fail(format!(
            "CoolBoost has no WMI attribute here and its EC byte is only confirmed on {:?}; this is '{product}'",
            dmi::COOLBOOST_EC_MODELS
        ))
    })
}

/// One command of the 24-bit family, only on a chassis with that keyboard
/// ([`require_24bit_keyboard`] on DMI; pkexec clears the environment, so
/// `PREDATOR_SENSE_FORCE_MODEL` does not reach a root helper, and a GUI
/// forced onto another model gets only its own hidraw route).
/// `over_node` on the lighting interface's
/// hidraw node, as the GUI sends it, which leaves usbhid bound and so leaves
/// any node the GUI holds working. `over_usb` in one claimed USB session
/// ([`chicony_session`], which detaches usbhid from the interface for its
/// length) only when that node cannot be found. A node that is there but
/// fails is that failure, never a reason to detach usbhid from under it.
fn chicony_24bit<T>(
    over_node: impl FnOnce(&mut HidrawDevice) -> io::Result<T>,
    over_usb: impl FnOnce(&rusb::DeviceHandle<rusb::GlobalContext>) -> rusb::Result<T>,
) -> AppResult<T> {
    require_24bit_keyboard(dmi::product_name())?;
    match keyboard_node() {
        Some(path) => on_keyboard_node(&path, over_node),
        None => chicony_session(over_usb),
    }
}

/// `packets` of the 24-bit family in order, as one command ([`chicony_24bit`]).
fn chicony_send_24bit(packets: &[[u8; 8]]) -> AppResult {
    chicony_24bit(
        |device| {
            packets
                .iter()
                .try_for_each(|packet| device.send_feature(packet))
        },
        |handle| chicony_set_reports(handle, packets),
    )
}

fn chicony_set_report(
    handle: &rusb::DeviceHandle<rusb::GlobalContext>,
    packet: &[u8; 8],
) -> rusb::Result<usize> {
    handle.write_control(
        CHICONY_REQUEST_TYPE,
        CHICONY_SET_REPORT,
        CHICONY_REPORT_VALUE,
        CHICONY_INTERFACE as u16,
        packet,
        Duration::from_millis(1000),
    )
}

/// Sends `packet`, a query from `keyboard::query_packet`, and returns the
/// 8-byte reply once `keyboard::check_reply` accepts it: a full report whose
/// byte 0 echoes the query. The reply checksum is not validated. One command
/// of the 24-bit family ([`chicony_24bit`]).
fn chicony_query(packet: [u8; 8]) -> AppResult<[u8; 8]> {
    chicony_24bit(
        |device| {
            device.send_feature(&packet)?;
            // A short reply is already an error here.
            Ok((device.get_feature()?, keyboard::FEATURE_LEN))
        },
        |handle| {
            chicony_set_report(handle, &packet)?;
            let mut reply = [0u8; 8];
            let read = handle.read_control(
                CHICONY_REQUEST_TYPE | 0x80,
                CHICONY_GET_REPORT,
                CHICONY_REPORT_VALUE,
                CHICONY_INTERFACE as u16,
                &mut reply,
                Duration::from_millis(1000),
            )?;
            Ok((reply, read))
        },
    )
    .and_then(|(reply, read)| {
        keyboard::check_reply(packet[0], &reply, read)
            .map(|()| reply)
            .map_err(fail)
    })
}

/// Finds the keyboard, detaches the kernel driver, claims interface 3, runs
/// `body`, then releases and reattaches on every exit path.
fn chicony_session<T>(
    body: impl FnOnce(&rusb::DeviceHandle<rusb::GlobalContext>) -> rusb::Result<T>,
) -> AppResult<T> {
    // The machine running the tests may well have this keyboard.
    if cfg!(test) {
        return Err(fail("tests never reach the keyboard over USB"));
    }
    let devices =
        rusb::devices().map_err(|error| fail(format!("cannot list USB devices: {error}")))?;
    for device in devices.iter() {
        let Ok(descriptor) = device.device_descriptor() else {
            continue;
        };
        if descriptor.vendor_id() != CHICONY_VENDOR_ID
            || descriptor.product_id() != CHICONY_PRODUCT_ID
        {
            continue;
        }
        let handle = device
            .open()
            .map_err(|error| fail(format!("cannot open Chicony keyboard: {error}")))?;
        let had_kernel_driver = handle
            .kernel_driver_active(CHICONY_INTERFACE)
            .unwrap_or(false);
        if had_kernel_driver {
            handle
                .detach_kernel_driver(CHICONY_INTERFACE)
                .map_err(|error| fail(format!("cannot detach kernel driver: {error}")))?;
        }
        if let Err(error) = handle.claim_interface(CHICONY_INTERFACE) {
            if had_kernel_driver {
                let _ = handle.attach_kernel_driver(CHICONY_INTERFACE);
            }
            return Err(fail(format!("cannot claim USB interface: {error}")));
        }
        let _ = handle.clear_halt(CHICONY_ENDPOINT);
        let result = body(&handle);
        let _ = handle.release_interface(CHICONY_INTERFACE);
        if had_kernel_driver {
            let _ = handle.attach_kernel_driver(CHICONY_INTERFACE);
        }
        return result.map_err(|error| fail(format!("USB control transfer failed: {error}")));
    }
    Err(fail(format!(
        "Chicony RGB keyboard ({CHICONY_VENDOR_ID:04x}:{CHICONY_PRODUCT_ID:04x}) not found"
    )))
}
const HWMON_CLASS: &str = "class/hwmon";
const USER_CONFIG: &str = ".config/predator-sense/config.json";
const ACER_HWMON_NAME: &str = "acer";

#[derive(Debug, Default, Deserialize)]
struct PersistedBatteryConfig {
    #[serde(default)]
    battery_limiter: bool,
    #[serde(default)]
    battery_health_mode: bool,
}

#[derive(Debug, Clone)]
struct BatteryReapplySetting {
    enabled: bool,
    label: &'static str,
    value: &'static str,
    /// `None` when this machine does not expose the attribute at all.
    attribute: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PwmAttribute {
    Cpu,
    Gpu,
    CpuEnable,
    GpuEnable,
}

impl PwmAttribute {
    const fn file_name(self) -> &'static str {
        match self {
            Self::Cpu => "pwm1",
            Self::Gpu => "pwm2",
            Self::CpuEnable => "pwm1_enable",
            Self::GpuEnable => "pwm2_enable",
        }
    }

    const fn range(self) -> (u16, u16) {
        match self {
            Self::Cpu | Self::Gpu => (hardware::PWM_MIN, hardware::PWM_MAX),
            Self::CpuEnable | Self::GpuEnable => {
                (hardware::PWM_ENABLE_MIN, hardware::PWM_ENABLE_MAX)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuProfileRequest {
    governor: CpuGovernor,
    epp: Option<EnergyPreference>,
    no_turbo: Option<bool>,
    min_perf_pct: Option<u16>,
}

impl CpuProfileRequest {
    fn parse(arguments: &[String]) -> AppResult<Self> {
        let [governor, epp, no_turbo, min_perf_pct] = arguments else {
            return Err(fail(format!(
                "usage: {}",
                HelperAction::ApplyCpuProfile.usage()
            )));
        };
        let governor = CpuGovernor::parse(governor)
            .ok_or_else(|| fail(format!("invalid CPU governor '{governor}'")))?;
        let epp = if epp == OPTIONAL_VALUE_SKIP {
            None
        } else {
            Some(EnergyPreference::parse(epp).ok_or_else(|| fail(format!("invalid EPP '{epp}'")))?)
        };
        let no_turbo = if no_turbo == OPTIONAL_VALUE_SKIP {
            None
        } else {
            Some(
                Switch::parse(no_turbo)
                    .map(|value| value == Switch::Enabled)
                    .ok_or_else(|| fail(format!("invalid no_turbo value '{no_turbo}'")))?,
            )
        };
        let min_perf_pct = if min_perf_pct == OPTIONAL_VALUE_SKIP {
            None
        } else {
            Some(parse_u16(
                "min_perf_pct",
                min_perf_pct,
                hardware::CPU_PERCENT_MIN,
                hardware::CPU_PERCENT_MAX,
            )?)
        };
        Ok(Self {
            governor,
            epp,
            no_turbo,
            min_perf_pct,
        })
    }
}

#[derive(Debug)]
struct CpuProfileContext {
    policies: Vec<PathBuf>,
    intel_pstate_hwp_active: bool,
    no_turbo_path: PathBuf,
    min_perf_path: PathBuf,
}

#[derive(Debug)]
struct PolicySnapshot {
    path: PathBuf,
    governor: String,
    epp: Option<String>,
}

#[derive(Debug)]
struct CpuProfileSnapshot {
    policies: Vec<PolicySnapshot>,
    no_turbo: Option<String>,
    min_perf_pct: Option<String>,
}

#[derive(Debug)]
struct CpuWrite {
    label: &'static str,
    value: String,
    path: PathBuf,
}

struct CpuProfileLock {
    _file: File,
}

pub(crate) fn run(args: &[String]) -> AppResult {
    let root = test_root().unwrap_or_else(|| PathBuf::from(path::REAL_SYSFS));
    let ec = Path::new(path::EC_DEVICE);
    if is_daemon(args) {
        hand_back_on_exit_signals();
        let stdin = io::stdin();
        let stdout = io::stdout();
        return run_daemon(&root, ec, stdin.lock(), stdout.lock());
    }
    // One-shot mode leaves the keyboard timer wherever its action put it. A
    // lone `chicony-auto-off 0` here is deliberate (trying the keyboard by
    // hand), and there is no session for it to outlive.
    run_with_paths(args, &root, ec)
}

/// Whether `args` start a daemon session. Anything else is one action, run
/// once (one-shot mode), which never hands the keyboard timer back.
fn is_daemon(args: &[String]) -> bool {
    args.first().map(String::as_str) == Some(internal::HELPER_DAEMON_ARGUMENT)
}

/// A `chicony-auto-off` command: `30 01 ST`, the keyboard's own 30 s idle
/// timer on or off, as one 24-bit command ([`chicony_send_24bit`]).
fn set_keyboard_timer(on: bool) -> AppResult {
    chicony_send_24bit(&[keyboard::auto_off_packet(on)])
}

/// The exit hand-back: `30 01 01`, the timer on, over the keyboard's hidraw
/// node only. No USB session at exit: it would detach usbhid from the
/// interface. When the node cannot be found this fails, and the timer stays
/// where it is. One feature report, which the kernel bounds at 5 s
/// (`USB_CTRL_SET_TIMEOUT`) against a keyboard that does not answer. The
/// process is on its way out and has nobody left to retry for.
fn hand_back_keyboard_timer() -> AppResult {
    let path = keyboard_node()
        .ok_or_else(|| fail("the keyboard's hidraw node (04f2:0117, 06 02 ff) was not found"))?;
    on_keyboard_node(&path, |device| {
        device.send_feature(&keyboard::auto_off_packet(true))
    })
}

fn parse_keyboard_timer(value: &str) -> AppResult<bool> {
    match value.trim() {
        "0" => Ok(false),
        "1" => Ok(true),
        other => Err(fail(format!(
            "chicony-auto-off: invalid value '{other}' (must be 0 or 1)"
        ))),
    }
}

/// The timer state a well-formed `chicony-auto-off 0|1` asks for. Anything
/// else, a malformed one included, is `None`.
fn keyboard_timer_request(args: &[String]) -> Option<bool> {
    match args {
        [action, value] if HelperAction::parse(action) == Some(HelperAction::ChiconyAutoOff) => {
            parse_keyboard_timer(value).ok()
        }
        _ => None,
    }
}

/// Whether this helper process holds the keyboard's own idle timer off.
///
/// The GUI switches that timer off while it runs and back on at exit, over
/// the keyboard's hidraw node when the user can open it, and through this
/// helper otherwise. On that second route, at logout, the session stops the
/// GUI and this helper at the same moment, so the GUI's last write never
/// lands and the keyboard stays lit at the login screen (measured
/// 2026-10-17). So the process that switched it off switches it back on: a
/// daemon whose last successful write was an off hands the timer back on its
/// way out, however it ends ([`hands_back`]).
struct KeyboardTimerHold(AtomicBool);

impl KeyboardTimerHold {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// One `chicony-auto-off` write and whether it landed. One that failed
    /// changes nothing: the keyboard is still where the last write that
    /// landed left it.
    fn record(&self, on: bool, landed: bool) {
        if landed {
            self.0.store(!on, Ordering::SeqCst);
        }
    }

    /// Whether an exit has to switch the timer back on. True at most once
    /// per hold, so two exit paths meeting never send it twice.
    fn take_hand_back(&self) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

/// How a daemon session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// Its caller is gone: the input ended, or a reply found nobody reading.
    /// The GUI has exited, or crashed.
    CallerGone,
    /// SIGTERM, SIGHUP or SIGINT. The GUI may well be running on: an upgrade
    /// stops this helper with SIGTERM and leaves the GUI alone.
    Signal,
}

/// Whether a daemon session ending by `exit` switches the keyboard's idle
/// timer back on. `held`: this session switched the timer off itself
/// ([`KeyboardTimerHold`]). `keyboard_24bit`: this machine is a chassis with
/// the 24-bit keyboard (`dmi::CHICONY_24BIT_MODELS`). `privileged`: this
/// process runs as euid 0. The session the GUI starts through pkexec does;
/// its read session runs as the user, and so never hands back unasked,
/// unless the GUI itself runs as root, when that read session is euid 0 too
/// and counts, which is right for a root GUI that has gone. So nothing that
/// starts a read session, the GUI's tests included, may run as root on a
/// machine with this helper installed.
///
/// - Caller gone: a privileged session on the 24-bit keyboard hands it back
///   whoever switched it off. The GUI holds it off over the hidraw node
///   without this helper, and hands it back itself at exit; when the GUI
///   crashes or is killed, this is what does it. Anywhere else, only a timer
///   this session switched off.
/// - Signal: only a timer this session switched off. The GUI that holds it
///   over the node hands it back itself, and may be running on with it off,
///   which must not be undone.
///
/// One-shot mode is no session and never asks ([`is_daemon`]).
fn hands_back(exit: Exit, privileged: bool, keyboard_24bit: bool, held: bool) -> bool {
    match exit {
        Exit::CallerGone => held || (privileged && keyboard_24bit),
        Exit::Signal => held,
    }
}

/// This machine's keyboard as a daemon session sees it, and the two writes
/// it makes to its idle timer. Passed in, so tests drive a session without
/// the keyboard.
#[derive(Clone, Copy)]
struct SessionKeyboard<'a> {
    /// See [`hands_back`].
    privileged: bool,
    /// See [`hands_back`].
    is_24bit: bool,
    /// A `chicony-auto-off` command.
    set_timer: &'a dyn Fn(bool) -> AppResult,
    /// The exit hand-back, the timer on.
    hand_back: &'a dyn Fn() -> AppResult,
}

impl SessionKeyboard<'static> {
    /// This process and this machine, with the real writes. The model is
    /// DMI's alone: pkexec clears the environment, so
    /// `PREDATOR_SENSE_FORCE_MODEL` never reaches the root helper, and on a
    /// chassis the GUI was forced onto, the GUI going away does not hand the
    /// timer back.
    fn system() -> Self {
        Self {
            // SAFETY: geteuid has no preconditions.
            privileged: unsafe { libc::geteuid() } == 0,
            is_24bit: dmi::product_matches(dmi::CHICONY_24BIT_MODELS),
            set_timer: &set_keyboard_timer,
            hand_back: &hand_back_keyboard_timer,
        }
    }
}

/// What a daemon session shares with the thread that waits for exit signals.
struct DaemonShared {
    /// Held for the whole of each command, its update of `timer` included.
    /// A hand-back takes it first, so, unless a signal's wait for it runs
    /// out ([`Self::hand_back_after_signal`]), a hand-back never lands
    /// between the reports of a command in flight, never finds the node gone
    /// under a command that detached usbhid for a USB session, and the
    /// process never exits between a write landing and its being recorded,
    /// or halfway through a session that detached the kernel driver.
    dispatch: Mutex<()>,
    timer: KeyboardTimerHold,
}

/// The real daemon's. Tests make their own.
static DAEMON: DaemonShared = DaemonShared::new();

impl DaemonShared {
    const fn new() -> Self {
        Self {
            dispatch: Mutex::new(()),
            timer: KeyboardTimerHold::new(),
        }
    }

    /// Switches the keyboard timer back on if [`hands_back`] says so for
    /// `exit`. One attempt (`keyboard.hand_back`).
    ///
    /// At most one exit path sends it. The end of input takes the hold and
    /// sends under the dispatch lock, and a signal's hand-back keeps that
    /// lock until the process exits ([`Self::hand_back_after_signal`]). So
    /// a signal that comes after the end of input finds the hold taken,
    /// whether it got the lock or its wait for it ran out, and one that comes
    /// first leaves the end of input waiting for the lock until the process
    /// has gone.
    fn hand_back(&self, exit: Exit, keyboard: SessionKeyboard) {
        let held = self.timer.take_hand_back();
        if !hands_back(exit, keyboard.privileged, keyboard.is_24bit, held) {
            return;
        }
        if let Err(error) = (keyboard.hand_back)() {
            let _ = writeln!(
                io::stderr(),
                "daemon: keyboard idle timer not handed back: {error}"
            );
        }
    }

    /// [`Self::hand_back`] for an exit signal: behind the command in flight
    /// if that finishes within `wait`, and without it otherwise rather than
    /// outwait a stuck write. Returns the dispatch lock when it got it, for
    /// the caller to keep until the process is gone, so no command starts
    /// after the hand-back.
    #[must_use = "hold the dispatch lock until the process exits"]
    fn hand_back_after_signal(
        &self,
        keyboard: SessionKeyboard,
        wait: Duration,
    ) -> Option<MutexGuard<'_, ()>> {
        let in_flight = lock_within(&self.dispatch, wait);
        self.hand_back(Exit::Signal, keyboard);
        in_flight
    }
}

/// SIGTERM is what the session sends at logout, SIGHUP a closed terminal,
/// SIGINT Ctrl+C on a daemon run by hand.
const EXIT_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];
/// How long a signal's hand-back waits for the command in flight. A healthy
/// keyboard finishes any command in milliseconds, so this leaves room to
/// spare without outwaiting a stuck one: against a keyboard that does not
/// answer, an effect can take up to 15 s over the hidraw node (three feature
/// reports, each bounded by the kernel's 5 s) and about 8 s over USB (three
/// 1000 ms transfers plus the kernel's 5 s for the clear-halt), and this
/// gives up first. The installer waits longer than this for the helper to
/// exit (`timing::PROCESS_STOP_WAIT_SECS`).
pub(crate) const IN_FLIGHT_WAIT: Duration = Duration::from_secs(3);
const IN_FLIGHT_POLL: Duration = Duration::from_millis(10);

/// Locks `mutex` if it comes free within `limit`. Polls, because std's
/// `Mutex` has no timed lock, and this runs once, at exit.
fn lock_within<T>(mutex: &Mutex<T>, limit: Duration) -> Option<MutexGuard<'_, T>> {
    let deadline = Instant::now() + limit;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(IN_FLIGHT_POLL)
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// Write end of the pipe [`report_exit_signal`] writes to, -1 until set up.
static EXIT_SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

/// The exit signals' handler. It does only what a handler may: one write(2)
/// of the signal number to a non-blocking pipe, with errno put back.
extern "C" fn report_exit_signal(signal: libc::c_int) {
    // SAFETY: write(2) and errno are async-signal-safe. The buffer is a live
    // local, and the descriptor is either -1, where write fails harmlessly,
    // or the pipe's write end, which is never closed.
    unsafe {
        let errno = libc::__errno_location();
        let saved = *errno;
        let byte = signal as u8;
        libc::write(
            EXIT_SIGNAL_PIPE.load(Ordering::Relaxed),
            (&byte as *const u8).cast(),
            1,
        );
        *errno = saved;
    }
}

fn exit_signal_handler() -> libc::sighandler_t {
    report_exit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t
}

/// Sets `signal` to run `handler`, or to `libc::SIG_DFL`. False if refused.
fn set_signal_action(signal: libc::c_int, handler: libc::sighandler_t) -> bool {
    // SAFETY: the action is fully initialised (zeroed, then its mask
    // emptied) before sigaction reads it, and a null old action is allowed.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        // A command the signal lands in carries on: the hand-back waits for
        // it rather than cut it short.
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(signal, &action, std::ptr::null_mut()) == 0
    }
}

/// Waits for the handler to report a signal. `None` if the pipe broke.
fn next_exit_signal(mut pipe: &UnixStream) -> Option<libc::c_int> {
    let mut byte = [0u8; 1];
    pipe.read_exact(&mut byte)
        .ok()
        .map(|()| libc::c_int::from(byte[0]))
}

/// On SIGTERM, SIGHUP or SIGINT: hands back a keyboard timer this session
/// switched off ([`hands_back`] for [`Exit::Signal`]), then exits.
///
/// The handler only writes the signal number to a pipe; a thread waiting
/// on the other end does the hand-back and the exit. The signal mask is
/// left alone on purpose: std's `Command` does not clear it, so a blocked
/// set would reach every program the helper runs, while a caught signal
/// goes back to its default action at exec. If any step fails, the
/// default actions stay in place, which is how the helper behaved before.
fn hand_back_on_exit_signals() {
    let Ok((reader, writer)) = UnixStream::pair() else {
        return;
    };
    if writer.set_nonblocking(true).is_err() {
        return;
    }
    let waiter = thread::Builder::new()
        .name("exit-signals".into())
        .spawn(move || {
            let Some(signal) = next_exit_signal(&reader) else {
                // Nothing can hear them any more, so they end the process
                // as they always did.
                for signal in EXIT_SIGNALS {
                    set_signal_action(signal, libc::SIG_DFL);
                }
                return;
            };
            let _in_flight =
                DAEMON.hand_back_after_signal(SessionKeyboard::system(), IN_FLIGHT_WAIT);
            // 128 + n is the status a shell reports for death by signal n.
            std::process::exit(128 + signal);
        });
    if waiter.is_err() {
        return;
    }
    // Only now that something listens, so no failure above leaves the
    // signals caught and nobody acting on them.
    EXIT_SIGNAL_PIPE.store(writer.into_raw_fd(), Ordering::SeqCst);
    for signal in EXIT_SIGNALS {
        set_signal_action(signal, exit_signal_handler());
    }
}

/// Daemon mode: reads one action line at a time (same wire format as normal
/// argv, space-separated) until the caller's end of stdin closes, replying to
/// each with an [`internal::HELPER_DAEMON_OK`]/[`internal::HELPER_DAEMON_ERR`]
/// marker line. See [`internal::HELPER_DAEMON_ARGUMENT`] for why this exists.
///
/// A read action's own value reaches the caller exactly like it does in the
/// one-shot binary - by printing it to stdout - because here that stdout
/// *is* the reply stream; the marker line right after it is what tells a
/// caller where that value ends. Generic over its I/O so tests can drive it
/// without real pipes.
///
/// However the session ends, a keyboard timer it switched off goes back on,
/// and when its caller is gone, a privileged session on the 24-bit keyboard
/// switches the timer back on whoever switched it off: see [`hands_back`].
fn run_daemon(sysfs: &Path, ec: &Path, input: impl BufRead, output: impl Write) -> AppResult {
    run_daemon_with(sysfs, ec, input, output, &DAEMON, SessionKeyboard::system())
}

/// [`run_daemon`] with the shared state and the keyboard passed in, so tests
/// can drive it without one.
fn run_daemon_with(
    sysfs: &Path,
    ec: &Path,
    input: impl BufRead,
    output: impl Write,
    shared: &DaemonShared,
    keyboard: SessionKeyboard,
) -> AppResult {
    let result = serve_daemon(sysfs, ec, input, output, shared, keyboard.set_timer);
    // End of input (the caller closed the pipe or died) or a reply nobody
    // reads any more. The lock queues this behind a signal's hand-back.
    let _quiet = shared
        .dispatch
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    shared.hand_back(Exit::CallerGone, keyboard);
    result
}

/// One daemon command. A well-formed `chicony-auto-off` goes through
/// `set_timer` and into `timer`; everything else, a malformed one included,
/// runs exactly as in one-shot mode.
fn run_daemon_command(
    args: &[String],
    sysfs: &Path,
    ec: &Path,
    timer: &KeyboardTimerHold,
    set_timer: &dyn Fn(bool) -> AppResult,
) -> AppResult {
    let Some(on) = keyboard_timer_request(args) else {
        return run_with_paths(args, sysfs, ec);
    };
    let result = set_timer(on);
    timer.record(on, result.is_ok());
    result
}

fn serve_daemon(
    sysfs: &Path,
    ec: &Path,
    input: impl BufRead,
    mut output: impl Write,
    shared: &DaemonShared,
    set_timer: &dyn Fn(bool) -> AppResult,
) -> AppResult {
    for line in input.lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                // A single malformed line (e.g. invalid UTF-8) is this one
                // command failing, not the session dying - the caller reads
                // this exactly like any other rejected action and can keep
                // using the same session, instead of paying for a full
                // respawn and re-authentication over one bad line.
                let message = format!("daemon: reading command: {error}").replace('\n', " ");
                writeln!(output, "{} {message}", internal::HELPER_DAEMON_ERR)
                    .map_err(|error| fail(format!("daemon: writing reply: {error}")))?;
                output
                    .flush()
                    .map_err(|error| fail(format!("daemon: flushing reply: {error}")))?;
                continue;
            }
        };
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        if args.is_empty() {
            // A caller never sends a blank line on purpose, but skipping it
            // costs nothing and keeps a stray newline from tearing the
            // session down.
            continue;
        }
        let result = {
            let _running = shared
                .dispatch
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            run_daemon_command(&args, sysfs, ec, &shared.timer, set_timer)
        };
        let reply = match result {
            Ok(()) => internal::HELPER_DAEMON_OK.to_string(),
            Err(message) => {
                let message = message.replace('\n', " ");
                format!("{} {message}", internal::HELPER_DAEMON_ERR)
            }
        };
        writeln!(output, "{reply}")
            .map_err(|error| fail(format!("daemon: writing reply: {error}")))?;
        // Rust buffers stdout in blocks when it is not a terminal, which a
        // pipe never is - without an explicit flush the caller would block
        // forever waiting for a reply already sitting in this process's
        // buffer.
        output
            .flush()
            .map_err(|error| fail(format!("daemon: flushing reply: {error}")))?;
    }
    Ok(())
}

fn test_root() -> Option<PathBuf> {
    // A privileged invocation must never redirect hardware writes to a caller-selected tree.
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return None;
    }
    std::env::var_os("PREDATOR_SENSE_HELPER_TEST_ROOT").map(PathBuf::from)
}

fn run_with_paths(args: &[String], sysfs: &Path, ec: &Path) -> AppResult {
    let action_name = args.first().map(String::as_str).unwrap_or("");
    let action = HelperAction::parse(action_name)
        .ok_or_else(|| fail(format!("unknown action '{action_name}'")))?;
    ensure_arity(action, args)?;
    match action {
        HelperAction::ApplyCpuProfile => {
            let request = CpuProfileRequest::parse(&args[1..])?;
            let _lock = CpuProfileLock::acquire(sysfs)?;
            apply_cpu_profile(sysfs, request)
        }
        HelperAction::SetGovernor => {
            let governor = CpuGovernor::parse(&args[1])
                .ok_or_else(|| fail(format!("invalid CPU governor '{}'", args[1])))?;
            for policy in cpu_policy_dirs(sysfs)? {
                write_attr(
                    "scaling-governor",
                    governor.as_str(),
                    &policy.join("scaling_governor"),
                )?;
            }
            Ok(())
        }
        HelperAction::SetEpp => {
            let epp = EnergyPreference::parse(&args[1])
                .ok_or_else(|| fail(format!("invalid EPP '{}'", args[1])))?;
            for policy in cpu_policy_dirs(sysfs)? {
                let attribute = policy.join("energy_performance_preference");
                if attribute.exists() {
                    write_attr("epp", epp.as_str(), &attribute)?;
                }
            }
            Ok(())
        }
        HelperAction::SetGpuPower => {
            let watts = parse_u16(
                "GPU power",
                &args[1],
                hardware::GPU_POWER_MIN_WATTS,
                hardware::GPU_POWER_MAX_WATTS,
            )?;
            set_gpu_power_limit(watts, &PERSISTENCE_ASKED, command)
        }
        HelperAction::SetNoTurbo => {
            let value = parse_bool(&args[1])?;
            write_attr(
                "no-turbo",
                bool_str(value),
                &sysfs.join(INTEL_PSTATE_NO_TURBO),
            )
        }
        HelperAction::SetMinPerf => {
            parse_u16(
                "min_perf_pct",
                &args[1],
                hardware::CPU_PERCENT_MIN,
                hardware::CPU_PERCENT_MAX,
            )?;
            write_attr("min-perf", &args[1], &sysfs.join(INTEL_PSTATE_MIN_PERF))
        }
        HelperAction::FanAuto => set_fan_preset(ec, sysfs, FanPreset::Automatic),
        HelperAction::FanMax => set_fan_preset(ec, sysfs, FanPreset::Maximum),
        HelperAction::FanModeRead => {
            let preset = read_fan_preset(ec, sysfs)?;
            println!("{}", preset.map(FanPreset::as_str).unwrap_or("unknown"));
            Ok(())
        }
        HelperAction::CoolBoost => match coolboost_backend(sysfs, dmi::product_name())? {
            coolboost::Backend::Wmi => {
                let enabled = parse_bool(&args[1])?;
                write_attr(
                    "coolboost",
                    bool_str(enabled),
                    &sysfs.join(coolboost::SYSFS_ATTR),
                )
            }
            coolboost::Backend::Ec => ec_bool_write(&args[1], ec, EcRegister::CoolBoost),
        },
        HelperAction::CoolBoostRead => match coolboost_backend(sysfs, dmi::product_name())? {
            coolboost::Backend::Wmi => {
                println!(
                    "{}",
                    read_attr("coolboost", &sysfs.join(coolboost::SYSFS_ATTR))?
                );
                Ok(())
            }
            coolboost::Backend::Ec => ec_print(ec, EcRegister::CoolBoost),
        },
        HelperAction::BatteryLimit => {
            let enabled = parse_bool(&args[1])?;
            let threshold = if enabled {
                BATTERY_LIMIT_ENABLED
            } else {
                BATTERY_LIMIT_DISABLED
            };
            write_attr("battery-limit", threshold, &battery_threshold(sysfs)?)
        }
        HelperAction::BatteryLimitRead => {
            let value = battery::charge_limit(sysfs)
                .and_then(|threshold| read_attr("battery-limit", &threshold).ok())
                .and_then(|value| value.parse::<u16>().ok())
                .unwrap_or(BATTERY_LIMIT_DISABLED_PERCENT);
            println!("{}", u8::from(value <= BATTERY_LIMIT_ENABLED_PERCENT));
            Ok(())
        }
        HelperAction::BatteryHealth => {
            let enabled = parse_bool(&args[1])?;
            write_attr("battery-health", bool_str(enabled), &health_mode(sysfs)?)
        }
        HelperAction::BatteryHealthRead => {
            let value = health_mode(sysfs)
                .and_then(|path| read_attr("battery-health", &path))
                .unwrap_or_else(|_| bool_str(false).into());
            println!("{value}");
            Ok(())
        }
        HelperAction::BatteryCalibration => {
            let enabled = parse_bool(&args[1])?;
            write_attr(
                "battery-calibration",
                bool_str(enabled),
                &sysfs.join(BATTERY_CALIBRATION),
            )
        }
        HelperAction::LcdOverdrive => ec_bool_write(&args[1], ec, EcRegister::LcdOverdrive),
        HelperAction::LcdOverdriveRead => ec_print(ec, EcRegister::LcdOverdrive),
        HelperAction::BootAnimation => ec_bool_write(&args[1], ec, EcRegister::BootAnimation),
        HelperAction::BootAnimationRead => ec_print(ec, EcRegister::BootAnimation),
        HelperAction::UsbCharging => ec_bool_write(&args[1], ec, EcRegister::UsbCharging),
        HelperAction::UsbChargingRead => ec_print(ec, EcRegister::UsbCharging),
        HelperAction::BacklightTimeout => {
            let enabled = parse_bool(&args[1])?;
            write_attr(
                "backlight-timeout",
                bool_str(enabled),
                &sysfs.join(BACKLIGHT_TIMEOUT),
            )
        }
        HelperAction::ScreenBrightness => {
            let percent = parse_u16("screen-brightness", &args[1], 0, 100)?;
            let Some(device) = backlight::device(sysfs) else {
                return Err(fail("screen-brightness: no backlight device found"));
            };
            // max_brightness varies by panel, so the requested percent is
            // scaled against whatever this one reports rather than assumed -
            // same reasoning as thermal_profile's per-machine bitmask above.
            let max: u32 = read_attr(
                "screen-brightness",
                &device.join(backlight::MAX_BRIGHTNESS_ATTR),
            )?
            .parse()
            .map_err(|_| fail("screen-brightness: unreadable max_brightness"))?;
            let raw = (u32::from(percent) * max) / 100;
            write_attr(
                "screen-brightness",
                &raw.to_string(),
                &device.join(backlight::BRIGHTNESS_ATTR),
            )
        }
        HelperAction::ThermalProfile => {
            // Raw firmware index, not a platform_profile name. The valid set
            // varies per machine and is published as a bitmask in
            // thermal_profile_supported; the driver rejects anything outside
            // it with EINVAL, and the firmware itself refuses anything it does
            // not implement, without side effects.
            let index: u8 = args[1]
                .parse()
                .map_err(|_| fail(format!("thermal-profile: invalid index '{}'", args[1])))?;
            write_attr(
                "thermal-profile",
                &index.to_string(),
                &sysfs.join(thermal_profile::SYSFS_INDEX),
            )
        }
        HelperAction::CoverLogo => {
            let state = cover_logo::State::parse(&args[1]).ok_or_else(|| {
                fail("cover-logo: expected RRGGBB,brightness,enabled (brightness 0..100, enabled 0|1)")
            })?;

            let attribute = sysfs.join(cover_logo::SYSFS_ATTR);

            if !attribute.is_file() {
                return Err(fail("cover-logo: not supported"));
            }

            write_attr("cover-logo", &state.wire_value(), &attribute)
        }
        HelperAction::DiscreteGpuMode => {
            // 1 (hybrid/Optimus) or 2 (discrete-only) - see discrete_gpu_mode
            // in facer.c. The driver itself rejects anything else with
            // EINVAL, and refuses a value the firmware does not recognize
            // without side effects, same reasoning as ThermalProfile above -
            // this only re-validates so a bad argument fails with a clear
            // message instead of a generic write error.
            let mode = args[1].trim();
            if mode != "1" && mode != "2" {
                return Err(fail(format!(
                    "discrete-gpu-mode: invalid mode '{mode}' (must be 1 or 2)"
                )));
            }
            write_attr("discrete-gpu-mode", mode, &sysfs.join(DISCRETE_GPU_MODE))
        }
        HelperAction::TurboStateOff => {
            // Always 0: a fixed value, never one taken from the caller.
            write_attr("turbo-state-off", "0", &sysfs.join(TURBO_STATE))
        }
        HelperAction::TurboStateOn => {
            // Always 1, the only other value the driver accepts. It lights the
            // Turbo LED and marks Turbo on; fan and overclock are not touched.
            write_attr("turbo-state-on", "1", &sysfs.join(TURBO_STATE))
        }
        HelperAction::BacklightTimeoutRead => {
            let value = read_attr("backlight-timeout", &sysfs.join(BACKLIGHT_TIMEOUT))
                .unwrap_or_else(|_| bool_str(false).into());
            println!("{value}");
            Ok(())
        }
        HelperAction::PwmAvailable => {
            println!("{}", u8::from(acer_hwmon(sysfs).is_some()));
            Ok(())
        }
        HelperAction::PwmCpu => pwm_write(&args[1], sysfs, PwmAttribute::Cpu),
        HelperAction::PwmGpu => pwm_write(&args[1], sysfs, PwmAttribute::Gpu),
        HelperAction::PwmCpuRead => pwm_read(sysfs, PwmAttribute::Cpu),
        HelperAction::PwmGpuRead => pwm_read(sysfs, PwmAttribute::Gpu),
        HelperAction::PwmCpuEnable => pwm_write(&args[1], sysfs, PwmAttribute::CpuEnable),
        HelperAction::PwmGpuEnable => pwm_write(&args[1], sysfs, PwmAttribute::GpuEnable),
        HelperAction::PwmCpuEnableRead => pwm_read(sysfs, PwmAttribute::CpuEnable),
        HelperAction::PwmGpuEnableRead => pwm_read(sysfs, PwmAttribute::GpuEnable),
        HelperAction::BootReapplyBattery => reapply_battery(sysfs, Path::new(&args[1])),
        HelperAction::BootReapplyThermal => reapply_thermal(sysfs, Path::new(&args[1])),
        HelperAction::TempLimitCaps => temp_limit_caps(sysfs),
        HelperAction::TempLimit => temp_limit_apply(&args[1], &args[2], sysfs),
        HelperAction::BootReapplyTempLimit => reapply_temp_limit(sysfs, Path::new(&args[1])),
        HelperAction::SerialNumberRead => {
            println!("{}", read_attr("serial-number", &sysfs.join(DMI_SERIAL))?);
            Ok(())
        }
        HelperAction::ChiconyRgb => {
            let effect = parse_u16("effect", &args[1], 1, 12)? as u8;
            let brightness = parse_u16("brightness", &args[2], 0, 255)? as u8;
            let color = parse_u16("color", &args[3], 1, 7)? as u8;
            let speed = parse_u16("speed", &args[4], 0, 255)? as u8;
            chicony_rgb_apply(effect, brightness, color, speed)
        }
        HelperAction::ChiconyColor => {
            let red = parse_u16("red", &args[1], 0, 255)? as u8;
            let green = parse_u16("green", &args[2], 0, 255)? as u8;
            let blue = parse_u16("blue", &args[3], 0, 255)? as u8;
            let brightness = parse_u16("brightness", &args[4], 0, 100)? as u8;
            chicony_color_apply(red, green, blue, brightness)
        }
        HelperAction::ModeCycle => {
            write_mode_cycle(sysfs, "mode_cycle_ac", &args[1])?;
            write_mode_cycle(sysfs, "mode_cycle_battery", &args[2])
        }
        HelperAction::ChiconyEffect => {
            let opcode = parse_effect_opcode(&args[1])?;
            let speed = parse_u16("speed", &args[2], 0, 100)? as u8;
            let brightness = parse_u16("brightness", &args[3], 0, 100)? as u8;
            let red = parse_u16("red", &args[4], 0, 255)? as u8;
            let green = parse_u16("green", &args[5], 0, 255)? as u8;
            let blue = parse_u16("blue", &args[6], 0, 255)? as u8;
            let direction = parse_u16("direction", &args[7], 1, 6)? as u8;
            chicony_effect_apply(opcode, speed, brightness, red, green, blue, direction)
        }
        // The daemon takes a well-formed one before it gets here (see
        // `run_daemon_command`), so this is one-shot mode or a bad value.
        HelperAction::ChiconyAutoOff => set_keyboard_timer(parse_keyboard_timer(&args[1])?),
        HelperAction::ChiconyEffectRead => {
            let reply = chicony_query(keyboard::effect_query())?;
            println!("{}", effect_read_line(&reply));
            Ok(())
        }
        HelperAction::GrubSplashApply => grub_splash_apply(&args[1], &args[2], sysfs),
        HelperAction::GrubSplashReset => grub_splash_reset(sysfs),
    }
}

fn ensure_arity(action: HelperAction, args: &[String]) -> AppResult {
    if args.len() == action.argument_count() + 1 {
        Ok(())
    } else {
        Err(fail(format!("usage: {}", action.usage())))
    }
}

/// Best-effort `modprobe`.
///
/// Failure is ignored on purpose: on AMD, on a kernel without the module, or on
/// firmware that locks the offset, there is nothing to load and nothing to
/// report - the caller finds no device and says so.
fn load_module(sysfs: &Path, module: &str) {
    // Only meaningful against the real sysfs; a fixture tree has no modules.
    if sysfs != Path::new(path::REAL_SYSFS) {
        return;
    }
    let _ = Command::new(external::MODPROBE).arg(module).output();
}

/// Loads the TCC cooling driver unless its device is already there.
///
/// The module autoloads from a CPU modalias only where the running kernel
/// already knows the part, which is why it is not simply left to udev.
fn tcc_ensure_module(sysfs: &Path) {
    if matches!(tcc_cooling_device(sysfs), Ok(Some(_))) {
        return;
    }
    load_module(sysfs, temp_limit::KERNEL_MODULE);
}

/// Path of the TCC offset cooling device, if the kernel published one.
///
/// Found by scanning `type` rather than assuming an index: the number depends
/// on how many thermal zones registered first, so it moves between machines and
/// even between boots.
fn tcc_cooling_device(sysfs: &Path) -> AppResult<Option<PathBuf>> {
    let directory = sysfs.join(temp_limit::THERMAL_CLASS);
    let entries = fs::read_dir(&directory).map_err(|error| {
        fail(format!(
            "temp-limit: cannot read {}: {error}",
            directory.display()
        ))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        // An unreadable `type` on one device says nothing about the others.
        let Ok(kind) = fs::read_to_string(path.join("type")) else {
            continue;
        };
        if kind.trim() == temp_limit::COOLING_DEVICE_TYPE {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Reads a `coretemp` attribute in millidegrees, as whole Celsius.
fn coretemp_celsius(sysfs: &Path, attribute: &str) -> AppResult<Option<u8>> {
    let directory = sysfs.join(temp_limit::HWMON_CLASS);
    let entries = fs::read_dir(&directory).map_err(|error| {
        fail(format!(
            "temp-limit: cannot read {}: {error}",
            directory.display()
        ))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(name) = fs::read_to_string(path.join("name")) else {
            continue;
        };
        if name.trim() != temp_limit::CORETEMP_NAME {
            continue;
        }
        // Found coretemp: from here a failure is a failure, not an absence.
        let target = path.join(attribute);
        let raw = read_attr("coretemp", &target)?;
        let millicelsius: i64 = raw.trim().parse().map_err(|error| {
            fail(format!(
                "temp-limit: unreadable {}: {error}",
                target.display()
            ))
        })?;
        return Ok(u8::try_from(millicelsius / 1000).ok());
    }
    Ok(None)
}

/// `Tjmax`, from `coretemp`'s critical temperature.
fn tjmax_celsius(sysfs: &Path) -> AppResult<Option<u8>> {
    coretemp_celsius(sysfs, "temp1_crit")
}

/// The offset this boot started with, recorded once per boot under `/run`.
///
/// Written on the first privileged call of a boot, before anything here has
/// changed the register, so it captures the firmware's own ceiling.
///
/// Not best effort. A failed snapshot is an error rather than a fallback to the
/// current offset: the very next caller is the readback that runs *after* the
/// register was lowered, and it would then record the user's own ceiling as the
/// factory one - making the lowered value the new maximum, with no way to raise
/// it again until reboot. Failing here happens before any write, so the machine
/// is left as the firmware set it.
///
/// A record that exists but cannot be parsed is refused for the same reason:
/// overwriting it would mean guessing that nothing has moved the register yet,
/// which is exactly what this file exists to avoid guessing.
///
/// The directory and the file are given explicit modes rather than inheriting
/// the umask. This runs under pkexec, which passes the calling session's umask
/// through: at `077` the snapshot would land as `0600` in a `0700` directory,
/// unreadable by the very GUI it exists for - which would then fall back to the
/// current offset and, right after a ceiling was applied, treat the user's own
/// lowered value as the factory maximum.
fn tcc_factory_offset(sysfs: &Path, current_offset: u8) -> AppResult<u8> {
    // A fixture tree has no register to snapshot, and the path is absolute -
    // there is nothing under it that a test could redirect.
    if sysfs != Path::new(path::REAL_SYSFS) {
        return Ok(current_offset);
    }
    let path = Path::new(temp_limit::FACTORY_OFFSET_FILE);
    let offset = match fs::read_to_string(path) {
        Ok(recorded) => Some(recorded.trim().parse().map_err(|error| {
            fail(format!(
                "temp-limit: unreadable {}: {error} (delete it to re-snapshot)",
                path.display()
            ))
        })?),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(fail(format!(
                "temp-limit: cannot read {}: {error}",
                path.display()
            )));
        }
        Err(_) => None,
    };
    if offset.is_none() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                fail(format!(
                    "temp-limit: cannot create {}: {error}",
                    parent.display()
                ))
            })?;
        }
        fs::write(path, format!("{current_offset}\n")).map_err(|error| {
            fail(format!(
                "temp-limit: cannot record the factory offset in {}: {error}",
                path.display()
            ))
        })?;
    }
    // Also on the branch that found an existing snapshot. A call whose chmod
    // failed - or one from before this was set at all - leaves a file behind
    // that every later call would hand back unreadable, applying the ceiling
    // happily while the GUI still cannot see what the factory one was.
    if let Some(parent) = path.parent() {
        ensure_readable(parent, 0o755)?;
    }
    ensure_readable(path, 0o644)?;
    Ok(offset.unwrap_or(current_offset))
}

/// Makes sure the unprivileged GUI can get at something, repairing the mode if
/// it cannot.
///
/// The chmod itself is best effort and the result is what is checked: the mode
/// the file ends up with is what matters, not whether this call is what set it.
/// A failure is an error rather than a warning, because a snapshot nobody can
/// read is exactly the case this path exists to prevent, and it would fail
/// silently - the helper reporting success while the GUI kept reading a lowered
/// offset as the factory one.
fn ensure_readable(path: &Path, mode: u32) -> AppResult {
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    let actual = fs::metadata(path)
        .map_err(|error| {
            fail(format!(
                "temp-limit: cannot stat {}: {error}",
                path.display()
            ))
        })?
        .permissions()
        .mode();
    // What the mode being asked for grants to everyone else - read on the
    // file, read and traverse on the directory holding it.
    let needed = mode & 0o007;
    if actual & needed != needed {
        return Err(fail(format!(
            "temp-limit: {} is mode {:o}, which the desktop session cannot read",
            path.display(),
            actual & 0o777
        )));
    }
    Ok(())
}

/// What this CPU allows as a temperature ceiling.
///
/// `Err` is reserved for things that might work next time; a machine that
/// simply has no such control reports `Ok(None)` so callers can cache that
/// answer without turning a transient failure into a permanent verdict.
fn temp_limit_capability(sysfs: &Path) -> AppResult<Option<Capability>> {
    tcc_ensure_module(sysfs);
    let Some(device) = tcc_cooling_device(sysfs)? else {
        return Ok(None);
    };
    let tjmax_c = match tjmax_celsius(sysfs)? {
        Some(tjmax_c) => tjmax_c,
        None => {
            // `coretemp` is loadable too, and on a machine where it was not
            // autoloaded the offset device alone says nothing: the register is
            // there, only the temperature it counts down from is missing.
            // Reporting that as unsupported would hide a control the CPU has.
            load_module(sysfs, temp_limit::CORETEMP_MODULE);
            match tjmax_celsius(sysfs)? {
                Some(tjmax_c) => tjmax_c,
                // The offset is meaningless without Tjmax, so with the driver
                // loaded and still nothing to read this is unsupported rather
                // than an error.
                None => return Ok(None),
            }
        }
    };
    let max_offset = read_attr("tcc max_state", &device.join("max_state"))?
        .trim()
        .parse::<u8>()
        .map_err(|error| fail(format!("temp-limit: unreadable max_state: {error}")))?;
    let current_offset = read_attr("tcc cur_state", &device.join("cur_state"))?
        .trim()
        .parse::<u8>()
        .map_err(|error| fail(format!("temp-limit: unreadable cur_state: {error}")))?;
    let factory_offset = tcc_factory_offset(sysfs, current_offset)?;
    Ok(Some(Capability::new(
        tjmax_c,
        max_offset,
        current_offset,
        factory_offset,
    )))
}

/// Prints one of `ok TJMAX MAX_OFFSET CURRENT_OFFSET`, `locked`, or
/// `unsupported`.
///
/// Genuine failures exit non-zero instead of printing a verdict, so the caller
/// can tell "this machine will never do it" from "this did not work now".
///
/// `unsupported` is deliberately broad. `intel_tcc_cooling` refuses to register
/// a cooling device at all when the firmware locks the offset - it logs "TCC
/// Offset locked" and returns - so from here a locked machine is
/// indistinguishable from AMD, from a kernel without the module, and from a
/// part the module does not recognise. Claiming to know which would be a guess;
/// the UI says what the user can check instead.
fn temp_limit_caps(sysfs: &Path) -> AppResult {
    match temp_limit_capability(sysfs)? {
        // Defensive: the current driver never registers a zero-width device,
        // but a device with no usable range is not something to offer either.
        Some(capability) if capability.max_offset == 0 => println!("locked"),
        Some(capability) => println!(
            "ok {} {} {}",
            capability.tjmax_c,
            capability.max_offset,
            capability.tjmax_c.saturating_sub(capability.current_c)
        ),
        None => println!("unsupported"),
    }
    Ok(())
}

/// Applies a ceiling in Celsius by writing the kernel's TCC offset.
///
/// Serialized against other changes: the GUI and the boot service can both
/// reach this, and the kernel's own cooling device is a third writer.
fn temp_limit_apply(value: &str, bound: &str, sysfs: &Path) -> AppResult {
    let celsius: u8 = value
        .parse()
        .map_err(|_| fail(format!("temp-limit: invalid temperature '{value}'")))?;
    // Unknown spellings are refused rather than defaulted, so a typo in a
    // hand-written record cannot quietly widen the allowed range.
    let bound =
        Bound::parse(bound).ok_or_else(|| fail(format!("temp-limit: invalid bound '{bound}'")))?;

    let _lock = CpuProfileLock::acquire(sysfs)?;

    let capability = temp_limit_capability(sysfs)?
        .ok_or_else(|| fail("temp-limit: this machine has no TCC offset control"))?;
    if capability.max_offset == 0 {
        return Err(fail(
            "temp-limit: the firmware locks the TCC offset (look for a 'HwP Lock' style option in the BIOS)",
        ));
    }
    // Rejected, not clamped: an out-of-range value here comes from a file the
    // user can edit or a stale record, never from the slider, and silently
    // turning it into the deepest offset available is how a machine ends up
    // permanently throttled with no error anywhere. Under the default bound the
    // floor is the safety one, which the caller has to opt out of explicitly -
    // a value below it coming from a file nobody confirmed is exactly what that
    // opt-in exists to catch.
    let offset = capability
        .offset_for_within(celsius, bound)
        .ok_or_else(|| {
            fail(format!(
                "temp-limit: {celsius} C is outside {}..={} C for this CPU under the {} bound",
                capability.min_c_within(bound),
                capability.max_c(),
                bound.as_str()
            ))
        })?;

    let device = tcc_cooling_device(sysfs)?
        .ok_or_else(|| fail("temp-limit: TCC cooling device disappeared"))?;
    let attribute = device.join("cur_state");
    let previous = capability.tjmax_c.saturating_sub(capability.current_c);
    write_attr("temp-limit", &offset.to_string(), &attribute)?;

    // Either the ceiling is applied and confirmed, or the register goes back
    // where it was. A failure that leaves it somewhere else is the one outcome
    // the caller cannot act on: the record on the user's side still names the
    // old ceiling, so a half-applied change disagrees with it until the next
    // boot, and nothing in the error says which value the machine is actually
    // running.
    let Err(error) = temp_limit_confirm(sysfs, celsius) else {
        return Ok(());
    };
    // The rollback is read back too. It goes through the interface that just
    // failed to confirm, and the whole reason this function reads anything back
    // is that the kernel can accept a write and leave the register alone - so
    // treating the rollback's own write as proof would put the machine in
    // exactly the state the rollback exists to avoid, under an error that reads
    // like an ordinary refusal.
    let restored = write_attr("temp-limit rollback", &previous.to_string(), &attribute)
        .and_then(|()| temp_limit_confirm(sysfs, capability.current_c));
    Err(match restored {
        Ok(()) => error,
        Err(rollback) => fail(format!(
            "{error}; and the previous {} C ceiling could not be put back: {rollback}",
            capability.current_c
        )),
    })
}

/// Reads the ceiling back after writing it.
///
/// The kernel rejects some values with a write that appears to succeed, and a
/// silently ignored ceiling is worse than a reported failure.
fn temp_limit_confirm(sysfs: &Path, celsius: u8) -> AppResult {
    let applied = temp_limit_capability(sysfs)?
        .ok_or_else(|| fail("temp-limit: cannot confirm the ceiling"))?;
    if applied.current_c != celsius {
        return Err(fail(format!(
            "temp-limit: kernel kept {} C after asking for {celsius} C",
            applied.current_c
        )));
    }
    Ok(())
}

/// Restores the recorded ceiling at boot. The offset does not survive a power
/// cycle, so without this the setting is lost every time.
fn reapply_temp_limit(sysfs: &Path, home: &Path) -> AppResult {
    if !home.is_absolute() {
        return Err(fail("USER_HOME must be an absolute path"));
    }
    // Load the module even when there is nothing to restore. The GUI reads
    // sysfs unprivileged and never calls the helper to discover, so without
    // this a supported machine whose modalias autoload did not fire would show
    // the feature as unsupported for the whole session.
    tcc_ensure_module(sysfs);

    // `$HOME/.config` and not XDG_CONFIG_HOME, for the same reason as the
    // thermal profile: root at boot cannot resolve that user's environment.
    //
    // The record lives in the user's home, so anything running as that user can
    // write it, including the `hardware` bound that widens the range past the
    // safety floor. That is a real weakness and worth naming: it means the
    // opt-in protects against a mistake, not against a hostile process with the
    // user's privileges. It is not a privilege boundary either way - the same
    // user can already call this helper directly through the shipped polkit
    // rule - and the worst outcome is a throttled machine the user can see and
    // undo. Storing consent root-side would close it, at the cost of diverging
    // from how every other persisted setting here works; that is a project-wide
    // decision rather than one this feature should make alone.
    let recorded = temp_limit::last_limit_path_under(&home.join(".config"));
    let Some((celsius, bound)) = temp_limit::remembered(&recorded) else {
        return Ok(());
    };
    // A machine that no longer offers the control - different CPU, module gone,
    // firmware update - must not fail the boot service over it. A recorded
    // value the hardware rejects still surfaces, because that one is a real
    // mismatch the user should hear about.
    match temp_limit_capability(sysfs) {
        Ok(Some(capability)) if capability.max_offset > 0 => {
            temp_limit_apply(&celsius.to_string(), bound.as_str(), sysfs)
        }
        // No control on this machine: nothing to restore, not a failure.
        Ok(_) => Ok(()),
        // A transient read failure is worth surfacing rather than silently
        // skipping the ceiling the user asked for.
        Err(error) => Err(error),
    }
}

fn fail(message: impl AsRef<str>) -> String {
    format!("predator-sense-helper: {}", message.as_ref())
}

fn parse_bool(value: &str) -> AppResult<bool> {
    match value {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(fail(format!("expected 0 or 1, got '{value}'"))),
    }
}

const fn bool_str(value: bool) -> &'static str {
    if value {
        "1"
    } else {
        "0"
    }
}

fn parse_u16(label: &str, value: &str, min: u16, max: u16) -> AppResult<u16> {
    let parsed = value
        .parse::<u16>()
        .map_err(|_| fail(format!("invalid {label} '{value}'")))?;
    if (min..=max).contains(&parsed) {
        Ok(parsed)
    } else {
        Err(fail(format!(
            "invalid {label} '{value}' (expected {min}..={max})"
        )))
    }
}

fn write_attr(label: &str, value: &str, path: &Path) -> AppResult {
    fs::write(path, format!("{value}\n")).map_err(|error| {
        fail(format!(
            "{label}: cannot write '{value}' to {}: {error}",
            path.display()
        ))
    })
}

fn read_attr(label: &str, path: &Path) -> AppResult<String> {
    fs::read_to_string(path)
        .map(|value| value.trim().to_string())
        .map_err(|error| fail(format!("{label}: cannot read {}: {error}", path.display())))
}

fn cpu_policy_dirs(sysfs: &Path) -> AppResult<Vec<PathBuf>> {
    let base = sysfs.join(CPUFREQ_RELATIVE_DIR);
    let mut policies = fs::read_dir(&base)
        .map_err(|error| {
            fail(format!(
                "no CPU frequency policies found under {}: {error}",
                base.display()
            ))
        })?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("policy")
                .map(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false)
        })
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    policies.sort_by_key(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("policy"))
            .and_then(|index| index.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    if policies.is_empty() {
        Err(fail(format!(
            "no CPU frequency policies found under {}",
            base.display()
        )))
    } else {
        Ok(policies)
    }
}

impl CpuProfileLock {
    fn acquire(sysfs: &Path) -> AppResult<Self> {
        let lock_path = if sysfs == Path::new(path::REAL_SYSFS) {
            PathBuf::from(CPU_PROFILE_LOCK)
        } else {
            sysfs.join(CPU_PROFILE_FIXTURE_LOCK)
        };
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                fail(format!(
                    "cannot open CPU profile lock {}: {error}",
                    lock_path.display()
                ))
            })?;
        let started = Instant::now();
        loop {
            // SAFETY: `file` owns a valid descriptor for the duration of the call.
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if result == 0 {
                return Ok(Self { _file: file });
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(fail(format!(
                    "cannot lock CPU profile changes using {}: {error}",
                    lock_path.display()
                )));
            }
            if started.elapsed() >= CPU_PROFILE_LOCK_TIMEOUT {
                return Err(fail("timed out waiting for another CPU profile change"));
            }
            thread::sleep(CPU_PROFILE_LOCK_RETRY);
        }
    }
}

fn apply_cpu_profile(sysfs: &Path, request: CpuProfileRequest) -> AppResult {
    apply_cpu_profile_with(sysfs, request, &mut write_attr)
}

fn apply_cpu_profile_with(
    sysfs: &Path,
    request: CpuProfileRequest,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> AppResult {
    let context = preflight_cpu_profile(sysfs, request)?;
    let snapshot = snapshot_cpu_profile(&context)?;

    // Ask the kernel what its own min_perf_pct floor is before writing the
    // real value, so verification compares against fact rather than an
    // estimate. See `probe_min_perf_floor`.
    let floor = match probe_min_perf_floor(request, &context, write) {
        Ok(floor) => floor,
        Err(error) => return Err(rollback_error(error, &context, &snapshot, write)),
    };

    let writes = cpu_profile_writes(request, &context);
    for update in writes {
        if let Err(error) = require_offered_epp(request, &update)
            .and_then(|()| write(update.label, &update.value, &update.path))
        {
            return Err(rollback_error(error, &context, &snapshot, write));
        }
    }
    if let Err(error) = verify_cpu_profile(request, &context, floor) {
        return Err(rollback_error(error, &context, &snapshot, write));
    }
    Ok(())
}

fn preflight_cpu_profile(sysfs: &Path, request: CpuProfileRequest) -> AppResult<CpuProfileContext> {
    let policies = cpu_policy_dirs(sysfs)?;
    for policy in &policies {
        require_attribute(policy, SCALING_GOVERNOR)?;
        validate_available_value(
            "governor",
            request.governor.as_str(),
            &policy.join(AVAILABLE_GOVERNORS),
        )?;

        if let Some(epp) = request.epp {
            require_attribute(policy, ENERGY_PREFERENCE)?;
            // amd-pstate lists only "performance" while the performance policy
            // is on, so a list read there says nothing about the policy being
            // switched to. `require_offered_epp` checks it after the switch.
            let leaving_performance = request.governor != CpuGovernor::Performance
                && read_attr("scaling-governor", &policy.join(SCALING_GOVERNOR))?
                    == CpuGovernor::Performance.as_str();
            if epp != EnergyPreference::RawPerformance && !leaving_performance {
                validate_available_value(
                    "EPP",
                    epp.as_str(),
                    &policy.join(AVAILABLE_ENERGY_PREFERENCES),
                )?;
            }
        }
    }

    let no_turbo_path = sysfs.join(INTEL_PSTATE_NO_TURBO);
    let min_perf_path = sysfs.join(INTEL_PSTATE_MIN_PERF);
    if request.no_turbo.is_some() && !no_turbo_path.exists() {
        return Err(fail(format!("missing {}", no_turbo_path.display())));
    }
    if request.min_perf_pct.is_some() && !min_perf_path.exists() {
        return Err(fail(format!("missing {}", min_perf_path.display())));
    }

    Ok(CpuProfileContext {
        intel_pstate_hwp_active: intel_pstate_hwp_active(sysfs, &policies),
        policies,
        no_turbo_path,
        min_perf_path,
    })
}

/// The EPP check again, against the list as it stands right before the write.
fn require_offered_epp(request: CpuProfileRequest, update: &CpuWrite) -> AppResult {
    match request.epp {
        Some(epp)
            if update.path.ends_with(ENERGY_PREFERENCE)
                && epp != EnergyPreference::RawPerformance =>
        {
            validate_available_value(
                "EPP",
                epp.as_str(),
                &update.path.with_file_name(AVAILABLE_ENERGY_PREFERENCES),
            )
        }
        _ => Ok(()),
    }
}

fn require_attribute(policy: &Path, attribute: &str) -> AppResult {
    let path = policy.join(attribute);
    if path.exists() {
        Ok(())
    } else {
        Err(fail(format!("missing {attribute} in {}", policy.display())))
    }
}

fn validate_available_value(label: &str, expected: &str, path: &Path) -> AppResult {
    if !path.exists() {
        return Ok(());
    }
    let available = read_attr(&format!("available-{label}"), path)?;
    if available.split_whitespace().any(|value| value == expected) {
        Ok(())
    } else {
        Err(fail(format!(
            "{label} '{expected}' is not available according to {}",
            path.display()
        )))
    }
}

fn intel_pstate_hwp_active(sysfs: &Path, policies: &[PathBuf]) -> bool {
    !policies.is_empty()
        && read_attr("intel-pstate-status", &sysfs.join(INTEL_PSTATE_STATUS)).as_deref()
            == Ok("active")
        && policies.iter().all(|policy| {
            read_attr("scaling-driver", &policy.join(SCALING_DRIVER)).as_deref()
                == Ok("intel_pstate")
                && policy.join(ENERGY_PREFERENCE).exists()
        })
}

/// The lowest `min_perf_pct` this kernel will actually hold, measured rather
/// than estimated.
///
/// intel_pstate stores `max(requested, its own floor)` and silently rounds
/// anything lower up, so asking for 0 and reading back returns that floor
/// exactly. Verified on a PH16-71: writes of 0, 1 and 5 all read back 17, with
/// turbo both on and off.
///
/// It is measured because every way of deriving it from sysfs frequencies
/// moves with the turbo bit. `cpuinfo_max_freq` is the turbo ceiling with
/// turbo on and the base clock with it off, giving 16 or 38 on this machine
/// against a kernel floor that never moves from 17. Verifying against that
/// estimate made Quiet apply from Balanced and fail from Eco, rolling the
/// whole profile back.
///
/// `None` when this request does not set `min_perf_pct` at all, or the
/// attribute is absent; the caller then has nothing to compare and says so.
fn probe_min_perf_floor(
    request: CpuProfileRequest,
    context: &CpuProfileContext,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> AppResult<Option<u16>> {
    if request.min_perf_pct.is_none() || !context.min_perf_path.exists() {
        return Ok(None);
    }
    write("min-perf-probe", "0", &context.min_perf_path)?;
    let floor = read_attr("min-perf-probe", &context.min_perf_path)?
        .trim()
        .parse::<u16>()
        .map_err(|_| {
            fail(format!(
                "probing the min_perf_pct floor returned a non-numeric value from {}",
                context.min_perf_path.display()
            ))
        })?;
    Ok(Some(floor))
}

fn snapshot_cpu_profile(context: &CpuProfileContext) -> AppResult<CpuProfileSnapshot> {
    let policies = context
        .policies
        .iter()
        .map(|policy| {
            Ok(PolicySnapshot {
                path: policy.clone(),
                governor: read_attr("scaling-governor", &policy.join(SCALING_GOVERNOR))?,
                epp: policy
                    .join(ENERGY_PREFERENCE)
                    .exists()
                    .then(|| read_attr("epp", &policy.join(ENERGY_PREFERENCE)))
                    .transpose()?,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let no_turbo = context
        .no_turbo_path
        .exists()
        .then(|| read_attr("no-turbo", &context.no_turbo_path))
        .transpose()?;
    let min_perf_pct = context
        .min_perf_path
        .exists()
        .then(|| read_attr("min-perf", &context.min_perf_path))
        .transpose()?;
    Ok(CpuProfileSnapshot {
        policies,
        no_turbo,
        min_perf_pct,
    })
}

fn cpu_profile_writes(request: CpuProfileRequest, context: &CpuProfileContext) -> Vec<CpuWrite> {
    let mut writes = Vec::new();
    let kernel_forces_epp_zero = request.governor == CpuGovernor::Performance
        && request.epp == Some(EnergyPreference::RawPerformance)
        && context.intel_pstate_hwp_active;

    if request.governor == CpuGovernor::Performance {
        if let Some(epp) = request.epp.filter(|_| !kernel_forces_epp_zero) {
            push_policy_writes(&mut writes, context, "epp", epp.as_str(), ENERGY_PREFERENCE);
        }
        push_policy_writes(
            &mut writes,
            context,
            "scaling-governor",
            request.governor.as_str(),
            SCALING_GOVERNOR,
        );
    } else {
        // A named EPP becomes writable only after leaving the HWP maximum policy.
        push_policy_writes(
            &mut writes,
            context,
            "scaling-governor",
            request.governor.as_str(),
            SCALING_GOVERNOR,
        );
        if let Some(epp) = request.epp {
            push_policy_writes(&mut writes, context, "epp", epp.as_str(), ENERGY_PREFERENCE);
        }
    }

    if let Some(no_turbo) = request.no_turbo {
        writes.push(CpuWrite {
            label: "no-turbo",
            value: bool_str(no_turbo).into(),
            path: context.no_turbo_path.clone(),
        });
    }
    if let Some(min_perf_pct) = request.min_perf_pct {
        writes.push(CpuWrite {
            label: "min-perf",
            value: min_perf_pct.to_string(),
            path: context.min_perf_path.clone(),
        });
    }
    writes
}

fn push_policy_writes(
    writes: &mut Vec<CpuWrite>,
    context: &CpuProfileContext,
    label: &'static str,
    value: &str,
    attribute: &str,
) {
    writes.extend(context.policies.iter().map(|policy| CpuWrite {
        label,
        value: value.into(),
        path: policy.join(attribute),
    }));
}

fn verify_cpu_profile(
    request: CpuProfileRequest,
    context: &CpuProfileContext,
    min_perf_floor: Option<u16>,
) -> AppResult {
    let kernel_forces_epp_zero = request.governor == CpuGovernor::Performance
        && request.epp == Some(EnergyPreference::RawPerformance)
        && context.intel_pstate_hwp_active;
    for policy in &context.policies {
        verify_attr(request.governor.as_str(), &policy.join(SCALING_GOVERNOR))?;
        if let Some(epp) = request.epp.filter(|_| !kernel_forces_epp_zero) {
            verify_attr(epp.as_str(), &policy.join(ENERGY_PREFERENCE))?;
        }
    }
    if let Some(no_turbo) = request.no_turbo {
        verify_attr(bool_str(no_turbo), &context.no_turbo_path)?;
    }
    if let Some(min_perf_pct) = request.min_perf_pct {
        let actual = read_attr("min-perf-verification", &context.min_perf_path)?;
        let actual = actual.parse::<u16>().map_err(|_| {
            fail(format!(
                "verification returned invalid min_perf_pct '{}' from {}",
                actual,
                context.min_perf_path.display()
            ))
        })?;
        // The kernel stores `max(requested, its own floor)`, and that floor was
        // measured a moment ago by `probe_min_perf_floor` rather than derived
        // from a frequency ratio that moves with the turbo bit. So the value
        // to expect is exact, and a mismatch is a real failure again rather
        // than a mode the machine happened to arrive from.
        let expected = match min_perf_floor {
            Some(floor) => min_perf_pct.max(floor),
            // Nothing was probed, so there is no floor to reason about and the
            // only safe statement is that the kernel never stores less than
            // asked.
            None => min_perf_pct,
        };
        let satisfied = match min_perf_floor {
            Some(_) => actual == expected,
            None => actual >= expected,
        };
        if !satisfied {
            return Err(fail(format!(
                "verification failed for {}: expected '{expected}', got '{actual}'",
                context.min_perf_path.display()
            )));
        }
        if actual > min_perf_pct {
            eprintln!(
                "predator-sense-helper: min_perf_pct was clamped by the kernel from {min_perf_pct} to its floor {actual}"
            );
        }
    }
    Ok(())
}

fn verify_attr(expected: &str, path: &Path) -> AppResult {
    let actual = read_attr("profile-verification", path)?;
    if actual == expected {
        Ok(())
    } else {
        Err(fail(format!(
            "verification failed for {}: expected '{expected}', got '{actual}'",
            path.display()
        )))
    }
}

fn rollback_error(
    original: String,
    context: &CpuProfileContext,
    snapshot: &CpuProfileSnapshot,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> String {
    match rollback_cpu_profile(context, snapshot, write) {
        Ok(()) => format!("{original}; rolling back CPU profile succeeded"),
        Err(rollback) => {
            format!("{original}; rolling back CPU profile was incomplete: {rollback}")
        }
    }
}

fn rollback_cpu_profile(
    context: &CpuProfileContext,
    snapshot: &CpuProfileSnapshot,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> AppResult {
    let mut errors = Vec::new();
    for policy in &snapshot.policies {
        collect_rollback_error(
            &mut errors,
            write(
                "rollback-scaling-governor",
                &policy.governor,
                &policy.path.join(SCALING_GOVERNOR),
            ),
        );
        if !(context.intel_pstate_hwp_active
            && policy.governor == CpuGovernor::Performance.as_str())
        {
            if let Some(epp) = &policy.epp {
                collect_rollback_error(
                    &mut errors,
                    write("rollback-epp", epp, &policy.path.join(ENERGY_PREFERENCE)),
                );
            }
        }
    }
    if let Some(no_turbo) = &snapshot.no_turbo {
        collect_rollback_error(
            &mut errors,
            write("rollback-no-turbo", no_turbo, &context.no_turbo_path),
        );
    }
    if let Some(min_perf_pct) = &snapshot.min_perf_pct {
        collect_rollback_error(
            &mut errors,
            write("rollback-min-perf", min_perf_pct, &context.min_perf_path),
        );
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn collect_rollback_error(errors: &mut Vec<String>, result: AppResult) {
    if let Err(error) = result {
        errors.push(error);
    }
}

fn ec_write_fan_preset(ec: &Path, preset: FanPreset) -> AppResult {
    ec_write_many(ec, &preset.ec_values())
}

/// hwmon's `pwmN_enable` directory when this build/kernel exposes it
/// (kernel >= 6.14 + `ACER_CAP_PWM` - see facer.c's `acer_wmi_hwmon_write`,
/// which backs it with `WMID_gaming_set_fan_behavior`/`WMID_gaming_get_fan_
/// behavior`, real WMI methods the EC firmware validates). `None` on older
/// kernels/facer builds without hwmon PWM support at all.
fn hwmon_fan_enable_dir(sysfs: &Path) -> Option<PathBuf> {
    let hwmon = acer_hwmon(sysfs)?;
    hwmon
        .join(PwmAttribute::CpuEnable.file_name())
        .exists()
        .then_some(hwmon)
}

/// Sets the CPU+GPU fan preset. Prefers the WMI-backed hwmon path over a raw
/// EC register write: `ec_write_fan_preset` pokes `CpuFanMode`/`GpuFanMode`
/// (offsets 0x21/0x22) with hardcoded magic values from one EC generation,
/// with no firmware validation - the official Windows app never does this,
/// it always goes through the equivalent WMI method (confirmed by
/// decompiling `PSSvc.exe`/`PSAdminAgent.exe`). Falls back to the EC write
/// only where hwmon PWM isn't exposed at all.
fn set_fan_preset(ec: &Path, sysfs: &Path, preset: FanPreset) -> AppResult {
    if let Some(hwmon) = hwmon_fan_enable_dir(sysfs) {
        // pwm_enable: 0=full speed/turbo, 1=custom (per-fan %), 2=automatic
        // - see facer.c's acer_wmi_hwmon_write. "Custom" has no equivalent
        // FanPreset variant; only Auto/Maximum are ever requested here.
        let value = match preset {
            FanPreset::Automatic => "2",
            FanPreset::Maximum => "0",
        };
        write_attr(
            "pwm1_enable",
            value,
            &hwmon.join(PwmAttribute::CpuEnable.file_name()),
        )?;
        write_attr(
            "pwm2_enable",
            value,
            &hwmon.join(PwmAttribute::GpuEnable.file_name()),
        )?;
        return Ok(());
    }
    ec_write_fan_preset(ec, preset)
}

/// Symmetric with `set_fan_preset`: reads back through the same hwmon path
/// when available, so a preset set via WMI is never misreported by reading
/// a raw EC register that path may not update the same way.
fn read_fan_preset(ec: &Path, sysfs: &Path) -> AppResult<Option<FanPreset>> {
    if let Some(hwmon) = hwmon_fan_enable_dir(sysfs) {
        let value = read_attr(
            "pwm-enable",
            &hwmon.join(PwmAttribute::CpuEnable.file_name()),
        )?;
        return Ok(match value.trim() {
            "2" => Some(FanPreset::Automatic),
            "0" => Some(FanPreset::Maximum),
            _ => None, // "1" = Custom (per-fan %), not a preset FanPreset models
        });
    }
    Ok(FanPreset::from_cpu_register(ec_read(
        ec,
        EcRegister::CpuFanMode,
    )?))
}

fn ec_bool_write(value: &str, ec: &Path, register: EcRegister) -> AppResult {
    let enabled = parse_bool(value)?;
    ec_write_many(ec, &[(register, u8::from(enabled))])
}

fn ec_print(ec: &Path, register: EcRegister) -> AppResult {
    println!("{}", ec_read(ec, register)?);
    Ok(())
}

fn ec_write_many(path: &Path, values: &[(EcRegister, u8)]) -> AppResult {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| fail(format!("cannot open {}: {error}", path.display())))?;
    for (register, value) in values {
        let offset = register.offset();
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.write_all(&[*value]))
            .map_err(|error| fail(format!("cannot write EC offset 0x{offset:02x}: {error}")))?;
    }
    Ok(())
}

fn ec_read(path: &Path, register: EcRegister) -> AppResult<u8> {
    let mut file = File::open(path)
        .map_err(|error| fail(format!("cannot open {}: {error}", path.display())))?;
    let mut value = [0u8; 1];
    let offset = register.offset();
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut value))
        .map_err(|error| fail(format!("cannot read EC offset 0x{offset:02x}: {error}")))?;
    Ok(value[0])
}

/// The battery charge threshold to write, or a diagnosable error when this
/// machine caps its charge some other way (or not at all).
/// The health-mode control, whichever driver exposes it.
///
/// `acer-wmi-battery` names it `health_mode` and Linuwu-Sense names it
/// `battery_limiter`, but both issue the same firmware call, so either will do
/// and a machine needs only one of them.
fn health_mode(sysfs: &Path) -> AppResult<PathBuf> {
    battery::health_mode_control(sysfs).ok_or_else(|| {
        fail(format!(
            "no usable battery health-mode control found under {}",
            sysfs.display()
        ))
    })
}

fn battery_threshold(sysfs: &Path) -> AppResult<PathBuf> {
    battery::charge_limit(sysfs).ok_or_else(|| {
        fail(format!(
            "no battery {} attribute found under {}",
            battery::CHARGE_LIMIT_ATTRIBUTE,
            sysfs.join(battery::POWER_SUPPLY_CLASS).display()
        ))
    })
}

fn acer_hwmon(sysfs: &Path) -> Option<PathBuf> {
    fs::read_dir(sysfs.join(HWMON_CLASS))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            read_attr("hwmon-name", &path.join("name"))
                .map(|name| name == ACER_HWMON_NAME)
                .unwrap_or(false)
                && path.join(PwmAttribute::Cpu.file_name()).exists()
        })
}

fn pwm_write(value: &str, sysfs: &Path, attribute: PwmAttribute) -> AppResult {
    let (min, max) = attribute.range();
    parse_u16(attribute.file_name(), value, min, max)?;
    let hwmon = acer_hwmon(sysfs).ok_or_else(|| fail("Acer PWM hwmon not found"))?;
    write_attr(
        attribute.file_name(),
        value,
        &hwmon.join(attribute.file_name()),
    )
}

fn pwm_read(sysfs: &Path, attribute: PwmAttribute) -> AppResult {
    let hwmon = acer_hwmon(sysfs).ok_or_else(|| fail("Acer PWM hwmon not found"))?;
    println!(
        "{}",
        read_attr(attribute.file_name(), &hwmon.join(attribute.file_name()))?
    );
    Ok(())
}

fn reapply_battery(sysfs: &Path, home: &Path) -> AppResult {
    reapply_battery_with(sysfs, home, &mut write_attr)
}

fn reapply_battery_with(
    sysfs: &Path,
    home: &Path,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> AppResult {
    if !home.is_absolute() {
        return Err(fail("USER_HOME must be an absolute path"));
    }
    let config_path = home.join(USER_CONFIG);
    let Ok(data) = fs::read(&config_path) else {
        return Ok(());
    };
    let config: PersistedBatteryConfig = serde_json::from_slice(&data)
        .map_err(|error| fail(format!("invalid {}: {error}", config_path.display())))?;

    let settings = [
        BatteryReapplySetting {
            enabled: config.battery_limiter,
            label: "battery-limit",
            value: BATTERY_LIMIT_ENABLED,
            attribute: battery::charge_limit(sysfs),
        },
        BatteryReapplySetting {
            enabled: config.battery_health_mode,
            label: "battery-health",
            value: bool_str(true),
            attribute: battery::health_mode_control(sysfs),
        },
    ];
    let mut errors = Vec::new();
    for setting in settings.into_iter().filter(|setting| setting.enabled) {
        // A setting the running kernel does not expose is not a boot failure:
        // the persisted config is shared by both mechanisms and most machines
        // only have one of them.
        match setting.attribute {
            Some(attribute) if attribute.exists() => {
                if let Err(error) = write(setting.label, setting.value, &attribute) {
                    errors.push(error);
                }
            }
            Some(attribute) => eprintln!(
                "predator-sense-helper: skipping unavailable {} attribute {}",
                setting.label,
                attribute.display()
            ),
            None => eprintln!(
                "predator-sense-helper: skipping {}: this machine exposes no battery {}",
                setting.label,
                battery::CHARGE_LIMIT_ATTRIBUTE
            ),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Puts the firmware back on the thermal profile the user last chose.
///
/// The firmware does not keep it: on a PHN16-73 every power cycle lands on
/// index 2, its weakest setting (45 W sustained *and* burst), which it then
/// refuses to be set back to. Without this the machine quietly boots slower
/// than the user left it, every time.
fn reapply_thermal(sysfs: &Path, home: &Path) -> AppResult {
    reapply_thermal_with(sysfs, home, &mut write_attr)
}

fn reapply_thermal_with(
    sysfs: &Path,
    home: &Path,
    write: &mut impl FnMut(&str, &str, &Path) -> AppResult,
) -> AppResult {
    if !home.is_absolute() {
        return Err(fail("USER_HOME must be an absolute path"));
    }
    // `$HOME/.config` and not the user's XDG_CONFIG_HOME, because root at boot
    // cannot read that user's environment to find out where it points. This is
    // why the writers deliberately anchor this one file here too - see
    // thermal_profile::last_profile_path - so a user who moved their config
    // still gets the profile restored instead of silently losing it.
    let recorded = thermal_profile::last_profile_path_under(&home.join(".config"));
    let Some(index) = thermal_profile::remembered(&recorded) else {
        return Ok(());
    };

    let attribute = sysfs.join(thermal_profile::SYSFS_INDEX);
    if !attribute.exists() {
        // facer.ko absent or a machine without the interface. Not a failure:
        // the recorded index simply has nowhere to go.
        return Ok(());
    }

    // The firmware validates the index itself, but checking the live bitmask
    // first turns "BIOS update dropped this profile" into a clear message
    // rather than an EINVAL from a boot service nobody is watching.
    let supported = fs::read_to_string(sysfs.join(thermal_profile::SYSFS_SUPPORTED))
        .ok()
        .as_deref()
        .and_then(thermal_profile::parse_mask)
        .map(thermal_profile::indices_from_mask)
        .unwrap_or_default();
    if !supported.is_empty() && !supported.contains(&index) {
        return Err(fail(format!(
            "recorded thermal profile {index} is not supported by this firmware ({supported:?})"
        )));
    }

    write("thermal-profile", &index.to_string(), &attribute)
}

/// Longest an external tool may take. `nvidia-smi` against a dGPU parked in
/// RTD3 can block inside the driver for good (issue #79); without a limit the
/// helper never answers and the GUI waiting on it goes down with it.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(8);

/// Marks a timeout in the message so a caller can tell "the tool refused" from
/// "the tool never answered" and stop piling more calls onto a stuck driver.
const TIMED_OUT_MARKER: &str = "did not answer within";

fn command(name: &str, args: &[&str]) -> AppResult {
    let output = bounded::output_with_timeout(Command::new(name).args(args), COMMAND_TIMEOUT)
        .map_err(|error| match error {
            bounded::RunError::TimedOut => fail(format!(
                "{name} {TIMED_OUT_MARKER} {}s; the GPU driver looks stuck, so GPU control is unavailable",
                COMMAND_TIMEOUT.as_secs()
            )),
            bounded::RunError::Io(error) => fail(format!("cannot execute {name}: {error}")),
        })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(fail(format!("{name} failed: {}", detail.trim())));
    }
    // nvidia-smi exits 0 even when it refuses a change (e.g. a vBIOS-locked
    // power limit): it prints "... is not supported ..." to stdout and
    // "treats it as a warning" instead of failing the process. Without this
    // check a refused write reads as success to every caller.
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.to_lowercase().contains("not supported") {
        return Err(fail(format!("{name}: {}", stdout.trim())));
    }
    Ok(())
}

/// Whether this helper process has already asked for persistence mode: once
/// per process, so a privileged session runs `nvidia-smi -pm 1` at its first
/// GPU power change and not again at every mode switch (each run is 28 to
/// 50 ms of a full NVML start, measured on a PH16-71, where persistence was
/// already on).
static PERSISTENCE_ASKED: AtomicBool = AtomicBool::new(false);

fn set_gpu_power_limit(
    watts: u16,
    persistence_asked: &AtomicBool,
    mut execute: impl FnMut(&str, &[&str]) -> AppResult,
) -> AppResult {
    // Persistence mode is best effort, but a tool that did not answer at all
    // would only hang the next call the same way. A timeout leaves it to be
    // asked again next time.
    if !persistence_asked.load(Ordering::SeqCst) {
        match execute(external::NVIDIA_SMI, &["-pm", "1"]) {
            Err(error) if error.to_string().contains(TIMED_OUT_MARKER) => return Err(error),
            _ => persistence_asked.store(true, Ordering::SeqCst),
        }
    }
    let watts = watts.to_string();
    let result = execute(external::NVIDIA_SMI, &["-pl", watts.as_str()]);
    if result.is_err() {
        // Persistence mode resets with the driver: after a module reload in a
        // long session, the next change asks for it again.
        persistence_asked.store(false, Ordering::SeqCst);
    }
    result
}

/// `sysfs`'s real parent, in production and in every test fixture alike:
/// production passes `/sys` (`path::REAL_SYSFS`), whose parent is `/` itself;
/// a test fixture lays out `<tmp>/sys` next to `<tmp>/etc` and `<tmp>/boot`,
/// mirroring a real root's own layout. This exists only so the GRUB actions
/// can resolve `etc/default/grub` and `boot/grub*` without threading a
/// second fixture-root parameter through every other action, which only
/// ever needed `/sys`.
///
/// Lexical (`Path::parent`), not `.join("..")`: the latter leaves a literal
/// `..` component in every path built from it, which would show up verbatim
/// in `GRUB_BACKGROUND`'s value - harmless to GRUB's own path resolution,
/// but a needless wart in a file a person may go read. Purely string
/// manipulation either way - `sysfs` need not exist on disk for this.
fn grub_fs_root(sysfs: &Path) -> PathBuf {
    sysfs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Where GRUB lives on this system and how to regenerate it - discovered at
/// call time rather than assumed, since both the config path and the
/// generator's name vary by distro (Debian/Arch vs. Fedora/RHEL/openSUSE).
struct GrubLayout {
    cfg_path: PathBuf,
    program: &'static str,
    args: Vec<String>,
}

/// `command_exists` is injected (real `crate::process::command_exists` in
/// production) so tests can simulate any of the three generators being
/// present without depending on what is actually installed on the machine
/// running the test suite.
fn detect_grub(root: &Path, command_exists: impl Fn(&str) -> bool) -> AppResult<GrubLayout> {
    let cfg_path = path::GRUB_CFG_CANDIDATES
        .iter()
        .copied()
        .map(|candidate| root.join(candidate))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            fail("GRUB not detected on this system (no grub.cfg under /boot/grub or /boot/grub2)")
        })?;
    // update-grub already knows its own output path; the two -mkconfig
    // generators need it spelled out with -o.
    if command_exists(external::UPDATE_GRUB) {
        return Ok(GrubLayout {
            cfg_path,
            program: external::UPDATE_GRUB,
            args: Vec::new(),
        });
    }
    let cfg_str = cfg_path.to_string_lossy().into_owned();
    if command_exists(external::GRUB2_MKCONFIG) {
        return Ok(GrubLayout {
            cfg_path,
            program: external::GRUB2_MKCONFIG,
            args: vec!["-o".to_string(), cfg_str],
        });
    }
    if command_exists(external::GRUB_MKCONFIG) {
        return Ok(GrubLayout {
            cfg_path,
            program: external::GRUB_MKCONFIG,
            args: vec!["-o".to_string(), cfg_str],
        });
    }
    Err(fail(
        "GRUB config generator not found (checked update-grub, grub2-mkconfig, grub-mkconfig)",
    ))
}

/// Strips any `GRUB_BACKGROUND=` line - commented out or not - whose value
/// contains `marker`, leaving every other line untouched and in order. Never
/// touches a `GRUB_BACKGROUND` set to anything else: that is the whole
/// reason this checks the value, not just the key, before removing a line.
fn strip_managed_background_line(content: &str, marker: &str) -> String {
    let mut result: String = content
        .lines()
        .filter(|line| {
            let unindented = line.trim_start().trim_start_matches('#').trim_start();
            !(unindented.starts_with("GRUB_BACKGROUND=") && line.contains(marker))
        })
        .collect::<Vec<_>>()
        .join("\n");
    result.push('\n');
    result
}

fn upsert_background_line(content: &str, marker: &str, splash_path: &str) -> String {
    let mut updated = strip_managed_background_line(content, marker);
    updated.push_str(&format!("GRUB_BACKGROUND=\"{splash_path}\"\n"));
    updated
}

fn grub_splash_apply(ext: &str, payload_base64: &str, sysfs: &Path) -> AppResult {
    grub_splash_apply_with(ext, payload_base64, sysfs, command_exists, command)
}

/// `regen` is injected the same way `set_gpu_power_limit` injects its own
/// command execution above, so the whole apply flow - including the
/// post-generation content check - can be tested without a real GRUB
/// installation to shell out to.
fn grub_splash_apply_with(
    ext: &str,
    payload_base64: &str,
    sysfs: &Path,
    command_exists: impl Fn(&str) -> bool,
    mut regen: impl FnMut(&str, &[&str]) -> AppResult,
) -> AppResult {
    // Exact match against the shared list only - this also doubles as the
    // entire sanitization the staged filename's extension needs, no
    // separators or `..`, nothing but one of these literals reaches a path.
    if !grub_splash::EXTENSIONS.contains(&ext) {
        return Err(fail(format!(
            "grub-splash-apply: unsupported image extension '{ext}'"
        )));
    }
    // Bounded before decoding - base64 runs ~4/3 the size of its decoded
    // form - so an oversized payload is rejected without ever allocating the
    // decoded buffer for it.
    if payload_base64.len() > grub_splash::MAX_IMAGE_BYTES * 4 / 3 + 4 {
        return Err(fail("grub-splash-apply: image too large"));
    }
    let image = base64_lite::decode(payload_base64)
        .ok_or_else(|| fail("grub-splash-apply: malformed image payload"))?;
    if image.is_empty() || image.len() > grub_splash::MAX_IMAGE_BYTES {
        return Err(fail("grub-splash-apply: image too large or empty"));
    }

    let root = grub_fs_root(sysfs);
    let layout = detect_grub(&root, command_exists)?;
    let grub_dir = layout
        .cfg_path
        .parent()
        .ok_or_else(|| fail("grub-splash-apply: grub.cfg has no parent directory"))?;
    let splash_path = grub_dir.join(format!("{}.{ext}", grub_splash::MARKER));

    let defaults_path = root.join(path::GRUB_DEFAULTS);
    let previous_defaults = fs::read_to_string(&defaults_path)
        .map_err(|error| fail(format!("cannot read {}: {error}", defaults_path.display())))?;

    // One-time safety net, never overwritten again: whatever this file
    // looked like before this app ever touched it.
    let backup_path = root.join(path::GRUB_DEFAULTS_BACKUP);
    if !backup_path.exists() {
        fs::write(&backup_path, &previous_defaults).map_err(|error| {
            fail(format!(
                "cannot write safety backup {}: {error}",
                backup_path.display()
            ))
        })?;
    }

    fs::write(&splash_path, &image)
        .map_err(|error| fail(format!("cannot write {}: {error}", splash_path.display())))?;

    let splash_path_str = splash_path.to_string_lossy().into_owned();
    let new_defaults =
        upsert_background_line(&previous_defaults, grub_splash::MARKER, &splash_path_str);
    fs::write(&defaults_path, &new_defaults)
        .map_err(|error| fail(format!("cannot write {}: {error}", defaults_path.display())))?;

    let arg_refs: Vec<&str> = layout.args.iter().map(String::as_str).collect();
    if let Err(error) = regen(layout.program, &arg_refs) {
        // Regeneration itself failed: update-grub/grub-mkconfig only replace
        // grub.cfg on success, so the running system's boot menu was never
        // touched either way - but leaving /etc/default/grub edited for a
        // change that never took effect would only confuse the next run, so
        // put it back exactly as found.
        let _ = fs::write(&defaults_path, &previous_defaults);
        let _ = fs::remove_file(&splash_path);
        return Err(error);
    }

    let generated = fs::read_to_string(&layout.cfg_path).unwrap_or_default();
    if !generated.contains(&splash_path_str) {
        return Err(fail(format!(
            "grub.cfg was regenerated but does not reference the splash image - this GRUB build may be missing image support ({})",
            splash_path.display()
        )));
    }
    Ok(())
}

fn grub_splash_reset(sysfs: &Path) -> AppResult {
    grub_splash_reset_with(sysfs, command_exists, command)
}

fn grub_splash_reset_with(
    sysfs: &Path,
    command_exists: impl Fn(&str) -> bool,
    mut regen: impl FnMut(&str, &[&str]) -> AppResult,
) -> AppResult {
    let root = grub_fs_root(sysfs);
    let defaults_path = root.join(path::GRUB_DEFAULTS);
    let mut changed = false;

    if let Ok(previous) = fs::read_to_string(&defaults_path) {
        let stripped = strip_managed_background_line(&previous, grub_splash::MARKER);
        if stripped != previous {
            fs::write(&defaults_path, &stripped).map_err(|error| {
                fail(format!("cannot write {}: {error}", defaults_path.display()))
            })?;
            changed = true;
        }
    }

    let layout = detect_grub(&root, command_exists).ok();
    if let Some(layout) = &layout {
        if let Some(grub_dir) = layout.cfg_path.parent() {
            for ext in grub_splash::EXTENSIONS {
                let candidate = grub_dir.join(format!("{}.{ext}", grub_splash::MARKER));
                if candidate.exists() {
                    let _ = fs::remove_file(&candidate);
                    changed = true;
                }
            }
        }
    }

    if !changed {
        // Nothing this app ever applied - regenerating grub.cfg for no
        // reason would just be noise (and a needless prompt for anyone
        // watching the privileged session run).
        return Ok(());
    }
    let Some(layout) = layout else {
        // The defaults line was stripped but GRUB itself is not detected -
        // there is nothing left to regenerate.
        return Ok(());
    };
    let arg_refs: Vec<&str> = layout.args.iter().map(String::as_str).collect();
    regen(layout.program, &arg_refs)
}

#[cfg(test)]
mod tests {
    /// Fixtures write the in-tree driver's attribute; `health_mode_control`
    /// accepts either backend, and this is the one a stock machine has.
    const BATTERY_HEALTH: &str = battery::WMI_HEALTH_MODE;
    use super::*;
    use tempfile::TempDir;

    fn write(root: &Path, relative: &str, value: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{value}\n")).unwrap();
    }

    fn policy(root: &Path, index: u8, driver: &str, epp: bool) {
        let base = format!("devices/system/cpu/cpufreq/policy{index}");
        write(root, &format!("{base}/scaling_driver"), driver);
        write(root, &format!("{base}/scaling_governor"), "powersave");
        write(
            root,
            &format!("{base}/scaling_available_governors"),
            "performance powersave",
        );
        if epp {
            write(
                root,
                &format!("{base}/energy_performance_preference"),
                "balance_performance",
            );
            write(
                root,
                &format!("{base}/energy_performance_available_preferences"),
                "default performance balance_performance balance_power power",
            );
        }
    }

    fn intel_controls(root: &Path, status: &str, no_turbo: bool, min_perf_pct: u16) {
        write(root, INTEL_PSTATE_STATUS, status);
        write(root, INTEL_PSTATE_NO_TURBO, bool_str(no_turbo));
        write(root, INTEL_PSTATE_MIN_PERF, &min_perf_pct.to_string());
    }

    fn read(root: &Path, relative: &str) -> String {
        fs::read_to_string(root.join(relative))
            .unwrap()
            .trim()
            .into()
    }

    /// A `power_supply` battery device, with a charge ceiling only when the
    /// modelled machine exposes one. Returns the device directory.
    fn battery_device(root: &Path, name: &str, threshold: Option<&str>) -> PathBuf {
        let relative = format!("{}/{name}", battery::POWER_SUPPLY_CLASS);
        write(root, &format!("{relative}/type"), "Battery");
        if let Some(threshold) = threshold {
            write(
                root,
                &format!("{relative}/{}", battery::CHARGE_LIMIT_ATTRIBUTE),
                threshold,
            );
        }
        root.join(relative)
    }

    #[test]
    fn writes_a_validated_governor_to_every_cpu_policy() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "acpi-cpufreq", false);
        policy(fixture.path(), 1, "acpi-cpufreq", false);
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[
                HelperAction::SetGovernor.as_str().into(),
                CpuGovernor::Performance.as_str().into(),
            ],
            fixture.path(),
            &ec,
        )
        .unwrap();

        for index in 0..=1 {
            assert_eq!(
                read(
                    fixture.path(),
                    &format!("devices/system/cpu/cpufreq/policy{index}/scaling_governor")
                ),
                CpuGovernor::Performance.as_str()
            );
        }
    }

    #[test]
    fn rejects_untrusted_values_before_writing() {
        assert!(CpuGovernor::parse("performance;reboot").is_none());
        assert!(EnergyPreference::parse("performance;reboot").is_none());
        assert!(parse_bool("yes").is_err());
        assert!(parse_u16("pwm", "256", hardware::PWM_MIN, hardware::PWM_MAX).is_err());
    }

    #[test]
    fn applies_hwp_performance_turbo_and_balanced_as_atomic_profiles() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        policy(fixture.path(), 1, "intel_pstate", true);
        intel_controls(fixture.path(), "active", false, 17);

        let performance = CpuProfileRequest {
            governor: CpuGovernor::Powersave,
            epp: Some(EnergyPreference::Performance),
            no_turbo: Some(false),
            min_perf_pct: Some(50),
        };
        apply_cpu_profile(fixture.path(), performance).unwrap();
        for index in 0..=1 {
            let base = format!("devices/system/cpu/cpufreq/policy{index}");
            assert_eq!(
                read(fixture.path(), &format!("{base}/{SCALING_GOVERNOR}")),
                "powersave"
            );
            assert_eq!(
                read(fixture.path(), &format!("{base}/{ENERGY_PREFERENCE}")),
                "performance"
            );
        }
        assert_eq!(read(fixture.path(), INTEL_PSTATE_MIN_PERF), "50");

        let turbo = CpuProfileRequest {
            governor: CpuGovernor::Performance,
            epp: Some(EnergyPreference::RawPerformance),
            no_turbo: Some(false),
            min_perf_pct: Some(100),
        };
        apply_cpu_profile(fixture.path(), turbo).unwrap();
        for index in 0..=1 {
            let base = format!("devices/system/cpu/cpufreq/policy{index}");
            assert_eq!(
                read(fixture.path(), &format!("{base}/{SCALING_GOVERNOR}")),
                "performance"
            );
            // Plain fixture files do not emulate the kernel's forced raw EPP 0.
            assert_eq!(
                read(fixture.path(), &format!("{base}/{ENERGY_PREFERENCE}")),
                "performance"
            );
        }
        assert_eq!(read(fixture.path(), INTEL_PSTATE_MIN_PERF), "100");

        let balanced = CpuProfileRequest {
            governor: CpuGovernor::Powersave,
            epp: Some(EnergyPreference::BalancePerformance),
            no_turbo: Some(false),
            min_perf_pct: Some(17),
        };
        apply_cpu_profile(fixture.path(), balanced).unwrap();
        for index in 0..=1 {
            let base = format!("devices/system/cpu/cpufreq/policy{index}");
            assert_eq!(
                read(fixture.path(), &format!("{base}/{SCALING_GOVERNOR}")),
                "powersave"
            );
            assert_eq!(
                read(fixture.path(), &format!("{base}/{ENERGY_PREFERENCE}")),
                "balance_performance"
            );
        }
    }

    #[test]
    fn generic_cpufreq_accepts_explicitly_skipped_optional_controls() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "acpi-cpufreq", false);
        let request = CpuProfileRequest::parse(&[
            CpuGovernor::Performance.as_str().into(),
            OPTIONAL_VALUE_SKIP.into(),
            OPTIONAL_VALUE_SKIP.into(),
            OPTIONAL_VALUE_SKIP.into(),
        ])
        .unwrap();

        apply_cpu_profile(fixture.path(), request).unwrap();
        assert_eq!(
            read(
                fixture.path(),
                "devices/system/cpu/cpufreq/policy0/scaling_governor"
            ),
            "performance"
        );
    }

    #[test]
    fn rolls_back_every_policy_when_a_later_write_fails() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        policy(fixture.path(), 1, "intel_pstate", true);
        intel_controls(fixture.path(), "active", false, 17);
        let request = CpuProfileRequest {
            governor: CpuGovernor::Performance,
            epp: Some(EnergyPreference::RawPerformance),
            no_turbo: Some(false),
            min_perf_pct: Some(100),
        };
        let failing_path = fixture
            .path()
            .join("devices/system/cpu/cpufreq/policy1/scaling_governor");
        let mut failed_once = false;
        let error = apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if !failed_once && path == failing_path && value == CpuGovernor::Performance.as_str() {
                failed_once = true;
                Err(fail(format!(
                    "{label}: injected failure at {}",
                    path.display()
                )))
            } else {
                write_attr(label, value, path)
            }
        })
        .unwrap_err();

        assert!(error.contains("policy1/scaling_governor"));
        assert!(error.contains("rolling back CPU profile succeeded"));
        for index in 0..=1 {
            let base = format!("devices/system/cpu/cpufreq/policy{index}");
            assert_eq!(
                read(fixture.path(), &format!("{base}/{SCALING_GOVERNOR}")),
                "powersave"
            );
            assert_eq!(
                read(fixture.path(), &format!("{base}/{ENERGY_PREFERENCE}")),
                "balance_performance"
            );
        }
        assert_eq!(read(fixture.path(), INTEL_PSTATE_MIN_PERF), "17");
    }

    const AMD_PREFERENCES: &str = "default performance balance_performance balance_power power";

    /// amd-pstate in active mode: while the performance policy is on, the list
    /// of preferences holds only "performance", any other write is EBUSY and
    /// the preference itself is forced to "performance".
    fn amd_pstate_write(label: &str, value: &str, path: &Path) -> AppResult {
        let policy = path.parent().unwrap();
        let file = path.file_name().and_then(|name| name.to_str());
        if file == Some(ENERGY_PREFERENCE)
            && value != "performance"
            && read_attr(label, &policy.join(SCALING_GOVERNOR))? == "performance"
        {
            return Err(fail(format!("{label}: Device or resource busy")));
        }
        write_attr(label, value, path)?;
        if file == Some(SCALING_GOVERNOR) {
            let offered = if value == "performance" {
                write_attr(label, "performance", &policy.join(ENERGY_PREFERENCE))?;
                "performance"
            } else {
                AMD_PREFERENCES
            };
            write_attr(label, offered, &policy.join(AVAILABLE_ENERGY_PREFERENCES))?;
        }
        Ok(())
    }

    /// Two amd-pstate policies left in the performance policy.
    fn amd_in_performance(root: &Path) {
        for index in 0..=1 {
            policy(root, index, "amd-pstate-epp", true);
            let governor = root.join(format!(
                "devices/system/cpu/cpufreq/policy{index}/{SCALING_GOVERNOR}"
            ));
            amd_pstate_write("setup", "performance", &governor).unwrap();
        }
    }

    fn assert_policies(root: &Path, governor: &str, epp: &str) {
        for index in 0..=1 {
            let base = format!("devices/system/cpu/cpufreq/policy{index}");
            assert_eq!(read(root, &format!("{base}/{SCALING_GOVERNOR}")), governor);
            assert_eq!(read(root, &format!("{base}/{ENERGY_PREFERENCE}")), epp);
        }
    }

    fn cpu_request(governor: CpuGovernor, epp: EnergyPreference) -> CpuProfileRequest {
        CpuProfileRequest {
            governor,
            epp: Some(epp),
            no_turbo: None,
            min_perf_pct: None,
        }
    }

    /// Issue #114: Balanced could not be reached from Performance, because the
    /// EPP was checked against the list of the policy being left.
    #[test]
    fn amd_pstate_leaves_the_performance_policy_and_comes_back() {
        let fixture = TempDir::new().unwrap();
        amd_in_performance(fixture.path());
        let balanced = cpu_request(CpuGovernor::Powersave, EnergyPreference::BalancePerformance);
        let performance = cpu_request(CpuGovernor::Performance, EnergyPreference::Performance);

        for _ in 0..2 {
            apply_cpu_profile_with(fixture.path(), balanced, &mut amd_pstate_write).unwrap();
            assert_policies(fixture.path(), "powersave", "balance_performance");
            apply_cpu_profile_with(fixture.path(), performance, &mut amd_pstate_write).unwrap();
            assert_policies(fixture.path(), "performance", "performance");
        }
    }

    #[test]
    fn an_epp_still_missing_after_the_governor_switch_is_not_written() {
        let fixture = TempDir::new().unwrap();
        amd_in_performance(fixture.path());
        let request = cpu_request(CpuGovernor::Powersave, EnergyPreference::Power);
        let mut epp_writes = Vec::new();

        let error = apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if path.ends_with(ENERGY_PREFERENCE) {
                epp_writes.push(value.to_string());
            }
            amd_pstate_write(label, value, path)?;
            // A kernel whose powersave list has no "power".
            if path.ends_with(SCALING_GOVERNOR) && value == "powersave" {
                let list = path.with_file_name(AVAILABLE_ENERGY_PREFERENCES);
                write_attr(label, "performance balance_performance", &list)?;
            }
            Ok(())
        })
        .unwrap_err();

        assert!(error.contains("EPP 'power' is not available"), "{error}");
        assert!(
            error.contains("rolling back CPU profile succeeded"),
            "{error}"
        );
        assert!(!epp_writes.contains(&"power".to_string()));
        assert_policies(fixture.path(), "performance", "performance");
    }

    #[test]
    fn an_unavailable_epp_is_rejected_before_any_write_outside_performance() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "amd-pstate-epp", true);
        write(
            fixture.path(),
            "devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
            "performance",
        );
        let request = cpu_request(CpuGovernor::Powersave, EnergyPreference::Power);

        let error = apply_cpu_profile_with(fixture.path(), request, &mut |_, _, path| {
            panic!("wrote {}", path.display())
        })
        .unwrap_err();

        assert!(error.contains("EPP 'power' is not available"), "{error}");
    }

    #[test]
    fn preflight_rejects_an_incomplete_epp_backend_before_any_write() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        policy(fixture.path(), 1, "intel_pstate", false);
        intel_controls(fixture.path(), "active", false, 17);
        let request = CpuProfileRequest {
            governor: CpuGovernor::Performance,
            epp: Some(EnergyPreference::Performance),
            no_turbo: Some(false),
            min_perf_pct: Some(50),
        };

        let error = apply_cpu_profile(fixture.path(), request).unwrap_err();
        assert!(error.contains("policy1"));
        assert_eq!(
            read(
                fixture.path(),
                "devices/system/cpu/cpufreq/policy0/scaling_governor"
            ),
            "powersave"
        );
    }

    /// The kernel stores `max(requested, its own floor)`, so a readback above
    /// the request is that clamp and is accepted, while one below it cannot be
    /// anything but a failed write.
    ///
    /// This deliberately no longer rejects a write that silently did nothing
    /// and left a stale value above the request: telling that apart from a
    /// genuine clamp needs the kernel's real floor, and every way of guessing
    /// it from `cpuinfo_max_freq` moves with the turbo bit, which is what made
    /// Quiet unreachable from Eco. The governor, EPP and
    /// no_turbo written in the same transaction are still compared exactly, so
    /// a write failing for a real reason is still caught.
    #[test]
    fn accepts_the_kernel_clamp_but_never_a_value_below_the_request() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        intel_controls(fixture.path(), "active", false, 17);
        write(
            fixture.path(),
            "devices/system/cpu/cpufreq/policy0/cpuinfo_min_freq",
            "800000",
        );
        write(
            fixture.path(),
            "devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq",
            "4700000",
        );
        let request = CpuProfileRequest {
            governor: CpuGovernor::Powersave,
            epp: Some(EnergyPreference::Power),
            no_turbo: Some(true),
            min_perf_pct: Some(10),
        };
        // A faithful kernel: it stores max(requested, its own floor of 17) for
        // every write, the helper's probe included, rather than reacting to
        // one magic value. The probe is what makes that floor knowable.
        apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if path == fixture.path().join(INTEL_PSTATE_MIN_PERF) {
                let asked = value.parse::<u16>().unwrap_or(0);
                return write_attr(label, &asked.max(17).to_string(), path);
            }
            write_attr(label, value, path)
        })
        .unwrap();
        assert_eq!(read(fixture.path(), INTEL_PSTATE_MIN_PERF), "17");

        // A readback below the request is the one thing the kernel will never
        // produce, so it still fails and still rolls back.
        let error = apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if path == fixture.path().join(INTEL_PSTATE_MIN_PERF) && value == "10" {
                write_attr(label, "4", path)
            } else {
                write_attr(label, value, path)
            }
        })
        .unwrap_err();
        assert!(
            error.contains("expected '10', got '4'"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn accepts_a_kernel_floor_that_overshoots_the_cpuinfo_estimate_by_a_point_or_two() {
        // Regression for issue #23: cpuinfo_min_freq/cpuinfo_max_freq gives a
        // truncated estimate of 16% here, but the reporter's real kernel
        // floor was 17% - one point above the estimate, not an exact match.
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        intel_controls(fixture.path(), "active", false, 17);
        write(
            fixture.path(),
            "devices/system/cpu/cpufreq/policy0/cpuinfo_min_freq",
            "1600000",
        );
        write(
            fixture.path(),
            "devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq",
            "10000000",
        );
        let request = CpuProfileRequest {
            governor: CpuGovernor::Powersave,
            epp: Some(EnergyPreference::Power),
            no_turbo: Some(true),
            min_perf_pct: Some(10),
        };
        apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if path == fixture.path().join(INTEL_PSTATE_MIN_PERF) {
                let asked = value.parse::<u16>().unwrap_or(0);
                return write_attr(label, &asked.max(17).to_string(), path);
            }
            write_attr(label, value, path)
        })
        .unwrap();
        assert_eq!(read(fixture.path(), INTEL_PSTATE_MIN_PERF), "17");
    }

    /// The probe is what makes the exact comparison possible, so it is worth
    /// asserting that it happens at all: without it the helper would be back
    /// to guessing, and a kernel floor above the request would read as a
    /// failure.
    #[test]
    fn the_floor_is_probed_before_the_real_write() {
        let fixture = TempDir::new().unwrap();
        policy(fixture.path(), 0, "intel_pstate", true);
        intel_controls(fixture.path(), "active", false, 17);
        let request = CpuProfileRequest {
            governor: CpuGovernor::Powersave,
            epp: Some(EnergyPreference::Power),
            no_turbo: Some(true),
            min_perf_pct: Some(10),
        };
        let mut min_perf_writes = Vec::new();
        apply_cpu_profile_with(fixture.path(), request, &mut |label, value, path| {
            if path == fixture.path().join(INTEL_PSTATE_MIN_PERF) {
                min_perf_writes.push(value.to_string());
                let asked = value.parse::<u16>().unwrap_or(0);
                return write_attr(label, &asked.max(17).to_string(), path);
            }
            write_attr(label, value, path)
        })
        .unwrap();
        assert_eq!(
            min_perf_writes,
            vec!["0".to_string(), "10".to_string()],
            "the floor probe must come first, then the profile's own value"
        );
    }

    #[test]
    fn turbo_state_off_writes_zero_to_the_key_flag() {
        // The state left behind when Turbo came from the key and the user
        // then picked another mode in the app.
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), TURBO_STATE, "1");
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[HelperAction::TurboStateOff.as_str().into()],
            fixture.path(),
            &ec,
        )
        .unwrap();

        assert_eq!(read(fixture.path(), TURBO_STATE), "0");
    }

    #[test]
    fn turbo_state_off_takes_no_value_so_it_cannot_turn_turbo_on() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), TURBO_STATE, "0");
        let ec = fixture.path().join("unused-ec-device");

        assert!(run_with_paths(
            &[HelperAction::TurboStateOff.as_str().into(), "1".into()],
            fixture.path(),
            &ec,
        )
        .is_err());
        assert_eq!(read(fixture.path(), TURBO_STATE), "0");
    }

    #[test]
    fn turbo_state_on_writes_one_to_the_key_flag() {
        // Turbo picked in the app while the key's flag is off.
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), TURBO_STATE, "0");
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[HelperAction::TurboStateOn.as_str().into()],
            fixture.path(),
            &ec,
        )
        .unwrap();

        assert_eq!(read(fixture.path(), TURBO_STATE), "1");
    }

    #[test]
    fn turbo_state_on_takes_no_value() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), TURBO_STATE, "0");
        let ec = fixture.path().join("unused-ec-device");

        assert!(run_with_paths(
            &[HelperAction::TurboStateOn.as_str().into(), "2".into()],
            fixture.path(),
            &ec,
        )
        .is_err());
        assert_eq!(read(fixture.path(), TURBO_STATE), "0");
    }

    #[test]
    fn writes_battery_calibration_through_the_typed_action() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), BATTERY_CALIBRATION, bool_str(false));
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[
                HelperAction::BatteryCalibration.as_str().into(),
                bool_str(true).into(),
            ],
            fixture.path(),
            &ec,
        )
        .unwrap();

        assert_eq!(read(fixture.path(), BATTERY_CALIBRATION), bool_str(true));
    }

    #[test]
    fn battery_limit_is_written_to_the_battery_device_this_machine_actually_has() {
        for name in ["BAT0", "BAT1"] {
            let fixture = TempDir::new().unwrap();
            let device = battery_device(fixture.path(), name, Some(BATTERY_LIMIT_DISABLED));
            let ec = fixture.path().join("unused-ec-device");

            run_with_paths(
                &[HelperAction::BatteryLimit.as_str().into(), "1".into()],
                fixture.path(),
                &ec,
            )
            .unwrap();

            assert_eq!(
                read(&device, battery::CHARGE_LIMIT_ATTRIBUTE),
                BATTERY_LIMIT_ENABLED
            );
        }
    }

    #[test]
    fn battery_limit_finds_a_charge_ceiling_that_is_not_on_the_first_battery() {
        let fixture = TempDir::new().unwrap();
        battery_device(fixture.path(), "BAT0", None);
        let device = battery_device(fixture.path(), "BAT1", Some(BATTERY_LIMIT_DISABLED));
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[HelperAction::BatteryLimit.as_str().into(), "1".into()],
            fixture.path(),
            &ec,
        )
        .unwrap();

        assert_eq!(
            read(&device, battery::CHARGE_LIMIT_ATTRIBUTE),
            BATTERY_LIMIT_ENABLED
        );
    }

    #[test]
    fn battery_limit_reports_where_it_looked_when_the_machine_has_no_charge_ceiling() {
        let fixture = TempDir::new().unwrap();
        // A battery that caps its charge through acer-wmi-battery health_mode
        // instead - it has no charge_control_end_threshold at all.
        battery_device(fixture.path(), "BAT1", None);
        let ec = fixture.path().join("unused-ec-device");

        let error = run_with_paths(
            &[HelperAction::BatteryLimit.as_str().into(), "1".into()],
            fixture.path(),
            &ec,
        )
        .unwrap_err();

        assert!(error.contains(battery::CHARGE_LIMIT_ATTRIBUTE), "{error}");
        assert!(error.contains(battery::POWER_SUPPLY_CLASS), "{error}");
    }

    #[test]
    fn boot_battery_restore_continues_when_an_optional_path_is_missing() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");
        write(
            &home,
            USER_CONFIG,
            r#"{"battery_limiter":true,"battery_health_mode":true}"#,
        );
        battery_device(&sysfs, "BAT1", None);
        write(&sysfs, BATTERY_HEALTH, bool_str(false));

        reapply_battery(&sysfs, &home).unwrap();

        assert!(battery::charge_limit(&sysfs).is_none());
        assert_eq!(read(&sysfs, BATTERY_HEALTH), bool_str(true));
    }

    #[test]
    fn boot_battery_restore_attempts_every_present_setting_before_failing() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");
        write(
            &home,
            USER_CONFIG,
            r#"{"battery_limiter":true,"battery_health_mode":true}"#,
        );
        let limiter = battery_device(&sysfs, "BAT1", Some(BATTERY_LIMIT_DISABLED))
            .join(battery::CHARGE_LIMIT_ATTRIBUTE);
        write(&sysfs, BATTERY_HEALTH, bool_str(false));
        let health = sysfs.join(BATTERY_HEALTH);
        let mut attempted = Vec::new();

        let error = reapply_battery_with(&sysfs, &home, &mut |label, value, path| {
            attempted.push(path.to_path_buf());
            if path == limiter {
                Err(fail("injected battery-limit write failure"))
            } else {
                write_attr(label, value, path)
            }
        })
        .unwrap_err();

        assert_eq!(attempted, [limiter, health]);
        assert!(error.contains("injected battery-limit write failure"));
        assert_eq!(read(&sysfs, BATTERY_HEALTH), bool_str(true));
    }

    /// The whole point of the boot service: the firmware forgets the profile
    /// on every power cycle, landing on an index that is not even in its own
    /// supported set.
    /// A machine whose only health-mode control is Linuwu-Sense's
    /// `battery_limiter`. It is the same firmware call under another name, so
    /// the health action has to reach it - before this it wrote to the in-tree
    /// path unconditionally and failed on exactly these machines.
    #[test]
    fn the_health_action_uses_whichever_driver_is_present() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(&sysfs, battery::PREDATOR_SENSE_LIMITER, bool_str(false));

        run_with_paths(
            &[HelperAction::BatteryHealth.as_str().into(), "1".into()],
            &sysfs,
            Path::new("/dev/null"),
        )
        .unwrap();

        assert_eq!(
            read(&sysfs, battery::PREDATOR_SENSE_LIMITER),
            bool_str(true)
        );
    }

    /// And the boot restore reaches it too, for the same reason.
    #[test]
    fn boot_battery_restore_reaches_the_out_of_tree_health_control() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");
        write(&home, USER_CONFIG, r#"{"battery_health_mode":true}"#);
        write(&sysfs, battery::PREDATOR_SENSE_LIMITER, bool_str(false));

        reapply_battery(&sysfs, &home).unwrap();

        assert_eq!(
            read(&sysfs, battery::PREDATOR_SENSE_LIMITER),
            bool_str(true)
        );
    }

    /// An attribute the firmware does not back reports -1, and must not be
    /// mistaken for a usable control.
    #[test]
    fn an_unsupported_health_attribute_is_not_written_to() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(&sysfs, battery::WMI_HEALTH_MODE, "-1");

        let error = run_with_paths(
            &[HelperAction::BatteryHealth.as_str().into(), "1".into()],
            &sysfs,
            Path::new("/dev/null"),
        )
        .unwrap_err();

        assert!(error.contains("health-mode"), "{error}");
        assert_eq!(read(&sysfs, battery::WMI_HEALTH_MODE), "-1", "left alone");
    }

    #[test]
    fn boot_thermal_restore_puts_the_recorded_profile_back() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");
        write(&home, ".config/predator-sense/thermal_profile", "5\n");
        write(&sysfs, thermal_profile::SYSFS_INDEX, "2");
        write(&sysfs, thermal_profile::SYSFS_SUPPORTED, "0x73\n");

        reapply_thermal(&sysfs, &home).unwrap();

        assert_eq!(read(&sysfs, thermal_profile::SYSFS_INDEX), "5");
    }

    #[test]
    fn boot_thermal_restore_is_a_no_op_without_something_to_restore() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");

        // Nothing recorded yet: a machine the user never switched profiles on.
        write(&sysfs, thermal_profile::SYSFS_INDEX, "2");
        reapply_thermal(&sysfs, &home).unwrap();
        assert_eq!(read(&sysfs, thermal_profile::SYSFS_INDEX), "2");

        // Recorded, but this kernel has no facer.ko - not a boot failure.
        let bare = TempDir::new().unwrap();
        write(&home, ".config/predator-sense/thermal_profile", "5\n");
        reapply_thermal(&bare.path().join("sys"), &home).unwrap();
    }

    /// A BIOS update can drop a profile. Writing the stale index would fail
    /// with a bare EINVAL from a boot service nobody is watching.
    #[test]
    fn boot_thermal_restore_refuses_an_index_the_firmware_dropped() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        let home = fixture.path().join("home/user");
        write(&home, ".config/predator-sense/thermal_profile", "5\n");
        write(&sysfs, thermal_profile::SYSFS_INDEX, "0");
        write(&sysfs, thermal_profile::SYSFS_SUPPORTED, "0x03\n");

        let error = reapply_thermal(&sysfs, &home).unwrap_err();

        assert!(error.contains('5'), "{error}");
        assert_eq!(
            read(&sysfs, thermal_profile::SYSFS_INDEX),
            "0",
            "nothing written"
        );
    }

    #[test]
    fn boot_thermal_restore_requires_an_absolute_home() {
        let fixture = TempDir::new().unwrap();
        let error =
            reapply_thermal(&fixture.path().join("sys"), Path::new("relative/home")).unwrap_err();
        assert!(error.contains("absolute"), "{error}");
    }

    /// A TCC offset cooling device, plus a decoy the scan has to walk past.
    fn tcc_device(root: &Path, max_state: u8, cur_state: u8) {
        let decoy = format!("{}/cooling_device0", temp_limit::THERMAL_CLASS);
        write(root, &format!("{decoy}/type"), "Processor");
        write(root, &format!("{decoy}/max_state"), "3");
        write(root, &format!("{decoy}/cur_state"), "0");

        let base = format!("{}/cooling_device1", temp_limit::THERMAL_CLASS);
        write(
            root,
            &format!("{base}/type"),
            temp_limit::COOLING_DEVICE_TYPE,
        );
        write(root, &format!("{base}/max_state"), &max_state.to_string());
        write(root, &format!("{base}/cur_state"), &cur_state.to_string());
    }

    fn coretemp_hwmon(root: &Path, tjmax_c: u8) {
        let decoy = format!("{}/hwmon0", temp_limit::HWMON_CLASS);
        write(root, &format!("{decoy}/name"), "acpitz");
        write(root, &format!("{decoy}/temp1_crit"), "60000");

        let base = format!("{}/hwmon1", temp_limit::HWMON_CLASS);
        write(root, &format!("{base}/name"), temp_limit::CORETEMP_NAME);
        write(
            root,
            &format!("{base}/temp1_crit"),
            &(u32::from(tjmax_c) * 1000).to_string(),
        );
    }

    fn tcc_cur_state(root: &Path) -> String {
        read(
            root,
            &format!("{}/cooling_device1/cur_state", temp_limit::THERMAL_CLASS),
        )
    }

    #[test]
    fn temp_limit_capability_comes_from_the_kernel_not_from_a_model_table() {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path();
        // Seven-bit offset, already five degrees below Tjmax - the firmware's
        // own ceiling, which is what the control counts down from.
        tcc_device(root, 127, 5);
        coretemp_hwmon(root, 105);

        let capability = temp_limit_capability(root).unwrap().unwrap();
        assert_eq!(capability.tjmax_c, 105);
        assert_eq!(capability.max_offset, 127);
        assert_eq!(capability.current_c, 100);
        // Not Tjmax: raising the ceiling above what the vendor set is a
        // different feature from the one this slider offers.
        assert_eq!(capability.max_c(), 100);
    }

    #[test]
    fn temp_limit_is_unsupported_without_the_temperature_the_offset_counts_from() {
        let fixture = TempDir::new().unwrap();
        tcc_device(fixture.path(), 63, 0);
        write(
            fixture.path(),
            &format!("{}/hwmon0/name", temp_limit::HWMON_CLASS),
            "acpitz",
        );
        // A scanned hwmon class with no coretemp in it: the offset device alone
        // cannot say what temperature it counts down from. Unsupported, not an
        // error - and the module load the real path attempts before giving up
        // stays out of a fixture tree.
        assert_eq!(temp_limit_capability(fixture.path()).unwrap(), None);
    }

    #[test]
    fn temp_limit_applies_the_offset_that_produces_the_requested_ceiling() {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path();
        tcc_device(root, 127, 0);
        coretemp_hwmon(root, 105);

        temp_limit_apply("85", Bound::Safe.as_str(), root).unwrap();
        assert_eq!(tcc_cur_state(root), "20");
    }

    #[test]
    fn temp_limit_rejects_rather_than_clamps_what_the_bound_disallows() {
        let fixture = TempDir::new().unwrap();
        let root = fixture.path();
        tcc_device(root, 127, 0);
        coretemp_hwmon(root, 105);

        // Below the safety floor without the opt-in: refused outright, because
        // clamping it to the floor would let a stale record set a ceiling
        // nobody confirmed.
        let error = temp_limit_apply("50", Bound::Safe.as_str(), root).unwrap_err();
        assert!(error.contains("outside"), "{error}");
        assert_eq!(tcc_cur_state(root), "0");

        // The same value with the opt-in is fine; the floor is a default.
        temp_limit_apply("50", Bound::Hardware.as_str(), root).unwrap();
        assert_eq!(tcc_cur_state(root), "55");

        // An unrecognised bound is refused instead of defaulting to safe, so a
        // typo in a hand-written record cannot widen the range either.
        let error = temp_limit_apply("50", "hardwear", root).unwrap_err();
        assert!(error.contains("invalid bound"), "{error}");
    }

    #[test]
    fn helper_actions_define_arity_and_usage_in_one_place() {
        let action = HelperAction::parse(HelperAction::SetGovernor.as_str()).unwrap();
        assert_eq!(action.argument_count(), 1);
        assert!(action.usage().starts_with(action.as_str()));
        assert!(HelperAction::parse("made-up-action").is_none());
    }

    #[test]
    fn applies_gpu_power_limit_when_persistence_mode_is_unsupported() {
        let mut invocations = Vec::new();
        let result = set_gpu_power_limit(80, &AtomicBool::new(false), |name, args| {
            invocations.push((name.to_string(), args.join(" ")));
            if args == ["-pm", "1"] {
                Err("persistence mode unsupported".into())
            } else {
                Ok(())
            }
        });

        assert!(result.is_ok());
        assert_eq!(
            invocations,
            [
                (external::NVIDIA_SMI.into(), "-pm 1".into()),
                (external::NVIDIA_SMI.into(), "-pl 80".into()),
            ]
        );
    }

    #[test]
    fn reports_gpu_power_limit_failure() {
        let result = set_gpu_power_limit(80, &AtomicBool::new(false), |_name, args| {
            if args == ["-pl", "80"] {
                Err("power limit rejected".into())
            } else {
                Ok(())
            }
        });

        assert_eq!(result.unwrap_err(), "power limit rejected");
    }

    #[test]
    fn asks_for_persistence_mode_once_per_helper_process() {
        let asked = AtomicBool::new(false);
        let mut invocations = Vec::new();
        for watts in [80, 60, 100] {
            set_gpu_power_limit(watts, &asked, |_name, args| {
                invocations.push(args.join(" "));
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(invocations, ["-pm 1", "-pl 80", "-pl 60", "-pl 100"]);
    }

    #[test]
    fn a_refused_power_limit_asks_for_persistence_mode_again() {
        let asked = AtomicBool::new(false);
        let mut invocations = Vec::new();
        for _ in 0..2 {
            let _ = set_gpu_power_limit(80, &asked, |_name, args| {
                invocations.push(args.join(" "));
                if args == ["-pl", "80"] {
                    Err("power limit rejected".into())
                } else {
                    Ok(())
                }
            });
        }
        assert_eq!(invocations, ["-pm 1", "-pl 80", "-pm 1", "-pl 80"]);
    }

    #[test]
    fn a_persistence_mode_timeout_is_asked_again() {
        let asked = AtomicBool::new(false);
        let timed_out = set_gpu_power_limit(80, &asked, |_name, args| {
            if args == ["-pm", "1"] {
                Err(format!("nvidia-smi {TIMED_OUT_MARKER} 10s").into())
            } else {
                Ok(())
            }
        });
        assert!(timed_out.is_err());
        let mut invocations = Vec::new();
        set_gpu_power_limit(80, &asked, |_name, args| {
            invocations.push(args.join(" "));
            Ok(())
        })
        .unwrap();
        assert_eq!(invocations, ["-pm 1", "-pl 80"]);
    }

    #[test]
    fn fan_preset_prefers_hwmon_pwm_enable_when_present() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), "class/hwmon/hwmon3/name", "acer");
        write(fixture.path(), "class/hwmon/hwmon3/pwm1", "128");
        write(fixture.path(), "class/hwmon/hwmon3/pwm1_enable", "1");
        write(fixture.path(), "class/hwmon/hwmon3/pwm2_enable", "1");
        let ec = fixture.path().join("unused-ec-device"); // never opened when hwmon is used

        set_fan_preset(&ec, fixture.path(), FanPreset::Automatic).unwrap();
        assert_eq!(read(fixture.path(), "class/hwmon/hwmon3/pwm1_enable"), "2");
        assert_eq!(read(fixture.path(), "class/hwmon/hwmon3/pwm2_enable"), "2");
        assert_eq!(
            read_fan_preset(&ec, fixture.path()).unwrap(),
            Some(FanPreset::Automatic)
        );

        set_fan_preset(&ec, fixture.path(), FanPreset::Maximum).unwrap();
        assert_eq!(read(fixture.path(), "class/hwmon/hwmon3/pwm1_enable"), "0");
        assert_eq!(read(fixture.path(), "class/hwmon/hwmon3/pwm2_enable"), "0");
        assert_eq!(
            read_fan_preset(&ec, fixture.path()).unwrap(),
            Some(FanPreset::Maximum)
        );
    }

    #[test]
    fn fan_preset_falls_back_to_raw_ec_without_hwmon_pwm() {
        let fixture = TempDir::new().unwrap();
        // No hwmon class directory at all - acer_hwmon() must return None,
        // and both functions must fall back to the legacy EC register path.
        let ec = fixture.path().join("ec-device");
        File::create(&ec).unwrap();

        set_fan_preset(&ec, fixture.path(), FanPreset::Automatic).unwrap();
        assert_eq!(ec_read(&ec, EcRegister::CpuFanMode).unwrap(), 0x50);
        assert_eq!(ec_read(&ec, EcRegister::GpuFanMode).unwrap(), 0x54);
        assert_eq!(
            read_fan_preset(&ec, fixture.path()).unwrap(),
            Some(FanPreset::Automatic)
        );

        set_fan_preset(&ec, fixture.path(), FanPreset::Maximum).unwrap();
        assert_eq!(ec_read(&ec, EcRegister::CpuFanMode).unwrap(), 0x60);
        assert_eq!(
            read_fan_preset(&ec, fixture.path()).unwrap(),
            Some(FanPreset::Maximum)
        );
    }

    #[test]
    fn daemon_applies_each_line_and_replies_with_a_marker() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(&sysfs, thermal_profile::SYSFS_INDEX, "0");

        // Two commands in one session, exactly as the auto fan curve would
        // send one PWM write after another over the same pipe.
        let input = b"thermal-profile 3\nthermal-profile 5\n".as_slice();
        let mut output = Vec::new();
        run_daemon(&sysfs, Path::new("/dev/null"), input, &mut output).unwrap();

        assert_eq!(read(&sysfs, thermal_profile::SYSFS_INDEX), "5");
        let replies: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
        assert_eq!(
            replies,
            vec![internal::HELPER_DAEMON_OK, internal::HELPER_DAEMON_OK]
        );
    }

    #[test]
    fn daemon_reports_a_failed_command_and_keeps_the_session_open() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(&sysfs, thermal_profile::SYSFS_INDEX, "0");

        // A bad command must not tear the session down: the next good one on
        // the same connection still has to go through.
        let input = b"not-a-real-action\nthermal-profile 4\n".as_slice();
        let mut output = Vec::new();
        run_daemon(&sysfs, Path::new("/dev/null"), input, &mut output).unwrap();

        assert_eq!(read(&sysfs, thermal_profile::SYSFS_INDEX), "4");
        let replies: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
        assert_eq!(replies.len(), 2);
        assert!(replies[0].starts_with(internal::HELPER_DAEMON_ERR));
        assert_eq!(replies[1], internal::HELPER_DAEMON_OK);
    }

    #[test]
    fn daemon_ignores_blank_lines() {
        let input = b"\n\n".as_slice();
        let mut output = Vec::new();

        let ec = Path::new("/dev/null");
        run_daemon(ec, ec, input, &mut output).unwrap();

        assert!(output.is_empty());
    }

    #[test]
    fn keyboard_timer_hold_starts_empty() {
        assert!(!KeyboardTimerHold::new().take_hand_back());
    }

    #[test]
    fn keyboard_timer_hold_hands_back_once_after_a_successful_off() {
        let hold = KeyboardTimerHold::new();
        hold.record(false, true);

        assert!(hold.take_hand_back());
        // Taken: a second exit path must not send the packet again.
        assert!(!hold.take_hand_back());
    }

    #[test]
    fn keyboard_timer_hold_ends_when_the_timer_goes_back_on() {
        let hold = KeyboardTimerHold::new();
        hold.record(false, true);
        hold.record(true, true);

        assert!(!hold.take_hand_back());
    }

    #[test]
    fn keyboard_timer_hold_ignores_a_failed_off() {
        let hold = KeyboardTimerHold::new();
        hold.record(false, false);

        assert!(!hold.take_hand_back());
    }

    #[test]
    fn keyboard_timer_hold_survives_a_failed_on() {
        // The keyboard is still where the last write that landed left it.
        let hold = KeyboardTimerHold::new();
        hold.record(false, true);
        hold.record(true, false);

        assert!(hold.take_hand_back());
    }

    #[test]
    fn a_privileged_session_whose_caller_is_gone_always_hands_the_24bit_keyboard_back() {
        // The GUI switched it off over the hidraw node and is gone: crashed,
        // or killed before its own hand-back.
        for held in [false, true] {
            assert!(
                hands_back(Exit::CallerGone, true, true, held),
                "held {held}"
            );
        }
    }

    #[test]
    fn a_session_whose_caller_is_gone_hands_another_keyboard_back_only_if_it_switched_it_off() {
        for privileged in [false, true] {
            assert!(!hands_back(Exit::CallerGone, privileged, false, false));
            assert!(hands_back(Exit::CallerGone, privileged, false, true));
        }
    }

    #[test]
    fn the_unprivileged_read_session_hands_back_only_what_it_switched_off() {
        // `helper::read` starts one as the user, the GUI's tests included,
        // and its end must not reach a keyboard the running app holds.
        assert!(!hands_back(Exit::CallerGone, false, true, false));
        assert!(hands_back(Exit::CallerGone, false, true, true));
    }

    #[test]
    fn a_signal_hands_back_only_a_timer_this_session_switched_off() {
        // An upgrade sends SIGTERM while the GUI runs on with the timer off.
        for privileged in [false, true] {
            for keyboard_24bit in [false, true] {
                assert!(!hands_back(Exit::Signal, privileged, keyboard_24bit, false));
                assert!(hands_back(Exit::Signal, privileged, keyboard_24bit, true));
            }
        }
    }

    #[test]
    fn one_shot_mode_is_no_session_and_hands_nothing_back() {
        // What `--internal-helper ...` and `predator-sense-helper ...` hand
        // to `run`: only `--daemon` first starts a session, and only a
        // session reaches a hand-back.
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(is_daemon(&args(&[internal::HELPER_DAEMON_ARGUMENT])));
        assert!(!is_daemon(&args(&["chicony-auto-off", "0"])));
        assert!(!is_daemon(&args(&["fan-auto"])));
        assert!(!is_daemon(&args(&[
            "thermal-profile",
            internal::HELPER_DAEMON_ARGUMENT
        ])));
        assert!(!is_daemon(&[]));
    }

    /// What reached the stand-in keyboard, in order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Wrote {
        /// A `chicony-auto-off` command.
        Timer(bool),
        /// The exit hand-back.
        HandBack,
    }

    /// A stand-in keyboard recording into `sent`, every write answering
    /// `result`: the command write and the hand-back.
    fn stand_in<'a>(
        sent: &'a std::cell::RefCell<Vec<Wrote>>,
        result: &'a AppResult,
    ) -> (impl Fn(bool) -> AppResult + 'a, impl Fn() -> AppResult + 'a) {
        let set_timer = move |on: bool| {
            sent.borrow_mut().push(Wrote::Timer(on));
            result.clone()
        };
        let hand_back = move || {
            sent.borrow_mut().push(Wrote::HandBack);
            result.clone()
        };
        (set_timer, hand_back)
    }

    /// Runs one daemon session against a stand-in for the keyboard and
    /// returns what reached it, in order, plus the reply lines.
    /// `answers_unasked`: a privileged session on the 24-bit keyboard.
    fn daemon_session(
        input: &[u8],
        answers_unasked: bool,
        keyboard: AppResult,
    ) -> (AppResult, Vec<Wrote>, Vec<String>) {
        let sent = std::cell::RefCell::new(Vec::new());
        let (set_timer, hand_back) = stand_in(&sent, &keyboard);
        let session = SessionKeyboard {
            privileged: answers_unasked,
            is_24bit: answers_unasked,
            set_timer: &set_timer,
            hand_back: &hand_back,
        };
        let mut output = Vec::new();
        let ec = Path::new("/dev/null");
        let result = run_daemon_with(ec, ec, input, &mut output, &DaemonShared::new(), session);
        let replies = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        (result, sent.take(), replies)
    }

    #[test]
    fn daemon_hands_the_keyboard_timer_back_when_input_ends() {
        for answers_unasked in [false, true] {
            let (result, sent, replies) =
                daemon_session(b"chicony-auto-off 0\n", answers_unasked, Ok(()));

            result.unwrap();
            assert_eq!(sent, vec![Wrote::Timer(false), Wrote::HandBack]);
            assert_eq!(replies, vec![internal::HELPER_DAEMON_OK]);
        }
    }

    #[test]
    fn daemon_on_the_24bit_keyboard_hands_the_timer_back_when_input_ends_unasked() {
        // The GUI held the timer over the node and never sent this session
        // a keyboard command.
        let (result, sent, _) = daemon_session(b"\n", true, Ok(()));

        result.unwrap();
        assert_eq!(sent, vec![Wrote::HandBack]);
    }

    #[test]
    fn daemon_hands_back_once_however_many_offs_it_sent() {
        let (result, sent, _) =
            daemon_session(b"chicony-auto-off 0\nchicony-auto-off 0\n", true, Ok(()));

        result.unwrap();
        assert_eq!(
            sent,
            vec![Wrote::Timer(false), Wrote::Timer(false), Wrote::HandBack]
        );
    }

    #[test]
    fn daemon_elsewhere_leaves_the_keyboard_timer_alone_once_the_caller_handed_it_back() {
        let (result, sent, _) =
            daemon_session(b"chicony-auto-off 0\nchicony-auto-off 1\n", false, Ok(()));

        result.unwrap();
        assert_eq!(sent, vec![Wrote::Timer(false), Wrote::Timer(true)]);
    }

    #[test]
    fn daemon_elsewhere_does_not_hand_back_a_timer_it_failed_to_switch_off() {
        let (result, sent, replies) = daemon_session(
            b"chicony-auto-off 0\n",
            false,
            Err("keyboard not found".into()),
        );

        result.unwrap();
        assert_eq!(sent, vec![Wrote::Timer(false)]);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].starts_with(internal::HELPER_DAEMON_ERR));
    }

    #[test]
    fn daemon_elsewhere_sends_nothing_to_the_keyboard_when_never_asked() {
        let (result, sent, _) = daemon_session(b"\n", false, Ok(()));

        result.unwrap();
        assert!(sent.is_empty());
    }

    #[test]
    fn daemon_rejects_a_bad_timer_value_without_touching_the_keyboard() {
        let (result, sent, replies) = daemon_session(b"chicony-auto-off 2\n", false, Ok(()));

        result.unwrap();
        assert!(sent.is_empty());
        assert!(replies[0].starts_with(internal::HELPER_DAEMON_ERR));
        assert!(replies[0].contains("invalid value '2'"));
    }

    /// A reply pipe whose reader is gone.
    struct ClosedPipe;
    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// One session whose first reply finds the caller gone.
    fn session_with_the_caller_gone(
        input: &[u8],
        answers_unasked: bool,
    ) -> (AppResult, Vec<Wrote>) {
        let sent = std::cell::RefCell::new(Vec::new());
        let ok = Ok(());
        let (set_timer, hand_back) = stand_in(&sent, &ok);
        let session = SessionKeyboard {
            privileged: answers_unasked,
            is_24bit: answers_unasked,
            set_timer: &set_timer,
            hand_back: &hand_back,
        };
        let ec = Path::new("/dev/null");
        let result = run_daemon_with(ec, ec, input, ClosedPipe, &DaemonShared::new(), session);
        (result, sent.take())
    }

    #[test]
    fn daemon_hands_the_keyboard_timer_back_when_the_caller_is_gone() {
        // The caller died: its end of the reply pipe is closed, so the first
        // reply fails and the session ends there, not at end of input.
        let (result, sent) =
            session_with_the_caller_gone(b"chicony-auto-off 0\nthermal-profile 3\n", false);

        assert!(result.is_err());
        assert_eq!(sent, vec![Wrote::Timer(false), Wrote::HandBack]);
    }

    #[test]
    fn daemon_on_the_24bit_keyboard_hands_the_timer_back_when_the_caller_is_gone_unasked() {
        let (result, sent) = session_with_the_caller_gone(b"not-a-real-action\n", true);

        assert!(result.is_err());
        assert_eq!(sent, vec![Wrote::HandBack]);
    }

    #[test]
    fn signal_hand_back_sends_the_timer_on_only_while_held() {
        // Even a privileged session on the 24-bit keyboard: the GUI may be
        // running on with the timer off.
        let sent = std::cell::RefCell::new(Vec::new());
        let ok = Ok(());
        let (set_timer, hand_back) = stand_in(&sent, &ok);
        let session = SessionKeyboard {
            privileged: true,
            is_24bit: true,
            set_timer: &set_timer,
            hand_back: &hand_back,
        };
        let shared = DaemonShared::new();

        drop(shared.hand_back_after_signal(session, Duration::ZERO));
        assert!(sent.borrow().is_empty());

        shared.timer.record(false, true);
        drop(shared.hand_back_after_signal(session, Duration::ZERO));
        drop(shared.hand_back_after_signal(session, Duration::ZERO));
        assert_eq!(sent.take(), vec![Wrote::HandBack]);
    }

    /// A session keyboard whose hand-back pushes to `sent`, usable across
    /// threads. Nothing else is written.
    fn hand_back_into(sent: &Mutex<Vec<Wrote>>) -> impl Fn() -> AppResult + Sync + '_ {
        move || {
            sent.lock().unwrap().push(Wrote::HandBack);
            Ok(())
        }
    }

    fn never_set_timer(_: bool) -> AppResult {
        panic!("no command runs in this test")
    }

    #[test]
    fn signal_hand_back_waits_for_the_command_in_flight() {
        let shared = DaemonShared::new();
        let sent = Mutex::new(Vec::new());
        let hand_back = hand_back_into(&sent);
        thread::scope(|scope| {
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let shared = &shared;
            scope.spawn(move || {
                // A `chicony-auto-off 0` still running when the signal lands:
                // the hand-back has to see the hold it is about to record.
                let _running = shared.dispatch.lock().unwrap();
                started_tx.send(()).unwrap();
                thread::sleep(Duration::from_millis(50));
                shared.timer.record(false, true);
            });
            started_rx.recv().unwrap();
            let session = SessionKeyboard {
                privileged: true,
                is_24bit: false,
                set_timer: &never_set_timer,
                hand_back: &hand_back,
            };
            let in_flight = shared.hand_back_after_signal(session, Duration::from_secs(5));
            assert!(in_flight.is_some());
        });
        assert_eq!(sent.lock().unwrap().clone(), vec![Wrote::HandBack]);
    }

    #[test]
    fn signal_hand_back_gives_up_waiting_on_a_stuck_command() {
        let shared = DaemonShared::new();
        shared.timer.record(false, true);
        let _stuck = shared.dispatch.lock().unwrap();
        let sent = Mutex::new(Vec::new());
        let hand_back = hand_back_into(&sent);
        let session = SessionKeyboard {
            privileged: true,
            is_24bit: false,
            set_timer: &never_set_timer,
            hand_back: &hand_back,
        };

        let started = Instant::now();
        let in_flight = shared.hand_back_after_signal(session, Duration::from_millis(50));

        assert!(in_flight.is_none());
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert_eq!(sent.lock().unwrap().clone(), vec![Wrote::HandBack]);
    }

    #[test]
    fn tests_never_reach_the_real_keyboard() {
        // The machine running the tests may have this keyboard: the real
        // node is never found and USB is never opened, so neither the real
        // commands nor the real hand-back can reach it.
        assert_eq!(keyboard_node(), None);
        let error = hand_back_keyboard_timer().unwrap_err();
        assert!(error.contains("not found"), "{error}");
        // Past the model gate (on a PH16-71) or stopped by it (elsewhere).
        let error = set_keyboard_timer(true).unwrap_err();
        assert!(
            error.contains("tests never reach the keyboard") || error.contains("only for"),
            "{error}"
        );
    }

    #[test]
    fn coolboost_ec_is_refused_off_its_confirmed_models() {
        // No facer `coolboost` attribute in an empty tree: the EC rule alone.
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path();
        assert_eq!(
            coolboost_backend(sysfs, "Predator PH315-54"),
            Ok(coolboost::Backend::Ec)
        );
        // Issue #103: 0x10 is not known to be CoolBoost on this EC.
        assert!(coolboost_backend(sysfs, "Predator PHN16-73").is_err());
        assert!(coolboost_backend(sysfs, "Predator PH315-54X").is_err());
        assert!(coolboost_backend(sysfs, "").is_err());
    }

    #[test]
    fn coolboost_uses_the_wmi_attribute_wherever_facer_created_it() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), coolboost::SYSFS_ATTR, "0");
        for product in ["Predator PH315-54", "Predator PHN16-73", ""] {
            assert_eq!(
                coolboost_backend(fixture.path(), product),
                Ok(coolboost::Backend::Wmi)
            );
        }
    }

    #[test]
    fn coolboost_write_goes_to_the_wmi_attribute_and_never_the_ec() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), coolboost::SYSFS_ATTR, "0");
        let ec = fixture.path().join("unused-ec-device");

        run_with_paths(
            &[HelperAction::CoolBoost.as_str().into(), "1".into()],
            fixture.path(),
            &ec,
        )
        .unwrap();
        assert_eq!(read(fixture.path(), coolboost::SYSFS_ATTR), "1");

        // Only 0 or 1 reach the attribute.
        assert!(run_with_paths(
            &[HelperAction::CoolBoost.as_str().into(), "2".into()],
            fixture.path(),
            &ec,
        )
        .is_err());
        assert_eq!(read(fixture.path(), coolboost::SYSFS_ATTR), "1");

        run_with_paths(
            &[HelperAction::CoolBoostRead.as_str().into()],
            fixture.path(),
            &ec,
        )
        .unwrap();
        assert!(!ec.exists());
    }

    #[test]
    fn the_24bit_commands_are_only_for_the_listed_models() {
        assert_eq!(require_24bit_keyboard("Predator PH16-71"), Ok(()));
        // The Helios 300 generation: the same USB id, the older family.
        assert!(require_24bit_keyboard("Predator PH317-56").is_err());
        assert!(require_24bit_keyboard("Predator PH16-71X").is_err());
        assert!(require_24bit_keyboard("").is_err());
    }

    #[test]
    fn an_exit_signal_reaches_the_waiting_thread_through_the_pipe() {
        let (reader, writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        EXIT_SIGNAL_PIPE.store(writer.as_raw_fd(), Ordering::SeqCst);
        // SIGHUP alone: nothing else in the test process uses it, and it goes
        // straight back to its default action below.
        assert!(set_signal_action(libc::SIGHUP, exit_signal_handler()));
        // SAFETY: raise has no preconditions, and SIGHUP is caught just above.
        let raised = unsafe { libc::raise(libc::SIGHUP) };
        assert!(set_signal_action(libc::SIGHUP, libc::SIG_DFL));
        EXIT_SIGNAL_PIPE.store(-1, Ordering::SeqCst);

        assert_eq!(raised, 0);
        assert_eq!(next_exit_signal(&reader), Some(libc::SIGHUP));
    }

    #[test]
    fn the_exit_signal_wait_ends_when_the_pipe_breaks() {
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(writer);

        assert_eq!(next_exit_signal(&reader), None);
    }

    #[test]
    fn strip_managed_background_line_leaves_a_foreign_background_line_alone() {
        let content = "GRUB_TIMEOUT=5\nGRUB_BACKGROUND=\"/home/user/my-own-wallpaper.png\"\nGRUB_CMDLINE_LINUX=\"\"\n";

        let stripped = strip_managed_background_line(content, "predator-sense-splash");

        assert_eq!(stripped, content);
    }

    #[test]
    fn strip_managed_background_line_removes_only_lines_carrying_the_marker() {
        let content = "GRUB_TIMEOUT=5\n#GRUB_BACKGROUND=\"/boot/grub/predator-sense-splash.png\"\nGRUB_BACKGROUND=\"/boot/grub/predator-sense-splash.jpg\"\nGRUB_CMDLINE_LINUX=\"\"\n";

        let stripped = strip_managed_background_line(content, "predator-sense-splash");

        assert_eq!(stripped, "GRUB_TIMEOUT=5\nGRUB_CMDLINE_LINUX=\"\"\n");
    }

    #[test]
    fn upsert_background_line_is_idempotent() {
        let content = "GRUB_TIMEOUT=5\n";

        let once = upsert_background_line(
            content,
            "predator-sense-splash",
            "/boot/grub/predator-sense-splash.png",
        );
        let twice = upsert_background_line(
            &once,
            "predator-sense-splash",
            "/boot/grub/predator-sense-splash.png",
        );

        assert_eq!(once, twice);
        assert_eq!(
            once,
            "GRUB_TIMEOUT=5\nGRUB_BACKGROUND=\"/boot/grub/predator-sense-splash.png\"\n"
        );
    }

    #[test]
    fn detect_grub_prefers_update_grub_when_present() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), "boot/grub/grub.cfg", "# generated");

        let layout = detect_grub(fixture.path(), |name| name == external::UPDATE_GRUB).unwrap();

        assert_eq!(layout.program, external::UPDATE_GRUB);
        assert!(layout.args.is_empty());
    }

    #[test]
    fn detect_grub_falls_back_to_the_mkconfig_generators_with_an_output_flag() {
        let fixture = TempDir::new().unwrap();
        write(fixture.path(), "boot/grub2/grub.cfg", "# generated");

        let layout = detect_grub(fixture.path(), |name| name == external::GRUB2_MKCONFIG).unwrap();

        assert_eq!(layout.program, external::GRUB2_MKCONFIG);
        assert_eq!(layout.args[0], "-o");
        assert!(layout.args[1].ends_with("boot/grub2/grub.cfg"));
    }

    #[test]
    fn detect_grub_fails_closed_when_nothing_is_found() {
        let fixture = TempDir::new().unwrap();

        assert!(detect_grub(fixture.path(), |_| false).is_err());

        // A generator on PATH does not help without a grub.cfg to point it
        // at - this app never guesses where one belongs.
        write(fixture.path(), "boot/grub/grub.cfg", "# generated");
        assert!(detect_grub(fixture.path(), |_| false).is_err());
    }

    #[test]
    fn grub_splash_apply_writes_the_image_edits_defaults_and_verifies_regeneration() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        write(fixture.path(), "etc/default/grub", "GRUB_TIMEOUT=5");
        let cfg_path = fixture.path().join("boot/grub/grub.cfg");
        let splash_path = fixture.path().join("boot/grub/predator-sense-splash.png");

        let payload = base64_lite::encode(b"not a real png, just test bytes");
        let mut regen_calls = Vec::new();
        grub_splash_apply_with(
            "png",
            &payload,
            &sysfs,
            |name| name == "grub-mkconfig",
            |program, args| {
                regen_calls.push((program.to_string(), args.join(" ")));
                fs::write(
                    &cfg_path,
                    format!("background_image {}\n", splash_path.display()),
                )
                .unwrap();
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(
            fs::read(&splash_path).unwrap(),
            b"not a real png, just test bytes"
        );
        let defaults = fs::read_to_string(fixture.path().join("etc/default/grub")).unwrap();
        assert!(defaults.contains("GRUB_TIMEOUT=5"));
        assert!(defaults.contains(&format!("GRUB_BACKGROUND=\"{}\"", splash_path.display())));
        assert!(fixture
            .path()
            .join("etc/default/grub.predator-sense-bak")
            .exists());
        assert_eq!(regen_calls.len(), 1);
        assert_eq!(regen_calls[0].0, "grub-mkconfig");
    }

    #[test]
    fn grub_splash_apply_rolls_back_defaults_and_the_image_when_regeneration_fails() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        write(fixture.path(), "etc/default/grub", "GRUB_TIMEOUT=5");
        let payload = base64_lite::encode(b"irrelevant");

        let result = grub_splash_apply_with(
            "png",
            &payload,
            &sysfs,
            |name| name == "update-grub",
            |_, _| Err(fail("simulated regeneration failure")),
        );

        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(fixture.path().join("etc/default/grub")).unwrap(),
            "GRUB_TIMEOUT=5\n"
        );
        assert!(!fixture
            .path()
            .join("boot/grub/predator-sense-splash.png")
            .exists());
    }

    #[test]
    fn grub_splash_apply_fails_when_the_generated_config_omits_the_splash() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        write(fixture.path(), "etc/default/grub", "GRUB_TIMEOUT=5");
        let payload = base64_lite::encode(b"irrelevant");

        let result = grub_splash_apply_with(
            "png",
            &payload,
            &sysfs,
            |name| name == "update-grub",
            // Regeneration "succeeds" but never touches grub.cfg - simulates
            // a GRUB build without the png/jpeg modules.
            |_, _| Ok(()),
        );

        let error = result.unwrap_err();
        assert!(
            error.contains("does not reference the splash image"),
            "{error}"
        );
    }

    #[test]
    fn grub_splash_apply_rejects_an_unsupported_extension_before_touching_anything() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        write(fixture.path(), "etc/default/grub", "GRUB_TIMEOUT=5");

        let result = grub_splash_apply_with(
            "bmp",
            &base64_lite::encode(b"irrelevant"),
            &sysfs,
            |_| true,
            |_, _| panic!("must not shell out for a rejected extension"),
        );

        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(fixture.path().join("etc/default/grub")).unwrap(),
            "GRUB_TIMEOUT=5\n"
        );
    }

    #[test]
    fn grub_splash_reset_is_a_no_op_when_nothing_was_ever_applied() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        write(fixture.path(), "etc/default/grub", "GRUB_TIMEOUT=5");

        grub_splash_reset_with(
            &sysfs,
            |_| true,
            |_, _| panic!("must not regenerate when nothing changed"),
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(fixture.path().join("etc/default/grub")).unwrap(),
            "GRUB_TIMEOUT=5\n"
        );
    }

    #[test]
    fn grub_splash_reset_strips_the_line_removes_the_image_and_regenerates() {
        let fixture = TempDir::new().unwrap();
        let sysfs = fixture.path().join("sys");
        write(fixture.path(), "boot/grub/grub.cfg", "# stock config\n");
        let splash_path = fixture.path().join("boot/grub/predator-sense-splash.jpg");
        write(
            fixture.path(),
            "boot/grub/predator-sense-splash.jpg",
            "fake",
        );
        write(
            fixture.path(),
            "etc/default/grub",
            &format!(
                "GRUB_TIMEOUT=5\nGRUB_BACKGROUND=\"{}\"",
                splash_path.display()
            ),
        );

        let mut regenerated = false;
        grub_splash_reset_with(
            &sysfs,
            |name| name == "update-grub",
            |_, _| {
                regenerated = true;
                Ok(())
            },
        )
        .unwrap();

        assert!(regenerated);
        assert!(!splash_path.exists());
        assert_eq!(
            fs::read_to_string(fixture.path().join("etc/default/grub")).unwrap(),
            "GRUB_TIMEOUT=5\n"
        );
    }

    #[test]
    fn chicony_effect_takes_only_known_opcodes() {
        for opcode in keyboard::EFFECT_OPCODES {
            assert_eq!(parse_effect_opcode(&opcode.to_string()), Ok(opcode));
        }
        for value in ["0", "4", "7", "16", "42", "255", "256", "x"] {
            assert!(parse_effect_opcode(value).is_err(), "{value}");
        }
    }

    #[test]
    fn chicony_effect_accepts_all_six_wave_directions() {
        for direction in 1..=6u16 {
            assert!(parse_u16("direction", &direction.to_string(), 1, 6).is_ok());
        }
        assert!(parse_u16("direction", "7", 1, 6).is_err());
    }

    #[test]
    fn chicony_checksum_is_the_complement_of_the_byte_sum() {
        let cases: [([u8; 7], u8); 4] = [
            ([0x30, 0x01, 0x00, 0, 0, 0, 0], 0xce),
            ([0x30, 0x01, 0x01, 0, 0, 0, 0], 0xcd),
            ([0xb1, 0, 0, 0, 0, 0, 0], 0x4e),
            ([0x08, 0x02, 0x02, 0x07, 0x32, 0x01, 0x01], 0xb8),
        ];
        for (head, expected) in cases {
            let mut packet = [0u8; 8];
            packet[..7].copy_from_slice(&head);
            keyboard::checksum(&mut packet);
            assert_eq!(packet[7], expected, "{head:02x?}");
        }
    }

    #[test]
    fn chicony_effect_packets_carry_computed_checksums() {
        let packets = keyboard::effect_packets(0x02, 50, 100, 1, 2, 3, 1);
        assert_eq!(packets[0], keyboard::PREAMBLE);
        assert_eq!(packets[1], [0x14, 0, 0, 1, 2, 3, 0, 0xe5]);
        let effect = packets[2];
        assert_eq!(effect[..7], [0x08, 0x02, 0x02, 0x05, 0x32, 0x01, 0x01]);
        let sum = effect[..7].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        assert_eq!(effect[7], !sum);
        assert_ne!(effect[7], 0x9b);
    }

    #[test]
    fn chicony_color_packet_ends_in_its_checksum() {
        assert_eq!(
            keyboard::colour_packet(0xff, 0x80, 0x00),
            [0x14, 0, 0, 0xff, 0x80, 0x00, 0, 0x6c]
        );
    }

    #[test]
    fn chicony_auto_off_packet_layout() {
        assert_eq!(keyboard::auto_off_packet(false), [0x30, 0x01, 0, 0, 0, 0, 0, 0xce]);
        assert_eq!(keyboard::auto_off_packet(true), [0x30, 0x01, 1, 0, 0, 0, 0, 0xcd]);
    }

    #[test]
    fn chicony_reply_check_accepts_a_normal_reply() {
        let reply = [0x88, 0x00, 0x25, 0x06, 0x32, 0x01, 0x06, 0x13];
        assert!(keyboard::check_reply(0x88, &reply, 8).is_ok());
    }

    #[test]
    fn chicony_reply_check_rejects_short_reads() {
        let reply = [0x88, 0x00, 0x25, 0x06, 0x32, 0, 0, 0];
        let error = keyboard::check_reply(0x88, &reply, 5).unwrap_err();
        assert!(error.contains("5 of 8"), "{error}");
    }

    #[test]
    fn chicony_reply_check_rejects_a_wrong_first_byte() {
        let reply = [0x94, 0x00, 0x25, 0x06, 0x32, 0x01, 0x06, 0x13];
        let error = keyboard::check_reply(0x88, &reply, 8).unwrap_err();
        assert!(error.contains("0x94") && error.contains("0x88"), "{error}");
    }

    #[test]
    fn chicony_effect_reply_reads_data_bytes_and_ignores_the_checksum() {
        let expected = keyboard::EffectReading {
            mode: 37,
            speed: 6,
            brightness: 50,
            sel: 1,
            dir: 6,
        };
        let reply = [0x88, 0x00, 0x25, 0x06, 0x32, 0x01, 0x06, 0x13];
        assert_eq!(keyboard::EffectReading::from_reply(&reply), expected);
        let other = [0x88, 0x00, 0x25, 0x06, 0x32, 0x01, 0x06, 0x00];
        assert_eq!(keyboard::EffectReading::from_reply(&other), expected);
    }

    #[test]
    fn chicony_effect_read_prints_the_protocols_line() {
        let reply = [0x88, 0x00, 0x25, 0x06, 0x19, 0x01, 0x06, 0x13];
        let line = effect_read_line(&reply);
        let reading = keyboard::EffectReading::parse(&line).expect("the protocol's own line");
        assert_eq!(reading.brightness, 25);
        assert_eq!(keyboard::raw_to_percent(reading.brightness), 50);
    }

    #[test]
    fn chicony_brightness_is_scaled_on_the_protocol_scale() {
        for percent in [0u8, 24, 50, 74, 99, 100, 255] {
            let packets = keyboard::effect_packets(0x01, 0, percent, 0, 0, 0, 1);
            let raw = keyboard::percent_to_raw(percent);
            assert_eq!(packets[2][4], raw, "{percent} %");
        }
    }
}

#[cfg(test)]
mod cover_logo_tests {
    use super::*;
    use tempfile::TempDir;

    fn invoke(root: &Path, value: &str) -> AppResult {
        run_with_paths(
            &["cover-logo".into(), value.into()],
            root,
            &root.join("ec"),
        )
    }

    #[test]
    fn writes_valid_cover_logo_state() {
        let root = TempDir::new().unwrap();
        let attr = root.path().join(cover_logo::SYSFS_ATTR);

        fs::create_dir_all(attr.parent().unwrap()).unwrap();
        fs::write(&attr, "2400ff,100,1\n").unwrap();

        invoke(root.path(), "FF0000,50,1").unwrap();

        assert_eq!(
            fs::read_to_string(&attr).unwrap(),
            "ff0000,50,1\n"
        );

        invoke(root.path(), "0000ff,100,0").unwrap();

        assert_eq!(
            fs::read_to_string(&attr).unwrap(),
            "0000ff,0,0\n"
        );
    }

    #[test]
    fn invalid_cover_logo_requests_preserve_state() {
        let root = TempDir::new().unwrap();
        let attr = root.path().join(cover_logo::SYSFS_ATTR);
        let original = "2400ff,100,1\n";

        fs::create_dir_all(attr.parent().unwrap()).unwrap();
        fs::write(&attr, original).unwrap();

        for invalid in [
            "zzzzzz,50,1",
            "ff000,50,1",
            "ff0000,101,1",
            "ff0000,-1,1",
            "ff0000,+50,1",
            "ff0000,50,2",
            "ff0000,50,1,1",
            "ff0000,50,1\n",
            "ff0000,50,1\0",
        ] {
            assert!(invoke(root.path(), invalid).is_err());
            assert_eq!(fs::read_to_string(&attr).unwrap(), original);
        }
    }

    #[test]
    fn unsupported_cover_logo_is_not_created() {
        let root = TempDir::new().unwrap();
        let attr = root.path().join(cover_logo::SYSFS_ATTR);

        fs::create_dir_all(attr.parent().unwrap()).unwrap();

        assert!(invoke(root.path(), "ff0000,50,1").is_err());
        assert!(!attr.exists());
    }
}

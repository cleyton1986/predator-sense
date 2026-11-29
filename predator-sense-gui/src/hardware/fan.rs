use predator_sense_protocol::helper::{
    Action as HelperAction, FanMode as HelperFanMode, PwmControlMode, PERCENT_MAX, PWM_VALUE_MAX,
};
use predator_sense_protocol::{coolboost, thermal_profile};
use std::path::{Path, PathBuf};

/// Fan control modes
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FanMode {
    Auto,
    Max,
    Custom(u8, u8), // cpu_percent, gpu_percent
}

/// Sets the EC's own fan preset through the privileged helper.
///
/// Auto and Max are firmware modes and safe; Custom is refused, see
/// `set_fan_mode_inner`.
///
/// This used to have a waking sibling that bounced the WMI ThermalProfile
/// index to kick the EC's dynamic curve into life. That wake is gone. It was a
/// workaround for a fan stall this project measured and then retracted (0 RPM
/// at idle is the firmware curve working, not a stall), and the only caller
/// that still used it was the reconciler, where bouncing the index would have
/// moved the user's visible power mode as a side effect of a background fan
/// write, and a failed restore would have left the machine in a different
/// mode whose different plan the next tick would then apply.
pub fn set_fan_mode(mode: FanMode) -> Result<(), String> {
    set_fan_mode_inner(mode)
}

/// Whether `set_fan_mode` refuses both EC presets on this machine: a model
/// whose EC is known to disagree with the PH315-54 bytes, with no predator_v4
/// PWM path to fall back on. Mirrors the `KnownIncompatible` arm below, so
/// the Fan Control page can say so instead of letting a chosen Max sit
/// unapplied with only a log line to explain it.
pub fn presets_refused(
    status: crate::hardware::capabilities::FanPresetStatus,
    pwm: bool,
) -> bool {
    status == crate::hardware::capabilities::FanPresetStatus::KnownIncompatible && !pwm
}

fn set_fan_mode_inner(mode: FanMode) -> Result<(), String> {
    crate::hardware::applog::info(&format!("fan: mode {mode:?}"));
    use crate::hardware::capabilities::FanPresetStatus;

    let action = match mode {
        FanMode::Auto => HelperAction::FanAuto,
        FanMode::Max => HelperAction::FanMax,
        FanMode::Custom(_, _) => return Err(crate::i18n::t("fan_note").to_string()),
    };
    // The bytes this write sends were only ever hand-verified on a PH315-54
    // (see `get_fan_mode`'s doc comment) - see
    // `capabilities::fan_preset_status_for` for the full per-model picture.
    match crate::hardware::capabilities::get().fan_preset_status {
        // A real report (issue #1) already confirmed this model's EC
        // firmware disagrees with the PH315-54 values - sending them does
        // nothing trustworthy, so refuse instead of pretending it worked.
        // Unless the kernel exposes the predator_v4 PWM path: there the
        // same two presets exist as WMI fan-behavior modes (verified on a
        // PH16-71 - full speed ~6000 RPM, auto back to the EC curve).
        FanPresetStatus::KnownIncompatible => {
            if pwm_available() {
                return match mode {
                    FanMode::Auto => set_pwm_auto(),
                    _ => set_pwm_full_speed(),
                };
            }
            return Err(crate::i18n::t("fan_ec_incompatible").to_string());
        }
        // No report either way. Withholding fan control on every unlisted
        // model would be worse than an unverified write, so still send it -
        // just make the gap visible instead of assuming it behaves the same
        // everywhere.
        FanPresetStatus::Unverified => {
            // The official app never writes EC fan bytes on the predator_v4
            // generation, it only drives the WMI fan-behavior method that the
            // kernel's PWM path wraps. When that path is there, use it: the
            // EC preset bytes were measured to move no air on the PH16-71
            // and only flash the mode key (issue #82 reports the same).
            if pwm_available() {
                return match mode {
                    FanMode::Auto => set_pwm_auto(),
                    _ => set_pwm_full_speed(),
                };
            }
            crate::hardware::applog::info(&format!(
                "fan preset bytes are unverified on this model ({}); sending the \
                 PH315-54 values anyway",
                crate::hardware::capabilities::get().model
            ));
        }
        FanPresetStatus::Verified => {}
    }
    // On this chassis the EC has two internal fan-control states: a static
    // preset (all `FanAuto`'s own write can ever reach on its own - two
    // fixed setpoints, no real curve) and a dynamic one that actually
    // follows load. The only known way to switch it into the dynamic state
    // is a real transition on the WMI `ThermalProfile` index - confirmed by
    // hand, see `PROTOCOLO-HARDWARE.md` §9.2. Only Auto needs this: Max is
    // supposed to sit at its fixed setpoint, not follow a curve.
    crate::hardware::helper::execute(action, &[])
}


/// Reads back the firmware fan mode actually active right now (EC offsets
/// 0x21/0x22, the same ones `set_fan_mode`'s Auto/Max write) - `None` if
/// unreadable or the bytes don't match either known written value. This is
/// what makes the fan-control page trustworthy: the physical Predator key
/// on the keyboard also flips this mode directly at the EC level (through
/// facer.ko, entirely outside this app), so "whatever we last wrote"
/// wouldn't be enough - only reading the EC back catches that too.
/// Verified by hand: writing Auto then reading back gives (0x50, 0x54)
/// exactly; writing Max gives (0x60, 0x58) exactly, both stable.
pub fn get_fan_mode() -> Option<FanMode> {
    match HelperFanMode::parse(&crate::hardware::helper::read(HelperAction::FanModeRead)?)? {
        HelperFanMode::Automatic => Some(FanMode::Auto),
        HelperFanMode::Maximum => Some(FanMode::Max),
    }
}

/// Where CoolBoost lives on this machine, or `None` when it is not offered.
///
/// The facer `coolboost` attribute comes first: it wraps the WMI call the
/// Windows app uses, and facer creates it only where the firmware answers
/// (issues #97/#103). Without it, the raw EC byte at 0x10 is used only on
/// `dmi::COOLBOOST_EC_MODELS`, and only with `/dev/ec` present. The helper
/// picks the same backend with the same rule (`coolboost::backend`).
pub fn coolboost_backend() -> Option<coolboost::Backend> {
    choose_coolboost_backend(
        coolboost_attr().exists(),
        Path::new("/dev/ec").exists(),
        predator_sense_protocol::dmi::product_name(),
    )
}

fn choose_coolboost_backend(
    wmi_attr_exists: bool,
    ec_device_exists: bool,
    product: &str,
) -> Option<coolboost::Backend> {
    match coolboost::backend(wmi_attr_exists, product)? {
        coolboost::Backend::Ec if !ec_device_exists => None,
        backend => Some(backend),
    }
}

fn coolboost_attr() -> PathBuf {
    Path::new(thermal_profile::SYSFS_ROOT).join(coolboost::SYSFS_ATTR)
}

/// Toggle CoolBoost on/off.
///
/// Refused off `caps.coolboost`. Checked here rather than only where the
/// switch is built, so every caller (the AI assistant included) gets the
/// same answer. The write always goes through the privileged helper, which
/// picks the WMI attribute or the EC byte by the same rule and refuses
/// anywhere else.
pub fn set_coolboost(enabled: bool) -> Result<(), String> {
    if !crate::hardware::capabilities::get().coolboost {
        return Err(coolboost_unsupported());
    }
    crate::hardware::helper::write_switch(HelperAction::CoolBoost, enabled)
}

/// Read CoolBoost state.
///
/// `None` when CoolBoost is not offered here or the read failed. This used to
/// turn a failed read into `false`, so the page showed Off with CoolBoost on
/// and nothing in the log said why (issue #103). The failure is logged and
/// the caller decides what to show. The WMI attribute is world-readable, so
/// it is read directly; the EC byte needs the helper.
pub fn get_coolboost() -> Option<bool> {
    if !crate::hardware::capabilities::get().coolboost {
        return None;
    }
    let state = match coolboost_backend()? {
        coolboost::Backend::Wmi => std::fs::read_to_string(coolboost_attr())
            .ok()
            .and_then(|raw| coolboost::parse_state(&raw)),
        coolboost::Backend::Ec => {
            crate::hardware::helper::read_switch(HelperAction::CoolBoostRead)
        }
    };
    if state.is_none() {
        crate::hardware::applog::error("CoolBoost: reading the state failed");
    }
    state
}

fn coolboost_unsupported() -> String {
    format!(
        "CoolBoost has no WMI attribute here and its EC byte is only confirmed on {:?}; this is '{}'",
        predator_sense_protocol::dmi::COOLBOOST_EC_MODELS,
        crate::hardware::capabilities::get().model
    )
}

/// True if the kernel exposes hwmon PWM control (kernel >= 6.14 + ACER_CAP_PWM model).
/// EXPERIMENTAL — only available on a subset of Predator/Nitro models.
pub fn pwm_available() -> bool {
    crate::hardware::helper::read(HelperAction::PwmAvailable)
        .map(|value| value == "1")
        .unwrap_or(false)
}

/// Set CPU/GPU fan speed as a percentage (0-100). Writes hwmon pwm (0-255).
/// Switches the fan to manual/custom mode first.
pub fn set_pwm_percent(cpu_pct: u8, gpu_pct: u8) -> Result<(), String> {
    crate::hardware::applog::info(&format!(
        "fan: manual pwm cpu={cpu_pct}% gpu={gpu_pct}%"
    ));
    let manual = PwmControlMode::Manual.as_str();
    crate::hardware::helper::execute(HelperAction::PwmCpuEnable, &[manual])?;
    crate::hardware::helper::execute(HelperAction::PwmGpuEnable, &[manual])?;
    let cpu = (u16::from(cpu_pct).min(PERCENT_MAX) * PWM_VALUE_MAX) / PERCENT_MAX;
    let gpu = (u16::from(gpu_pct).min(PERCENT_MAX) * PWM_VALUE_MAX) / PERCENT_MAX;
    crate::hardware::helper::execute(HelperAction::PwmCpu, &[&cpu.to_string()])?;
    crate::hardware::helper::execute(HelperAction::PwmGpu, &[&gpu.to_string()])?;
    Ok(())
}

/// Restore automatic fan control (pwm_enable=2) on both fans.
///
/// This used to be followed by a thermal-profile bounce, on the belief that
/// `pwm_enable = 2` left the EC in a static state reporting 0 RPM until the
/// profile index was transitioned. Re-measured on a PH16-71: that was a
/// misdiagnosis. 0 RPM at idle is the firmware curve working - this chassis
/// runs fanless when cool - and the fans ramp on their own under load with no
/// bounce at all (0 RPM at 42 C idle, unchanged by a bounce; 2913/2902 RPM at
/// 91 C under load). The bounce was a visible mode-key flicker and a chance of
/// being left in the wrong profile, bought nothing, and is gone.
pub fn set_pwm_auto() -> Result<(), String> {
    crate::hardware::applog::info("fan: firmware curve (pwm_enable=2)");
    let automatic = PwmControlMode::Automatic.as_str();
    crate::hardware::helper::execute(HelperAction::PwmCpuEnable, &[automatic])?;
    crate::hardware::helper::execute(HelperAction::PwmGpuEnable, &[automatic])?;
    Ok(())
}

/// Firmware "max fan" through the PWM path: fan-behavior mode 0 (turbo /
/// full speed) on both fans - what the physical Turbo key selects.
pub fn set_pwm_full_speed() -> Result<(), String> {
    let full = PwmControlMode::FullSpeed.as_str();
    crate::hardware::helper::execute(HelperAction::PwmCpuEnable, &[full])?;
    crate::hardware::helper::execute(HelperAction::PwmGpuEnable, &[full])?;
    Ok(())
}

/// Which temperature the software curve should answer to.
///
/// The hotter of the two, because the curve drives one speed for both fans and
/// the discrete GPU is the half that was ignored entirely: a machine loading
/// the GPU with an idle CPU got no fan response at all, on every model, which
/// is the dangerous direction of that bug.
///
/// Deliberately not a per-fan curve. Whether the two fans are thermally
/// independent is a property of each chassis's heatsink, and several Acer
/// designs share heatpipes across both dies, where driving the GPU fan from
/// GPU temperature alone would starve the CPU under load. This app runs on
/// hardware that cannot all be measured, so it takes the safe reading rather
/// than assuming a layout.
///
/// A `None` GPU is the common case, not an error: no discrete GPU, no
/// `nvidia-smi`, or an AMD card. A dGPU parked in D3cold can report `0`, which
/// simply loses the comparison.
pub fn curve_input_temp(cpu: Option<f64>, gpu: Option<f64>) -> Option<f64> {
    match (cpu, gpu) {
        (Some(cpu), Some(gpu)) => Some(cpu.max(gpu)),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// The 6 fixed temperature breakpoints (<45/<55/<65/<75/<85/85+ °C) the
/// software auto-curve steps through. Not user-editable, only the percent
/// each step applies is (see `config::fan_curve_points`, issue #59).
pub const FAN_CURVE_BREAKPOINTS_C: [f64; 5] = [45.0, 55.0, 65.0, 75.0, 85.0];

/// Original hardcoded curve, kept as the default for anyone who never opens
/// the new per-step editor in Fan Control.
pub const DEFAULT_FAN_CURVE: [u8; 6] = [25, 35, 50, 65, 80, 100];

/// CPU-temperature to fan-speed curve (percent) for the software auto-curve
/// toggle on the Fan Control page, using the given 6 step percentages
/// (`config::fan_curve_points`) against the fixed breakpoints above.
pub fn fan_curve_pct(temp_c: f64, steps: &[u8; 6]) -> u8 {
    for (i, &breakpoint) in FAN_CURVE_BREAKPOINTS_C.iter().enumerate() {
        if temp_c < breakpoint {
            return steps[i];
        }
    }
    steps[5]
}

/// Temperature at which the curve takes manual control back after handing the
/// fans to the firmware, or `None` for a curve that is zero everywhere.
///
/// Deliberately not the boundary of the zero region, and not that boundary
/// plus a couple of degrees. With the fans stopped the temperature climbs past
/// any small buffer on its own, and the first non-zero step then pulls it
/// straight back below the boundary, so the machine alternates between silence
/// and a spinning fan for as long as it sits idle. Measured on a PH16-71 with
/// a 3 C buffer and a `[0, 35, ...]` curve: 0 RPM at 45 C, 2500 RPM at 48 C,
/// back to 0 RPM at 45 C, on a roughly one-minute cycle. A fan that cycles is
/// worse than a fan that holds a low speed.
///
/// So the whole first non-zero band is left to the firmware, whose own ramp is
/// gentler than any step here, and the curve resumes at the top of that band.
/// The result is the wide asymmetric gap that hardware zero-RPM modes use
/// (stop low, start high): with `[0, 35, 50, ...]` the fans are the firmware's
/// below 55 C and the curve's above it, and once the curve has them it keeps
/// them until the temperature falls back under 45 C. At idle the firmware
/// simply holds the temperature inside that band and nothing cycles; under a
/// real load the temperature crosses the top in seconds.
pub fn curve_resume_c(steps: &[u8; 6]) -> Option<f64> {
    let first_active = steps.iter().position(|&pct| pct != 0)?;
    // A curve whose only non-zero step is the top one resumes at that step's
    // own boundary: there is no band above it to defer to.
    Some(FAN_CURVE_BREAKPOINTS_C[first_active.min(FAN_CURVE_BREAKPOINTS_C.len() - 1)])
}

/// The temperature below which this curve leaves the fans to the firmware
/// whatever state they are already in.
///
/// Not the same as [`curve_resume_c`], and anything that draws a curve
/// needs the difference. Below the value returned here `fan_curve_pct` is
/// zero, so `curve_action` hands the fans over however they are running.
/// Between here and `curve_resume_c` the firmware keeps them only if it
/// already has them; otherwise the curve drives its first non-zero step.
///
/// `None` both when the first step is not zero and when every step is
/// zero. A caller that cares must tell those apart: an all-zero curve is
/// the firmware's at every temperature.
pub fn curve_zero_region_top_c(steps: &[u8; 6]) -> Option<f64> {
    if steps[0] != 0 {
        return None;
    }
    // `steps[0] == 0` puts the first non-zero step at index 1 or later, so
    // the subtraction cannot underflow.
    steps
        .iter()
        .position(|&pct| pct != 0)
        .map(|first| FAN_CURVE_BREAKPOINTS_C[first - 1])
}

/// What the software curve should do on this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurveAction {
    /// Hand both fans to the firmware curve.
    ///
    /// This is the only way to reach 0 RPM. A manual `pwm` of 0 is not off:
    /// the EC holds a floor, measured at ~1670 RPM on a PH16-71 at idle and
    /// under load alike, so a user who sets a step to 0% gets a spinning fan
    /// unless the firmware takes over. Below its own threshold the firmware
    /// runs the machine genuinely fanless (0 RPM up to ~48 C on that chassis),
    /// which is what 0% is asking for.
    Firmware,
    /// Drive both fans at this percentage.
    Manual(u8),
    /// Write nothing. Either the firmware already has the fans and the curve
    /// still wants 0%, or the temperature has not yet cleared the hysteresis
    /// band, and taking manual control back would undo the silence.
    Hold,
}

/// What the curve last successfully applied to the hardware.
///
/// `Unknown` covers startup and any write that failed. The hardware then holds
/// whatever the firmware, a previous session or another writer left, so the
/// curve has to assert itself rather than trust a value it never managed to
/// apply. That distinction is load-bearing: a flag saying "handed off" while
/// the write actually failed is how the curve and the hardware came to
/// disagree silently, with the app convinced it had done something it had not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanState {
    Unknown,
    Firmware,
    Manual(u8),
}

/// Whether `action` still needs to reach the hardware.
///
/// The curve runs every few seconds and its answer rarely changes, so without
/// this check every tick spent four privileged helper round trips restating
/// the percentage already in force: 84 writes in 6.5 idle minutes, measured.
pub fn needs_write(action: CurveAction, applied: FanState) -> bool {
    match (action, applied) {
        (CurveAction::Hold, _) => false,
        (CurveAction::Firmware, FanState::Firmware) => false,
        (CurveAction::Manual(wanted), FanState::Manual(in_force)) => wanted != in_force,
        _ => true,
    }
}

/// How often the reconciler tick runs. Shared with the back-off below so the
/// two cannot drift apart if one of them is ever retuned.
pub const RECONCILE_TICK_S: u32 = 3;

/// Consecutive failed writes after which the reconciler stops trying on every
/// tick.
pub const BACKOFF_AFTER_FAILURES: u32 = 3;

/// Ticks between attempts once backed off, i.e. 30 s.
pub const BACKOFF_TICKS: u32 = 30 / RECONCILE_TICK_S;

/// Whether the reconciler may attempt a hardware write on this tick.
///
/// Some failures never clear on their own, and the reconciler cannot tell
/// those apart from a transient one: a model whose EC refuses the preset bytes
/// rejects every attempt, and an unreachable privileged helper means each
/// attempt spawns a fresh pkexec, so a fresh authentication dialog, for a fan
/// write the user never asked for. Retrying that every three seconds for the
/// life of the session is the harm; slowing to one attempt every 30 s keeps
/// the retry without the cost. Only a write that actually succeeded resets the
/// counter, since anything else would restart the storm.
pub fn may_attempt_write(consecutive_failures: u32, ticks_since_attempt: u32) -> bool {
    consecutive_failures < BACKOFF_AFTER_FAILURES || ticks_since_attempt >= BACKOFF_TICKS
}

/// Decides between the firmware curve and a manual percentage, given where the
/// temperature is and whether the firmware currently has control.
///
/// A step of 0% means "stop", which only the firmware can do. Coming back out
/// of that needs the hysteresis buffer, or a temperature hovering at the
/// boundary would hand the fans back and forth every tick.
pub fn curve_action(temp_c: f64, steps: &[u8; 6], handed_off: bool) -> CurveAction {
    if fan_curve_pct(temp_c, steps) == 0 {
        // Nothing to write once the firmware already has it.
        return if handed_off {
            CurveAction::Hold
        } else {
            CurveAction::Firmware
        };
    }
    // Once the firmware has them, it keeps them until the temperature clears
    // the whole first non-zero band. See curve_resume_c for why that is the
    // band and not the boundary.
    //
    // `steps[0] == 0` guards the case where the user edits the zero step away
    // while the firmware holds the fans: there is no longer a band to defer,
    // they have asked for manual control at this temperature, and making them
    // wait for a boundary their curve no longer has would look like the
    // setting being ignored.
    if handed_off
        && steps[0] == 0
        && curve_resume_c(steps).map_or(true, |resume| temp_c < resume)
    {
        return CurveAction::Hold;
    }
    CurveAction::Manual(fan_curve_pct(temp_c, steps))
}

/// Whether a plan's target depends on the temperature. Only a curve's does,
/// so only a curve makes the reconciler ask the GPU for one.
pub fn plan_reads_temperature(plan: crate::config::FanPlan) -> bool {
    matches!(plan, crate::config::FanPlan::Curve { .. })
}

/// Resolves a mode's plan into what the reconciler should do this tick.
///
/// `temp_c` is the hotter die from `curve_input_temp`. `handed_off` is whether
/// the firmware currently holds the fans, which only `Curve` and `Automatic`
/// care about.
pub fn plan_target(
    plan: crate::config::FanPlan,
    temp_c: Option<f64>,
    handed_off: bool,
) -> CurveAction {
    use crate::config::FanPlan;
    match plan {
        FanPlan::Automatic => {
            if handed_off {
                CurveAction::Hold
            } else {
                CurveAction::Firmware
            }
        }
        FanPlan::Max => CurveAction::Manual(100),
        // 0% means "stop", and a manual pwm of 0 is not off (see
        // `CurveAction::Firmware`), so a fixed 0 takes the same handoff a 0%
        // curve step does. Without it the Custom slider at 0 left the fans
        // spinning at the EC floor for good, while the same 0 as a curve step
        // reached true 0 RPM.
        FanPlan::Fixed { percent: 0 } => {
            if handed_off {
                CurveAction::Hold
            } else {
                CurveAction::Firmware
            }
        }
        FanPlan::Fixed { percent } => CurveAction::Manual(percent.min(100)),
        FanPlan::Curve { steps } => match temp_c {
            Some(temp_c) => curve_action(temp_c, &steps, handed_off),
            // No sensor: writing a guessed percentage is how fans get pinned.
            None => CurveAction::Hold,
        },
    }
}

/// How far below the border of the band a curve has applied the temperature
/// must fall before the curve steps down to the band under it.
///
/// Measured on a PH16-71 on 2026-10-21: Balanced on a `[25, 40, ...]` curve
/// with the CPU hovering near 45 C switched the fans between 25 % and 40 %
/// (pwm 64 and 102) ten times in about 3.5 minutes, roughly every 20 s.
/// Stepping up stays immediate, since that is the direction that protects
/// the machine.
///
/// Only between two non-zero steps. The border of a zero band keeps
/// `curve_resume_c`, whose own comment records why a 3 C buffer there made
/// the fans cycle.
pub const CURVE_HYSTERESIS_C: f64 = 3.0;

/// Which of the six steps a temperature falls in, without hysteresis.
pub fn curve_band(temp_c: f64) -> usize {
    FAN_CURVE_BREAKPOINTS_C.iter().take_while(|&&border| temp_c >= border).count()
}

/// The step the curve should apply, given the step it applied last
/// (`applied_band`, `None` when it has not applied one of this curve's).
///
/// A rise is followed at once. A fall moves down only through borders the
/// temperature has dropped `CURVE_HYSTERESIS_C` below, so a jump of several
/// bands lands on the right one in a single step.
pub fn curve_band_held(temp_c: f64, steps: &[u8; 6], applied_band: Option<usize>) -> usize {
    let band = curve_band(temp_c);
    let Some(applied) = applied_band else {
        return band;
    };
    if band >= applied || steps[band] == 0 {
        return band;
    }
    let held = curve_band(temp_c + CURVE_HYSTERESIS_C).min(applied);
    if steps[held] == 0 {
        band
    } else {
        held
    }
}

/// Readings the down-step decision averages: about 15 s at the 3 s tick.
pub const CURVE_SMOOTHING_READINGS: usize = 5;

/// Seconds a curve step is kept after it was written before the curve may
/// step down from it.
///
/// Hysteresis alone was not enough. Measured on a PH16-71 on 2026-10-21
/// over 30 minutes of normal use (Balanced, `[25, 40, 50, 60, 90, 100]`):
/// with the 3 C margin still 19 changes between pwm 64 and 102 in 17
/// minutes, because the hottest core jumps several degrees on small loads.
/// So a step down also waits a minute and looks at the mean of the last
/// `CURVE_SMOOTHING_READINGS` readings. A step up still uses the current
/// reading at once.
pub const CURVE_MIN_HOLD_S: f64 = 60.0;

/// The step a curve applied, and what the down-step decision needs about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveHold {
    pub band: usize,
    /// Monotonic seconds of the write that applied `band`.
    pub applied_at_s: f64,
    pub now_s: f64,
    /// Mean of the last readings, see `CurveReadings`.
    pub mean_c: f64,
}

/// The step the curve should apply: up at once on the current reading;
/// down only after `CURVE_MIN_HOLD_S`, and then by `curve_band_held` on the
/// mean. A fall into a 0 % band is not held (see `CURVE_HYSTERESIS_C`).
pub fn curve_band_target(temp_c: f64, steps: &[u8; 6], hold: Option<CurveHold>) -> usize {
    let band = curve_band(temp_c);
    let Some(hold) = hold else {
        return band;
    };
    if band >= hold.band || steps[band] == 0 {
        return band;
    }
    if hold.now_s - hold.applied_at_s < CURVE_MIN_HOLD_S {
        return hold.band;
    }
    // Never below the current reading's band: a cool mean must not undercut
    // a temperature that is already climbing again. Never above the applied
    // one: this is the down path, and only the current reading steps up.
    curve_band_held(hold.mean_c, steps, Some(hold.band)).max(band).min(hold.band)
}

static CURVE_HISTORY_STALE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Makes the reconciler drop its curve readings and remembered step on its
/// next tick: after a suspend they describe a machine that has since cooled.
pub fn forget_curve_history() {
    CURVE_HISTORY_STALE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `forget_curve_history` was called since the last call here.
pub fn take_curve_history_stale() -> bool {
    CURVE_HISTORY_STALE.swap(false, std::sync::atomic::Ordering::Relaxed)
}

/// The last `CURVE_SMOOTHING_READINGS` curve inputs, for one mode and curve.
#[derive(Debug, Default)]
pub struct CurveReadings {
    key: Option<(Option<crate::hardware::profile::PowerProfile>, [u8; 6])>,
    readings: std::collections::VecDeque<f64>,
}

impl CurveReadings {
    /// Adds a reading and returns the mean of the window, starting over
    /// when the mode or the curve changed.
    pub fn push(
        &mut self,
        mode: Option<crate::hardware::profile::PowerProfile>,
        steps: &[u8; 6],
        temp_c: f64,
    ) -> f64 {
        if self.key != Some((mode, *steps)) {
            self.clear();
            self.key = Some((mode, *steps));
        }
        if self.readings.len() == CURVE_SMOOTHING_READINGS {
            self.readings.pop_front();
        }
        self.readings.push_back(temp_c);
        self.readings.iter().sum::<f64>() / self.readings.len() as f64
    }

    /// For a tick that is not running a curve, so a later one starts fresh.
    pub fn clear(&mut self) {
        self.key = None;
        self.readings.clear();
    }
}

/// `plan_target` with hysteresis, smoothing and a minimum hold for a curve.
/// See `curve_band_target`.
pub fn plan_target_held(
    plan: crate::config::FanPlan,
    temp_c: Option<f64>,
    handed_off: bool,
    hold: Option<CurveHold>,
) -> CurveAction {
    if let (crate::config::FanPlan::Curve { steps }, Some(temp_c)) = (plan, temp_c) {
        let band = curve_band_target(temp_c, &steps, hold);
        if band != curve_band(temp_c) {
            return CurveAction::Manual(steps[band]);
        }
    }
    plan_target(plan, temp_c, handed_off)
}

/// The curve step the reconciler last applied, and for which mode and curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveMemory {
    pub mode: Option<crate::hardware::profile::PowerProfile>,
    pub steps: [u8; 6],
    pub band: usize,
    /// Monotonic seconds of the write.
    pub applied_at_s: f64,
}

/// The band to hold against, or `None` when the memory no longer describes
/// what is in force: a different mode or an edited curve (which then takes
/// effect at once), or fans that are no longer at that step's percent
/// because another plan, a failed write or the firmware has them.
pub fn remembered_band(
    memory: Option<CurveMemory>,
    mode: Option<crate::hardware::profile::PowerProfile>,
    steps: &[u8; 6],
    applied: FanState,
) -> Option<usize> {
    let memory = memory?;
    (memory.mode == mode
        && memory.steps == *steps
        && applied == FanState::Manual(steps[memory.band]))
        .then_some(memory.band)
}

/// Read current CPU/GPU fan PWM as percentage (0-100), if available.
pub fn get_pwm_percent() -> Option<(u8, u8)> {
    let cpu: u16 = crate::hardware::helper::read(HelperAction::PwmCpuRead)?
        .parse()
        .ok()?;
    let gpu: u16 = crate::hardware::helper::read(HelperAction::PwmGpuRead)?
        .parse()
        .ok()?;
    Some((
        ((cpu * PERCENT_MAX) / PWM_VALUE_MAX) as u8,
        ((gpu * PERCENT_MAX) / PWM_VALUE_MAX) as u8,
    ))
}

/// What holds the fans right now, read back from the hardware.
///
/// The reconciler's `FanState` starts `Unknown`, which reads as a
/// disagreement, so its first tick wrote unconditionally even for an
/// `Automatic` plan on a machine the firmware was already governing: a
/// pointless `pwm_enable=2` on PWM hardware, and on EC-only hardware a preset
/// write seconds after every launch for a user who configured nothing.
///
/// `Unknown` is still the answer whenever the reading does not map onto
/// something the reconciler itself could have written, because then it has to
/// assert rather than assume. A manual duty read back can also be a percent
/// off what was written, since the percent-to-pwm conversion is lossy, which
/// costs one corrective write and no more.
pub fn observe_fan_state(pwm_available: bool) -> FanState {
    if pwm_available {
        let enable = crate::hardware::helper::read(HelperAction::PwmCpuEnableRead);
        return match enable.as_deref().map(str::trim) {
            Some(mode) if mode == PwmControlMode::Automatic.as_str() => FanState::Firmware,
            Some(mode) if mode == PwmControlMode::Manual.as_str() => {
                match get_pwm_percent() {
                    Some((cpu, _)) => FanState::Manual(cpu),
                    None => FanState::Unknown,
                }
            }
            // Full speed, or anything unrecognised: not a state the
            // reconciler writes on this hardware, so it is not a state it may
            // claim to be holding.
            _ => FanState::Unknown,
        };
    }
    match get_fan_mode() {
        Some(FanMode::Auto) => FanState::Firmware,
        // The Max preset is what `write_for` sends for any manual target on
        // this hardware, and 100 is the only manual target that can reach it.
        Some(FanMode::Max) => FanState::Manual(100),
        _ => FanState::Unknown,
    }
}

/// The plan bound to a raw mode id, for callers that already have the id.
pub fn plan_for_id(
    plans: &[crate::config::FanBinding],
    mode: &str,
) -> Option<crate::config::FanPlan> {
    plans
        .iter()
        .find(|binding| binding.mode == mode)
        .map(|binding| binding.plan)
}

/// `plans` with `mode` bound to `plan`, adding the binding if it is new.
pub fn with_plan(
    plans: &[crate::config::FanBinding],
    mode: &str,
    plan: crate::config::FanPlan,
) -> Vec<crate::config::FanBinding> {
    let mut updated: Vec<crate::config::FanBinding> = plans
        .iter()
        .filter(|binding| binding.mode != mode)
        .cloned()
        .collect();
    updated.push(crate::config::FanBinding {
        mode: mode.to_string(),
        plan,
    });
    updated
}

/// Writes a plan for `profile` into the config. Intent only: the reconciler
/// notices on its next tick and performs any hardware write.
pub fn set_plan_for(
    profile: Option<crate::hardware::profile::PowerProfile>,
    plan: crate::config::FanPlan,
) -> Result<(), String> {
    let Some(profile) = profile else {
        return Err("fan plan: no active power mode".into());
    };
    let mut cfg = crate::config::load_app_config();
    cfg.fan_plans = with_plan(&cfg.fan_plans, profile.to_id(), plan);
    crate::config::save_app_config(&cfg)
}

/// The plan bound to `profile`, or `Automatic` when there is none.
///
/// `Automatic` is the safe fallback in every unknown case: the firmware can
/// always cool the machine, and it is also what an un-migrated config means.
pub fn plan_for(
    profile: Option<crate::hardware::profile::PowerProfile>,
    plans: &[crate::config::FanBinding],
) -> crate::config::FanPlan {
    let Some(profile) = profile else {
        return crate::config::FanPlan::Automatic;
    };
    plan_for_id(plans, profile.to_id()).unwrap_or(crate::config::FanPlan::Automatic)
}

/// Builds the initial per-mode plans from the pre-existing global fan
/// settings.
///
/// The aim is that migrating leaves the machine behaving as it would have
/// after its next profile switch, rather than literally unchanged in the
/// instant it runs: a stored `fan_mode` of "max" was always going to be
/// overwritten by the next `set_profile`, so it is not preserved. See the
/// comment in the body for why that is the honest reading.
///
/// The only writer of `fan_plans` that reads the legacy global fields, so the
/// reconciler itself never has to consult two sources. `fan_curve_points` has
/// one other reader, the Fan Control page, which uses it as the seed for a
/// mode that has never had a curve; `fan_auto_curve_enabled` has no reader
/// outside this function and nothing writes it but the tests below, so it is
/// only ever whatever an older config.json already held.
pub fn migrate_plans(cfg: &crate::config::AppConfig) -> Vec<crate::config::FanBinding> {
    use crate::config::{FanBinding, FanPlan};
    use crate::hardware::profile::PowerProfile;

    // The software curve was global: its timer wrote whichever mode was
    // active, every tick, so Curve on all five modes is exactly the old
    // steady state.
    //
    // A saved `fan_mode` is not, and carrying it to every mode would be the
    // worse error. `set_profile` wrote a fan mode on every profile switch, so
    // a stored "max" survived only until the next switch, and on Eco, Quiet
    // and Balanced the behaviour a user actually had was Auto. Carrying it
    // across would leave the two modes whose purpose is silence running at
    // full speed for someone who changed nothing. So everything except the
    // curve resolves per mode through `fan_mode_for`, which is precisely what
    // a profile switch used to force.
    let global = cfg
        .fan_auto_curve_enabled
        .then(|| FanPlan::Curve { steps: cfg.fan_curve_points });

    [
        PowerProfile::Eco,
        PowerProfile::Quiet,
        PowerProfile::Balanced,
        PowerProfile::Performance,
        PowerProfile::Turbo,
    ]
    .into_iter()
    .map(|profile| FanBinding {
        mode: profile.to_id().to_string(),
        plan: global.unwrap_or_else(|| {
            plan_from_fan_mode(crate::hardware::profile::fan_mode_for(
                profile,
                cfg.keep_fan_auto_in_performance,
            ))
        }),
    })
    .collect()
}

/// The mode plans this config should have once its "keep the fan on Auto in
/// Performance and Turbo" setting has changed (issue #41).
///
/// Only those two modes are rebound: they are the only ones the setting has
/// ever spoken for, and every other mode's plan is the user's own. Migration
/// reads the same setting, but it runs once, so without this the switch would
/// be remembered and never acted on for anyone whose plans already exist.
pub fn plans_with_keep_fan_auto(
    cfg: &crate::config::AppConfig,
) -> Vec<crate::config::FanBinding> {
    use crate::hardware::profile::PowerProfile;

    if cfg.fan_plans.is_empty() {
        // Nothing to rebind yet. Migration answers the same question and also
        // carries the other three modes' legacy settings across, which
        // rebinding two modes here would strand.
        return migrate_plans(cfg);
    }
    let mut updated = cfg.fan_plans.clone();
    for profile in [PowerProfile::Performance, PowerProfile::Turbo] {
        let plan = plan_from_fan_mode(crate::hardware::profile::fan_mode_for(
            profile,
            cfg.keep_fan_auto_in_performance,
        ));
        updated = with_plan(&updated, profile.to_id(), plan);
    }
    updated
}

/// The plan that expresses a firmware fan mode, for the callers that have to
/// bridge the two vocabularies.
fn plan_from_fan_mode(mode: FanMode) -> crate::config::FanPlan {
    match mode {
        FanMode::Auto => crate::config::FanPlan::Automatic,
        FanMode::Max => crate::config::FanPlan::Max,
        // `fan_mode_for` never returns Custom. Automatic is the safe answer
        // for anything this mapping cannot express, the same fallback
        // `plan_for` uses for an unknown mode.
        FanMode::Custom(_, _) => crate::config::FanPlan::Automatic,
    }
}

/// Narrows a plan to what this machine can actually do.
///
/// Where a bar of an EC-only curve flips from Automatic to Max, in percent.
/// A curve copied from a machine with PWM keeps its shape: the bars at or above
/// this become Max, the lower ones Automatic.
pub const EC_LEVEL_THRESHOLD_PCT: u8 = 50;

/// How far below a Max band's lower edge the EC curve keeps Max once it has
/// it, in degrees. Max cools quickly, so without a gap a temperature sitting
/// on the edge would flip the EC between its two presets every few seconds.
pub const EC_LEVEL_HYSTERESIS_C: f64 = 5.0;

/// `steps` with every bar either 0 (Automatic) or 100 (Max), which is all an
/// EC with no per-fan PWM can do.
pub fn snap_to_levels(steps: [u8; 6]) -> [u8; 6] {
    steps.map(|pct| if pct >= EC_LEVEL_THRESHOLD_PCT { 100 } else { 0 })
}

/// What a plan means on this hardware.
///
/// `Fixed` needs per-fan PWM. Without `ACER_CAP_PWM` there is no `pwm1` to
/// write, so it is unreachable through the UI, but it can still arrive in a
/// config copied from a machine that has it. Resolving to `Automatic` keeps
/// the fans governed by something rather than leaving a plan that silently
/// does nothing.
///
/// `Curve` survives without PWM as a two-level curve: each temperature band is
/// the EC's Automatic or its Max preset, nothing in between (see
/// `ec_levels_action`). Its bars are snapped to those two levels.
pub fn plan_for_hardware(
    plan: crate::config::FanPlan,
    pwm_available: bool,
) -> crate::config::FanPlan {
    use crate::config::FanPlan;
    match plan {
        FanPlan::Fixed { .. } if !pwm_available => FanPlan::Automatic,
        FanPlan::Curve { steps } if !pwm_available => FanPlan::Curve {
            steps: snap_to_levels(steps),
        },
        other => other,
    }
}

/// The two-level curve of an EC with no per-fan PWM: Max in a Max band,
/// Automatic in an Automatic one, and Max kept for `EC_LEVEL_HYSTERESIS_C`
/// below the band it started in.
///
/// `handed_off` is whether the EC currently holds the fans in Automatic.
pub fn ec_levels_action(temp_c: f64, steps: &[u8; 6], handed_off: bool) -> CurveAction {
    if fan_curve_pct(temp_c, steps) >= EC_LEVEL_THRESHOLD_PCT {
        return CurveAction::Manual(100);
    }
    if handed_off {
        return CurveAction::Hold;
    }
    // Max is in force: keep it until the temperature has cleared the band it
    // came from by the hysteresis gap, so it does not chatter on the edge.
    if fan_curve_pct(temp_c + EC_LEVEL_HYSTERESIS_C, steps) >= EC_LEVEL_THRESHOLD_PCT {
        CurveAction::Hold
    } else {
        CurveAction::Firmware
    }
}

/// `plan_target`, for the hardware the reconciler is really on: an EC-only
/// machine runs a curve by its own two-level rule.
pub fn target_for_hardware(
    plan: crate::config::FanPlan,
    temp_c: Option<f64>,
    handed_off: bool,
    pwm_available: bool,
) -> CurveAction {
    use crate::config::FanPlan;
    match (plan, temp_c, pwm_available) {
        (FanPlan::Curve { steps }, Some(temp_c), false) => {
            ec_levels_action(temp_c, &snap_to_levels(steps), handed_off)
        }
        _ => plan_target(plan, temp_c, handed_off),
    }
}

/// Which hardware call a resolved target needs on this machine.
///
/// Two families of Acer hardware reach this point. Models with
/// `ACER_CAP_PWM` take a duty cycle per fan; everything else has only the EC's
/// own Auto and Max presets. Keeping the choice in one pure function means the
/// reconciler does not grow a second decision path, and it stays testable
/// without hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanWrite {
    /// `pwm_enable = 2` on both fans: hand them to the firmware curve.
    PwmAuto,
    /// A manual duty on both fans.
    PwmPercent(u8),
    /// The EC's Auto preset, for models with no per-fan PWM.
    PresetAuto,
    /// The EC's Max preset.
    PresetMax,
}

pub fn write_for(target: CurveAction, pwm_available: bool) -> Option<FanWrite> {
    match (target, pwm_available) {
        (CurveAction::Hold, _) => None,
        (CurveAction::Firmware, true) => Some(FanWrite::PwmAuto),
        (CurveAction::Manual(percent), true) => Some(FanWrite::PwmPercent(percent)),
        // Without per-fan PWM, plan_for_hardware has already narrowed every
        // plan to Automatic or Max, so a manual target can only have come from
        // Max. There is no EC preset for an arbitrary percentage.
        (CurveAction::Firmware, false) => Some(FanWrite::PresetAuto),
        (CurveAction::Manual(_), false) => Some(FanWrite::PresetMax),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coolboost_backend_prefers_wmi_and_needs_the_ec_device_for_the_fallback() {
        use coolboost::Backend;
        // The WMI attribute needs neither /dev/ec nor a listed model.
        assert_eq!(
            choose_coolboost_backend(true, false, "Predator PHN16-73"),
            Some(Backend::Wmi)
        );
        assert_eq!(
            choose_coolboost_backend(true, true, "Predator PH315-54"),
            Some(Backend::Wmi)
        );
        // Without it, the EC byte as before: listed model and /dev/ec.
        assert_eq!(
            choose_coolboost_backend(false, true, "Predator PH315-54"),
            Some(Backend::Ec)
        );
        assert_eq!(choose_coolboost_backend(false, false, "Predator PH315-54"), None);
        assert_eq!(choose_coolboost_backend(false, true, "Predator PHN16-73"), None);
    }

    #[test]
    fn presets_are_refused_only_on_known_incompatible_models_without_pwm() {
        use crate::hardware::capabilities::FanPresetStatus;
        // PH317-55 / PH317-56: wrong EC bytes and no WMI fallback.
        assert!(presets_refused(FanPresetStatus::KnownIncompatible, false));
        // PH16-71: the presets go through the predator_v4 PWM path instead.
        assert!(!presets_refused(FanPresetStatus::KnownIncompatible, true));
        // Every other model still gets the write, verified or not.
        assert!(!presets_refused(FanPresetStatus::Verified, false));
        assert!(!presets_refused(FanPresetStatus::Verified, true));
        assert!(!presets_refused(FanPresetStatus::Unverified, false));
        assert!(!presets_refused(FanPresetStatus::Unverified, true));
    }

    #[test]
    fn only_a_curve_reads_the_temperature() {
        use crate::config::FanPlan;
        assert!(plan_reads_temperature(FanPlan::Curve {
            steps: DEFAULT_FAN_CURVE
        }));
        assert!(!plan_reads_temperature(FanPlan::Automatic));
        assert!(!plan_reads_temperature(FanPlan::Max));
        assert!(!plan_reads_temperature(FanPlan::Fixed { percent: 40 }));
        assert!(!plan_reads_temperature(FanPlan::Fixed { percent: 0 }));
    }

    #[test]
    fn default_curve_matches_the_original_hardcoded_steps() {
        let steps = DEFAULT_FAN_CURVE;
        assert_eq!(fan_curve_pct(20.0, &steps), 25);
        assert_eq!(fan_curve_pct(44.9, &steps), 25);
        assert_eq!(fan_curve_pct(45.0, &steps), 35);
        assert_eq!(fan_curve_pct(54.9, &steps), 35);
        assert_eq!(fan_curve_pct(55.0, &steps), 50);
        assert_eq!(fan_curve_pct(64.9, &steps), 50);
        assert_eq!(fan_curve_pct(65.0, &steps), 65);
        assert_eq!(fan_curve_pct(74.9, &steps), 65);
        assert_eq!(fan_curve_pct(75.0, &steps), 80);
        assert_eq!(fan_curve_pct(84.9, &steps), 80);
        assert_eq!(fan_curve_pct(85.0, &steps), 100);
        assert_eq!(fan_curve_pct(99.0, &steps), 100);
    }

    #[test]
    fn a_custom_curve_is_honored_at_every_step() {
        // harry42203's complaint (issue #59): quieter at low load, more
        // aggressive at high load than the default.
        let steps = [10, 15, 30, 70, 90, 100];
        assert_eq!(fan_curve_pct(30.0, &steps), 10);
        assert_eq!(fan_curve_pct(50.0, &steps), 15);
        assert_eq!(fan_curve_pct(60.0, &steps), 30);
        assert_eq!(fan_curve_pct(70.0, &steps), 70);
        assert_eq!(fan_curve_pct(80.0, &steps), 90);
        assert_eq!(fan_curve_pct(90.0, &steps), 100);
    }

    #[test]
    fn the_hotter_die_drives_the_curve() {
        assert_eq!(curve_input_temp(Some(50.0), Some(80.0)), Some(80.0));
        assert_eq!(curve_input_temp(Some(85.0), Some(40.0)), Some(85.0));
    }

    #[test]
    fn one_sensor_is_enough() {
        // No discrete GPU, no nvidia-smi, or an AMD card.
        assert_eq!(curve_input_temp(Some(60.0), None), Some(60.0));
        assert_eq!(curve_input_temp(None, Some(60.0)), Some(60.0));
    }

    #[test]
    fn a_parked_gpu_reporting_zero_loses() {
        assert_eq!(curve_input_temp(Some(55.0), Some(0.0)), Some(55.0));
    }

    #[test]
    fn no_reading_means_the_fans_are_left_alone() {
        assert_eq!(curve_input_temp(None, None), None);
    }

    #[test]
    fn the_gpu_half_now_reaches_the_curve() {
        // The bug this fixes: an idle CPU beside a hot GPU asked for 25%.
        let steps = DEFAULT_FAN_CURVE;
        let idle_cpu = Some(40.0);
        let hot_gpu = Some(84.0);
        assert_eq!(
            fan_curve_pct(curve_input_temp(idle_cpu, hot_gpu).unwrap(), &steps),
            80
        );
        assert_eq!(fan_curve_pct(idle_cpu.unwrap(), &steps), 25);
    }
    #[test]
    fn a_zero_step_hands_the_fans_to_the_firmware() {
        let steps = [0, 35, 50, 65, 80, 100];
        // Only the firmware can actually stop them; manual 0 still spins.
        assert_eq!(curve_action(40.0, &steps, false), CurveAction::Firmware);
        // Once it has them, there is nothing to write each tick.
        assert_eq!(curve_action(40.0, &steps, true), CurveAction::Hold);
    }

    #[test]
    fn the_firmware_keeps_the_fans_through_the_whole_first_band() {
        let steps = [0, 35, 50, 65, 80, 100];
        // The measured failure mode: resuming just above 45 C made the fans
        // cycle between 0 and 2500 RPM every minute, because stopped fans
        // warm the machine past the boundary and 35% cools it back under.
        assert_eq!(curve_action(46.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(50.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(54.9, &steps, true), CurveAction::Hold);
        // At the top of that band the curve takes over, at the step for the
        // temperature it actually reached.
        assert_eq!(curve_action(55.0, &steps, true), CurveAction::Manual(50));
        assert_eq!(curve_action(80.0, &steps, true), CurveAction::Manual(80));
    }

    #[test]
    fn once_the_curve_has_them_it_keeps_them_until_the_zero_step() {
        let steps = [0, 35, 50, 65, 80, 100];
        // The other half of the asymmetric gap: manual control is held all
        // the way down to the zero region rather than handing back at 55 C.
        assert_eq!(curve_action(54.0, &steps, false), CurveAction::Manual(35));
        assert_eq!(curve_action(45.0, &steps, false), CurveAction::Manual(35));
        assert_eq!(curve_action(44.0, &steps, false), CurveAction::Firmware);
    }

    #[test]
    fn the_band_follows_whichever_steps_are_zero() {
        // Two zero steps: the firmware owns everything below 65 C.
        let steps = [0, 0, 50, 65, 80, 100];
        assert_eq!(curve_action(50.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(64.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(65.0, &steps, true), CurveAction::Manual(65));
    }

    #[test]
    fn a_curve_that_is_zero_until_the_top_step_resumes_at_its_boundary() {
        let steps = [0, 0, 0, 0, 0, 100];
        assert_eq!(curve_action(80.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(85.0, &steps, true), CurveAction::Manual(100));
    }

    #[test]
    fn a_curve_without_zeros_never_hands_off() {
        let steps = DEFAULT_FAN_CURVE;
        assert_eq!(curve_action(20.0, &steps, false), CurveAction::Manual(25));
        assert_eq!(curve_action(90.0, &steps, false), CurveAction::Manual(100));
    }

    #[test]
    fn editing_the_zero_step_away_takes_the_fans_back_immediately() {
        // The firmware is holding them from a previous `[0, ...]` curve and
        // the user has just set the first step to 25%. Waiting for a band the
        // curve no longer has would read as the setting being ignored.
        let steps = DEFAULT_FAN_CURVE;
        assert_eq!(curve_action(20.0, &steps, true), CurveAction::Manual(25));
    }

    #[test]
    fn an_all_zero_curve_just_means_leave_it_to_the_firmware() {
        let steps = [0; 6];
        assert_eq!(curve_action(95.0, &steps, false), CurveAction::Firmware);
        assert_eq!(curve_action(95.0, &steps, true), CurveAction::Hold);
    }

    // An illustrative curve, not the measured Balanced one (`BALANCED`).
    const WOBBLE: [u8; 6] = [25, 40, 55, 70, 85, 100];

    // Long past the minimum hold, with a steady reading: hysteresis alone.
    fn settled(band: usize, temp_c: f64) -> CurveHold {
        CurveHold { band, applied_at_s: 0.0, now_s: 1000.0, mean_c: temp_c }
    }

    fn held(temp_c: f64, steps: [u8; 6], applied_band: Option<usize>) -> CurveAction {
        plan_target_held(
            crate::config::FanPlan::Curve { steps },
            Some(temp_c),
            false,
            applied_band.map(|band| settled(band, temp_c)),
        )
    }

    #[test]
    fn a_curve_steps_up_as_soon_as_the_border_is_reached() {
        assert_eq!(held(45.0, WOBBLE, Some(0)), CurveAction::Manual(40));
        assert_eq!(curve_band_held(45.0, &WOBBLE, Some(0)), 1);
    }

    #[test]
    fn a_curve_steps_down_only_3_c_below_the_border() {
        // Applied 40% (band 1, border 45 C): the wobble that flipped the fans.
        assert_eq!(held(44.9, WOBBLE, Some(1)), CurveAction::Manual(40));
        assert_eq!(held(42.1, WOBBLE, Some(1)), CurveAction::Manual(40));
        assert_eq!(curve_band_held(42.1, &WOBBLE, Some(1)), 1);
        assert_eq!(held(41.9, WOBBLE, Some(1)), CurveAction::Manual(25));
        assert_eq!(curve_band_held(41.9, &WOBBLE, Some(1)), 0);
        // Nothing remembered: plain bands, as before.
        assert_eq!(held(44.9, WOBBLE, None), CurveAction::Manual(25));
    }

    #[test]
    fn a_fall_across_several_bands_lands_on_the_right_one() {
        // Applied 85% (band 4). 50 C is in band 1, and 53 C (50 + 3) is
        // still in band 1, so it goes straight there.
        assert_eq!(held(50.0, WOBBLE, Some(4)), CurveAction::Manual(40));
        // 53 C: 56 C is band 2, so it holds one band above the plain one.
        assert_eq!(held(53.0, WOBBLE, Some(4)), CurveAction::Manual(55));
        // A rise across several bands is immediate.
        assert_eq!(held(80.0, WOBBLE, Some(0)), CurveAction::Manual(85));
    }

    #[test]
    fn a_step_down_to_a_zero_band_is_not_held() {
        let steps = [0, 35, 50, 65, 80, 100];
        // Applied 35% (band 1), 44 C is the zero band: hand off as today,
        // the zero border has its own rules (curve_resume_c).
        assert_eq!(held(44.0, steps, Some(1)), CurveAction::Firmware);
        assert_eq!(held(44.0, steps, None), CurveAction::Firmware);
    }

    #[test]
    fn the_remembered_band_is_dropped_on_any_change() {
        use crate::hardware::profile::PowerProfile;
        let mode = Some(PowerProfile::Balanced);
        let memory = Some(CurveMemory { mode, steps: WOBBLE, band: 1, applied_at_s: 0.0 });
        let applied = FanState::Manual(40);
        assert_eq!(remembered_band(memory, mode, &WOBBLE, applied), Some(1));
        // Curve edited: the new curve takes effect at once.
        let mut edited = WOBBLE;
        edited[1] = 45;
        assert_eq!(remembered_band(memory, mode, &edited, applied), None);
        // Mode changed.
        assert_eq!(
            remembered_band(memory, Some(PowerProfile::Performance), &WOBBLE, applied),
            None
        );
        // Something else now holds the fans (another plan, a failed write,
        // the firmware).
        assert_eq!(remembered_band(memory, mode, &WOBBLE, FanState::Manual(30)), None);
        assert_eq!(remembered_band(memory, mode, &WOBBLE, FanState::Unknown), None);
        assert_eq!(remembered_band(memory, mode, &WOBBLE, FanState::Firmware), None);
        assert_eq!(remembered_band(None, mode, &WOBBLE, applied), None);
    }

    #[test]
    fn hysteresis_leaves_other_plans_alone() {
        use crate::config::FanPlan;
        assert_eq!(
            plan_target_held(FanPlan::Fixed { percent: 40 }, Some(44.0), false, Some(settled(3, 44.0))),
            CurveAction::Manual(40)
        );
        assert_eq!(
            plan_target_held(FanPlan::Curve { steps: WOBBLE }, None, false, Some(settled(1, 44.0))),
            CurveAction::Hold
        );
    }

    // A Balanced curve of 25, 40, 50, 60, 90, 100 %.
    const BALANCED: [u8; 6] = [25, 40, 50, 60, 90, 100];

    /// Runs the reconciler's decision over readings 3 s apart, starting
    /// with `band` applied at 0 s, and returns the band after each tick.
    fn run(band: usize, readings: &[f64]) -> Vec<usize> {
        let mut window = CurveReadings::default();
        let (mut applied, mut applied_at_s) = (band, 0.0);
        readings
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                let now_s = 3.0 * (i + 1) as f64;
                let mean_c = window.push(None, &BALANCED, t);
                let hold = CurveHold { band: applied, applied_at_s, now_s, mean_c };
                let next = curve_band_target(t, &BALANCED, Some(hold));
                if next != applied {
                    (applied, applied_at_s) = (next, now_s);
                }
                applied
            })
            .collect()
    }

    #[test]
    fn a_spiky_reading_stays_on_the_upper_step() {
        // The hottest core jumping a few degrees on small loads, for five
        // minutes: the mean never falls 3 C under the 45 C border.
        let spikes: Vec<f64> = [42.0, 47.0, 43.0, 46.0, 42.0, 44.0, 41.0]
            .iter()
            .copied()
            .cycle()
            .take(100)
            .collect();
        assert!(run(1, &spikes).iter().all(|&band| band == 1));
    }

    #[test]
    fn a_sustained_fall_steps_down_after_the_minimum_hold() {
        let bands = run(1, &[40.0; 30]);
        // Ticks 1 to 19 are 3 to 57 s after the write: held.
        assert!(bands[..19].iter().all(|&band| band == 1));
        // 60 s, and the last five readings average 40 C.
        assert_eq!(bands[19], 0);
    }

    #[test]
    fn a_cool_mean_does_not_step_down_inside_the_hold() {
        let hold = CurveHold { band: 1, applied_at_s: 0.0, now_s: 30.0, mean_c: 35.0 };
        assert_eq!(curve_band_target(35.0, &BALANCED, Some(hold)), 1);
        // The same reading past the hold steps down.
        let hold = CurveHold { now_s: 60.0, ..hold };
        assert_eq!(curve_band_target(35.0, &BALANCED, Some(hold)), 0);
    }

    #[test]
    fn the_down_path_never_steps_up() {
        // A mean hotter than the applied band (readings that fell fast) must
        // not lift the step: only the current reading may.
        let hold = CurveHold { band: 1, applied_at_s: 0.0, now_s: 90.0, mean_c: 70.0 };
        assert_eq!(curve_band_target(42.0, &BALANCED, Some(hold)), 1);
    }

    #[test]
    fn forgetting_the_curve_history_is_taken_once() {
        forget_curve_history();
        assert!(take_curve_history_stale());
        assert!(!take_curve_history_stale());
    }

    #[test]
    fn a_rise_steps_up_at_once_even_inside_the_hold() {
        // 3 s after stepping to 25 %.
        assert_eq!(run(0, &[47.0]), vec![1]);
        // And not delayed by a cool mean.
        assert_eq!(run(0, &[40.0, 40.0, 40.0, 40.0, 47.0])[4], 1);
    }

    #[test]
    fn the_smoothing_window_starts_over_on_any_change() {
        use crate::hardware::profile::PowerProfile;
        let mode = Some(PowerProfile::Balanced);
        let mut window = CurveReadings::default();
        assert_eq!(window.push(mode, &BALANCED, 40.0), 40.0);
        assert_eq!(window.push(mode, &BALANCED, 50.0), 45.0);
        // Only the last five count.
        for _ in 0..5 {
            window.push(mode, &BALANCED, 60.0);
        }
        assert_eq!(window.push(mode, &BALANCED, 60.0), 60.0);
        // Curve edited.
        let mut edited = BALANCED;
        edited[1] = 45;
        assert_eq!(window.push(mode, &edited, 42.0), 42.0);
        // Mode changed.
        assert_eq!(window.push(Some(PowerProfile::Quiet), &edited, 44.0), 44.0);
        // Plan changed away from the curve and back.
        window.clear();
        assert_eq!(window.push(Some(PowerProfile::Quiet), &edited, 46.0), 46.0);
    }

    #[test]
    fn an_unchanged_manual_percentage_is_not_rewritten() {
        // The defect this fixes: the curve rewrote the same percentage every
        // tick, four privileged helper calls at a time, 84 writes in 6.5
        // minutes of a machine doing nothing.
        assert!(!needs_write(CurveAction::Manual(35), FanState::Manual(35)));
    }

    #[test]
    fn a_changed_manual_percentage_is_written() {
        assert!(needs_write(CurveAction::Manual(50), FanState::Manual(35)));
    }

    #[test]
    fn hold_never_writes() {
        assert!(!needs_write(CurveAction::Hold, FanState::Firmware));
        assert!(!needs_write(CurveAction::Hold, FanState::Manual(35)));
        assert!(!needs_write(CurveAction::Hold, FanState::Unknown));
    }

    #[test]
    fn a_repeated_handoff_is_not_rewritten() {
        assert!(!needs_write(CurveAction::Firmware, FanState::Firmware));
    }

    #[test]
    fn switching_between_firmware_and_manual_is_written() {
        assert!(needs_write(CurveAction::Firmware, FanState::Manual(35)));
        assert!(needs_write(CurveAction::Manual(35), FanState::Firmware));
    }

    #[test]
    fn nothing_is_assumed_before_the_first_successful_write() {
        // Startup, or after a write failed: the hardware is whatever the
        // firmware or a previous session left, so the curve has to assert
        // itself rather than trusting a value it never applied.
        assert!(needs_write(CurveAction::Manual(35), FanState::Unknown));
        assert!(needs_write(CurveAction::Firmware, FanState::Unknown));
    }

    #[test]
    fn automatic_leaves_the_fans_to_the_firmware() {
        use crate::config::FanPlan;
        assert_eq!(
            plan_target(FanPlan::Automatic, Some(70.0), false),
            CurveAction::Firmware
        );
        // Already handed off: nothing to write every tick.
        assert_eq!(
            plan_target(FanPlan::Automatic, Some(70.0), true),
            CurveAction::Hold
        );
    }

    #[test]
    fn fixed_and_max_are_flat_percentages() {
        use crate::config::FanPlan;
        assert_eq!(
            plan_target(FanPlan::Fixed { percent: 40 }, Some(70.0), false),
            CurveAction::Manual(40)
        );
        assert_eq!(
            plan_target(FanPlan::Max, Some(30.0), false),
            CurveAction::Manual(100)
        );
    }

    #[test]
    fn a_curve_plan_uses_the_curve_rules() {
        use crate::config::FanPlan;
        let plan = FanPlan::Curve { steps: [0, 35, 50, 65, 80, 100] };
        // Below the zero step: hand off, exactly as curve_action decides.
        assert_eq!(plan_target(plan, Some(40.0), false), CurveAction::Firmware);
        // Inside the firmware band after a handoff: hold.
        assert_eq!(plan_target(plan, Some(50.0), true), CurveAction::Hold);
        // Above the band: the curve takes over.
        assert_eq!(plan_target(plan, Some(70.0), true), CurveAction::Manual(65));
    }

    #[test]
    fn no_temperature_reading_means_write_nothing() {
        use crate::config::FanPlan;
        // A curve cannot be evaluated without a sensor, and guessing a
        // percentage for hardware whose temperature is unknown is how fans end
        // up pinned. Flat plans do not need one.
        assert_eq!(
            plan_target(FanPlan::Curve { steps: DEFAULT_FAN_CURVE }, None, false),
            CurveAction::Hold
        );
        assert_eq!(
            plan_target(FanPlan::Max, None, false),
            CurveAction::Manual(100)
        );
    }

    #[test]
    fn the_plan_for_the_active_mode_is_used() {
        use crate::config::{FanBinding, FanPlan};
        use crate::hardware::profile::PowerProfile;
        let plans = vec![
            FanBinding { mode: "balanced".into(), plan: FanPlan::Automatic },
            FanBinding { mode: "turbo".into(), plan: FanPlan::Max },
        ];
        assert_eq!(plan_for(Some(PowerProfile::Balanced), &plans), FanPlan::Automatic);
        assert_eq!(plan_for(Some(PowerProfile::Turbo), &plans), FanPlan::Max);
    }

    #[test]
    fn a_mode_with_no_plan_falls_back_to_automatic() {
        use crate::config::{FanBinding, FanPlan};
        use crate::hardware::profile::PowerProfile;
        let plans = vec![FanBinding { mode: "turbo".into(), plan: FanPlan::Max }];
        // Automatic is the safe fallback: the firmware is always able to cool
        // the machine, and it is what an un-migrated config means.
        assert_eq!(plan_for(Some(PowerProfile::Quiet), &plans), FanPlan::Automatic);
        assert_eq!(plan_for(None, &plans), FanPlan::Automatic);
    }

    #[test]
    fn an_unbound_mode_id_has_no_plan() {
        use crate::config::{FanBinding, FanPlan};
        let plans = vec![FanBinding { mode: "turbo".into(), plan: FanPlan::Max }];
        assert_eq!(plan_for_id(&plans, "turbo"), Some(FanPlan::Max));
        assert_eq!(plan_for_id(&plans, "eco"), None);
    }

    #[test]
    fn the_curve_migrates_to_every_mode() {
        use crate::config::{AppConfig, FanPlan};
        let mut cfg = AppConfig::default();
        cfg.fan_auto_curve_enabled = true;
        cfg.fan_curve_points = [0, 35, 50, 65, 80, 100];
        let plans = migrate_plans(&cfg);
        assert_eq!(plans.len(), 5);
        for binding in &plans {
            assert_eq!(binding.plan, FanPlan::Curve { steps: [0, 35, 50, 65, 80, 100] });
        }
    }

    #[test]
    fn a_disabled_curve_migrates_to_the_saved_fan_mode() {
        use crate::config::{AppConfig, FanPlan};
        // A stored "max" is not carried across: set_profile overwrote it on
        // the next switch, so Eco, Quiet and Balanced were on Auto in
        // practice, and making them permanently full speed would be a change,
        // not a preservation.
        let mut cfg = AppConfig::default();
        cfg.fan_auto_curve_enabled = false;
        cfg.fan_mode = Some("max".into());
        let plans = migrate_plans(&cfg);
        for mode in ["eco", "quiet", "balanced"] {
            assert_eq!(plan_for_id(&plans, mode), Some(FanPlan::Automatic));
        }
        for mode in ["performance", "turbo"] {
            assert_eq!(plan_for_id(&plans, mode), Some(FanPlan::Max));
        }

        // A saved "auto" is not the whole story: set_profile forced Max on
        // Performance and Turbo on top of it, so those two keep it.
        let mut cfg = AppConfig::default();
        cfg.fan_auto_curve_enabled = false;
        cfg.fan_mode = Some("auto".into());
        let plans = migrate_plans(&cfg);
        assert_eq!(plan_for_id(&plans, "balanced"), Some(FanPlan::Automatic));
        assert_eq!(plan_for_id(&plans, "performance"), Some(FanPlan::Max));
        assert_eq!(plan_for_id(&plans, "turbo"), Some(FanPlan::Max));
    }

    #[test]
    fn nothing_configured_keeps_what_a_profile_switch_used_to_force() {
        use crate::config::{AppConfig, FanPlan};
        // set_profile forced Max on Performance and Turbo and Auto on the
        // rest. Migrating a default config to Automatic everywhere would drop
        // that silently: Turbo would stop raising the fans at all.
        let plans = migrate_plans(&AppConfig::default());
        assert_eq!(plans.len(), 5);
        assert_eq!(plan_for_id(&plans, "performance"), Some(FanPlan::Max));
        assert_eq!(plan_for_id(&plans, "turbo"), Some(FanPlan::Max));
        for mode in ["eco", "quiet", "balanced"] {
            assert_eq!(plan_for_id(&plans, mode), Some(FanPlan::Automatic));
        }
    }

    #[test]
    fn keeping_the_fan_on_auto_in_performance_migrates_those_modes_to_automatic() {
        use crate::config::{AppConfig, FanPlan};
        // The Settings toggle (issue #41): it decided what set_profile forced,
        // so it has to decide what migration binds, or turning it on before
        // this feature existed would be forgotten.
        let mut cfg = AppConfig::default();
        cfg.keep_fan_auto_in_performance = true;
        for binding in migrate_plans(&cfg) {
            assert_eq!(binding.plan, FanPlan::Automatic, "mode {}", binding.mode);
        }
    }

    #[test]
    fn migration_covers_every_mode_exactly_once() {
        use crate::config::AppConfig;
        let plans = migrate_plans(&AppConfig::default());
        let mut modes: Vec<&str> = plans.iter().map(|b| b.mode.as_str()).collect();
        modes.sort_unstable();
        assert_eq!(modes, vec!["balanced", "eco", "performance", "quiet", "turbo"]);
    }

    #[test]
    fn fixed_is_unavailable_without_pwm_and_a_curve_becomes_two_level() {
        use crate::config::FanPlan;
        // Reachable from a config copied off a machine that does have PWM.
        // Resolving to Automatic beats doing nothing silently.
        assert_eq!(
            plan_for_hardware(FanPlan::Fixed { percent: 40 }, false),
            FanPlan::Automatic
        );
        // A curve keeps its shape as Automatic and Max bars.
        assert_eq!(
            plan_for_hardware(FanPlan::Curve { steps: [25, 35, 50, 65, 80, 100] }, false),
            FanPlan::Curve { steps: [0, 0, 100, 100, 100, 100] }
        );
        // With PWM nothing is touched.
        assert_eq!(
            plan_for_hardware(FanPlan::Curve { steps: DEFAULT_FAN_CURVE }, true),
            FanPlan::Curve { steps: DEFAULT_FAN_CURVE }
        );
        // These two work through the EC preset path on any model.
        assert_eq!(plan_for_hardware(FanPlan::Max, false), FanPlan::Max);
        assert_eq!(plan_for_hardware(FanPlan::Automatic, false), FanPlan::Automatic);
    }

    #[test]
    fn snapping_sends_each_bar_to_automatic_or_max() {
        assert_eq!(snap_to_levels([0, 49, 50, 51, 99, 100]), [0, 0, 100, 100, 100, 100]);
    }

    #[test]
    fn an_ec_curve_is_max_in_a_max_band_and_automatic_elsewhere() {
        let steps = [0, 0, 0, 0, 100, 100];
        // Automatic below 75 C, and nothing to write when the EC already has it.
        assert_eq!(ec_levels_action(60.0, &steps, true), CurveAction::Hold);
        assert_eq!(ec_levels_action(60.0, &steps, false), CurveAction::Firmware);
        // Max from 75 C whoever holds the fans.
        assert_eq!(ec_levels_action(76.0, &steps, true), CurveAction::Manual(100));
        assert_eq!(ec_levels_action(76.0, &steps, false), CurveAction::Manual(100));
    }

    #[test]
    fn an_ec_curve_keeps_max_a_few_degrees_below_its_band() {
        let steps = [0, 0, 0, 0, 100, 100];
        // Max is in force (not handed off): 72 C is within the gap, 69 C is not.
        assert_eq!(ec_levels_action(72.0, &steps, false), CurveAction::Hold);
        assert_eq!(ec_levels_action(69.0, &steps, false), CurveAction::Firmware);
    }

    #[test]
    fn target_for_hardware_uses_the_ec_rule_only_without_pwm() {
        use crate::config::FanPlan;
        let plan = FanPlan::Curve { steps: [0, 0, 0, 0, 100, 100] };
        assert_eq!(
            target_for_hardware(plan, Some(80.0), true, false),
            CurveAction::Manual(100)
        );
        // With PWM the ordinary curve rule applies: this step is 100 here too,
        // but a 0 step hands off through the PWM hysteresis, not the EC gap.
        assert_eq!(
            target_for_hardware(plan, Some(60.0), false, true),
            plan_target(plan, Some(60.0), false)
        );
        // No sensor: never guess.
        assert_eq!(target_for_hardware(plan, None, false, false), CurveAction::Hold);
    }

    #[test]
    fn setting_a_plan_replaces_only_that_modes_binding() {
        use crate::config::{FanBinding, FanPlan};
        let existing = vec![
            FanBinding { mode: "balanced".into(), plan: FanPlan::Automatic },
            FanBinding { mode: "turbo".into(), plan: FanPlan::Max },
        ];
        let updated = with_plan(&existing, "balanced", FanPlan::Max);
        assert_eq!(updated.len(), 2);
        assert_eq!(plan_for_id(&updated, "balanced"), Some(FanPlan::Max));
        assert_eq!(plan_for_id(&updated, "turbo"), Some(FanPlan::Max));
    }

    #[test]
    fn setting_a_plan_for_an_unbound_mode_adds_it() {
        use crate::config::{FanBinding, FanPlan};
        let existing = vec![FanBinding { mode: "turbo".into(), plan: FanPlan::Max }];
        let updated = with_plan(&existing, "eco", FanPlan::Automatic);
        assert_eq!(updated.len(), 2);
        assert_eq!(plan_for_id(&updated, "eco"), Some(FanPlan::Automatic));
    }

    #[test]
    fn every_plan_survives_on_hardware_with_pwm() {
        use crate::config::FanPlan;
        for plan in [
            FanPlan::Automatic,
            FanPlan::Max,
            FanPlan::Fixed { percent: 40 },
            FanPlan::Curve { steps: DEFAULT_FAN_CURVE },
        ] {
            assert_eq!(plan_for_hardware(plan, true), plan);
        }
    }

    #[test]
    fn pwm_hardware_gets_pwm_writes() {
        assert_eq!(write_for(CurveAction::Firmware, true), Some(FanWrite::PwmAuto));
        assert_eq!(
            write_for(CurveAction::Manual(35), true),
            Some(FanWrite::PwmPercent(35))
        );
    }

    #[test]
    fn ec_only_hardware_gets_preset_writes() {
        // Without PWM a curve is two-level and Fixed is Automatic, so only
        // Automatic and Max can reach here, which is why Manual maps to the
        // Max preset rather than a duty cycle.
        assert_eq!(write_for(CurveAction::Firmware, false), Some(FanWrite::PresetAuto));
        assert_eq!(write_for(CurveAction::Manual(100), false), Some(FanWrite::PresetMax));
    }

    #[test]
    fn hold_writes_nothing_on_either_kind_of_hardware() {
        assert_eq!(write_for(CurveAction::Hold, true), None);
        assert_eq!(write_for(CurveAction::Hold, false), None);
    }

    #[test]
    fn turning_keep_fan_auto_on_rebinds_only_performance_and_turbo() {
        use crate::config::{AppConfig, FanBinding, FanPlan};
        let mut cfg = AppConfig::default();
        cfg.fan_plans = vec![
            FanBinding {
                mode: "balanced".into(),
                plan: FanPlan::Curve { steps: DEFAULT_FAN_CURVE },
            },
            FanBinding { mode: "performance".into(), plan: FanPlan::Max },
            FanBinding { mode: "turbo".into(), plan: FanPlan::Max },
        ];
        cfg.keep_fan_auto_in_performance = true;
        let plans = plans_with_keep_fan_auto(&cfg);
        assert_eq!(plan_for_id(&plans, "performance"), Some(FanPlan::Automatic));
        assert_eq!(plan_for_id(&plans, "turbo"), Some(FanPlan::Automatic));
        assert_eq!(
            plan_for_id(&plans, "balanced"),
            Some(FanPlan::Curve { steps: DEFAULT_FAN_CURVE }),
            "a mode the setting does not speak for keeps its own plan"
        );
    }

    #[test]
    fn turning_keep_fan_auto_off_puts_performance_and_turbo_back_on_max() {
        use crate::config::{AppConfig, FanBinding, FanPlan};
        let mut cfg = AppConfig::default();
        cfg.fan_plans = vec![
            FanBinding { mode: "performance".into(), plan: FanPlan::Automatic },
            FanBinding { mode: "turbo".into(), plan: FanPlan::Automatic },
        ];
        cfg.keep_fan_auto_in_performance = false;
        let plans = plans_with_keep_fan_auto(&cfg);
        assert_eq!(plan_for_id(&plans, "performance"), Some(FanPlan::Max));
        assert_eq!(plan_for_id(&plans, "turbo"), Some(FanPlan::Max));
    }

    #[test]
    fn the_setting_migrates_instead_of_rebinding_when_no_plans_exist_yet() {
        use crate::config::{AppConfig, FanPlan};
        let mut cfg = AppConfig::default();
        cfg.keep_fan_auto_in_performance = true;
        let plans = plans_with_keep_fan_auto(&cfg);
        assert_eq!(plans.len(), 5, "every mode gets a plan, not just the two");
        for binding in &plans {
            assert_eq!(binding.plan, FanPlan::Automatic, "mode {}", binding.mode);
        }
    }

    #[test]
    fn a_fixed_plan_of_zero_hands_the_fans_to_the_firmware() {
        use crate::config::FanPlan;
        // The Custom slider goes down to 0 and writes it verbatim into the
        // plan, so this is the same request a 0% curve step makes: only the
        // firmware can actually stop the fans.
        assert_eq!(
            plan_target(FanPlan::Fixed { percent: 0 }, Some(40.0), false),
            CurveAction::Firmware
        );
        assert_eq!(
            plan_target(FanPlan::Fixed { percent: 0 }, Some(40.0), true),
            CurveAction::Hold
        );
    }

    #[test]
    fn a_fixed_plan_above_the_range_is_clamped_to_full_speed() {
        use crate::config::FanPlan;
        assert_eq!(
            plan_target(FanPlan::Fixed { percent: 101 }, None, false),
            CurveAction::Manual(100)
        );
        assert_eq!(
            plan_target(FanPlan::Fixed { percent: u8::MAX }, None, false),
            CurveAction::Manual(100)
        );
    }

    #[test]
    fn the_first_three_failures_still_retry_on_the_next_tick() {
        assert!(may_attempt_write(0, 0));
        assert!(may_attempt_write(1, 0));
        assert!(may_attempt_write(2, 0));
    }

    #[test]
    fn a_fourth_attempt_waits_thirty_seconds() {
        assert_eq!(BACKOFF_TICKS * RECONCILE_TICK_S, 30);
        assert!(!may_attempt_write(BACKOFF_AFTER_FAILURES, 0));
        assert!(!may_attempt_write(BACKOFF_AFTER_FAILURES, BACKOFF_TICKS - 1));
        assert!(may_attempt_write(BACKOFF_AFTER_FAILURES, BACKOFF_TICKS));
    }

    #[test]
    fn a_permanently_failing_write_never_goes_back_to_every_tick() {
        // The counter only resets on success, so a helper that can never be
        // reached stays at one attempt per back-off window however long the
        // session runs.
        assert!(!may_attempt_write(500, 0));
        assert!(!may_attempt_write(500, BACKOFF_TICKS - 1));
        assert!(may_attempt_write(500, BACKOFF_TICKS));
    }

    #[test]
    fn the_unconditional_firmware_region_ends_where_the_zero_steps_do() {
        assert_eq!(curve_zero_region_top_c(&[0, 35, 50, 65, 80, 100]), Some(45.0));
        assert_eq!(curve_zero_region_top_c(&[0, 0, 30, 45, 65, 100]), Some(55.0));
    }

    #[test]
    fn a_curve_that_starts_above_zero_leaves_the_firmware_nothing() {
        assert_eq!(curve_zero_region_top_c(&DEFAULT_FAN_CURVE), None);
    }

    #[test]
    fn an_all_zero_curve_reports_no_boundary() {
        assert_eq!(curve_zero_region_top_c(&[0; 6]), None);
    }

    #[test]
    fn the_band_below_the_resume_point_is_the_firmwares_only_once_it_has_the_fans() {
        // The band a chart must not draw as plain firmware ownership: same
        // temperature, opposite answers depending on who holds the fans.
        let steps = [0, 35, 50, 65, 80, 100];
        assert_eq!(curve_action(50.0, &steps, true), CurveAction::Hold);
        assert_eq!(curve_action(50.0, &steps, false), CurveAction::Manual(35));
    }
}

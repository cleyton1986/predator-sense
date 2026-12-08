//! Raw firmware thermal profiles, ranked by the power they actually deliver.
//!
//! The types, the ranking rules and the file location live in
//! `predator-sense-protocol` because the hotkey daemon and the privileged
//! helper read the same calibration; this module is the GUI's side of it - the
//! sysfs and RAPL I/O, and the probe that produces a calibration in the first
//! place.
//!
//! Why measure at all: `platform_profile` only exposes the modes the kernel
//! driver knows how to name, and on at least one firmware (Predator PHN16-73,
//! Arrow Lake) that naming does not follow the power order - the mode the
//! driver calls `low-power` is the second *strongest*, and the firmware's
//! strongest and weakest modes have no name, so they cannot be reached through
//! it at all. Hard-coding a corrected table would only move the problem to the
//! next firmware, so this probes each index the firmware advertises and ranks
//! by the package power limit that results.
//!
//! Nothing here runs on its own: calibration switches profiles, which the user
//! can feel, so it only ever starts when explicitly requested.

use predator_sense_protocol::helper::Action as HelperAction;
use predator_sense_protocol::thermal_profile as shared;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use shared::{Calibration, Measured};

const SYSFS_ROOT: &str = "/sys";
const POWERCAP_CLASS: &str = "/sys/class/powercap";

/// The RAPL zone a thermal profile actually reprograms.
///
/// `package-0` is the CPU package. Zones are numbered by discovery order, not
/// by identity: this machine has both `intel-rapl:0` (package-0) and
/// `intel-rapl:1`, so hard-coding `:0` happens to work here and would read the
/// wrong zone - or none - elsewhere. The name attribute is the identity.
const PACKAGE_ZONE: &str = "package-0";

/// Sustained (PL1) and burst (PL2) limits within a powercap zone.
const PL1_ATTRIBUTE: &str = "constraint_0_power_limit_uw";
const PL2_ATTRIBUTE: &str = "constraint_1_power_limit_uw";

/// `intel-rapl-mmio` is what the Acer firmware actually reprograms; plain
/// `intel-rapl` reports the CPU's own ceiling and does not move when the
/// profile changes. Preference order, most authoritative first.
const RAPL_DRIVERS: [&str; 2] = ["intel-rapl-mmio", "intel-rapl"];

/// The EC needs a moment to reprogram the limits after the index is written.
/// 1.5 s was enough on every index tested; below ~1 s the old value is still
/// being read back.
const SETTLE_MS: u64 = 1500;

/// How many times one index is written and confirmed before calibration gives
/// up on it. More than one because a single stray profile change - a key press,
/// an AC transition - should not cost the user the whole calibration; bounded
/// because retrying forever against someone holding the mode key would hang.
const SETTLE_ATTEMPTS: u8 = 3;

/// The attribute the driver notifies on when the profile changes, so a caller
/// can wait on it instead of asking again on a timer. See `facer.c`'s
/// `acer_thermal_profile_notify`.
pub fn index_path() -> PathBuf {
    Path::new(SYSFS_ROOT).join(shared::SYSFS_INDEX)
}

fn supported_path() -> PathBuf {
    Path::new(SYSFS_ROOT).join(shared::SYSFS_SUPPORTED)
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

/// Whether this machine exposes the raw interface at all.
pub fn is_available() -> bool {
    index_path().exists() && supported_path().exists()
}

/// How long a remembered index is trusted before it is read again.
///
/// Changes normally reach [`INDEX`] the moment they happen: the driver
/// notifies on both mode attributes (the app's window watches them), and the
/// app forgets the index after each of its own writes. This only bounds how long a change that came
/// with no notification at all can go unseen.
const BACKSTOP: Duration = Duration::from_secs(60);

/// The last firmware index read or written, and when.
///
/// Reading `thermal_profile` is a WMI method behind a sysfs file, and on a
/// PH16-71 each read costs about 19 SMIs (measured with turbostat: ten reads a
/// second added about 1900 SMIs over ten seconds). The mode is asked for by
/// several timers, so reading it on every call kept the CPU taking SMIs for as
/// long as the app ran, window closed or not.
struct FirmwareByteCache {
    last: Mutex<Option<(u8, Instant)>>,
}

impl FirmwareByteCache {
    const fn new() -> Self {
        Self {
            last: Mutex::new(None),
        }
    }

    /// The remembered index while it is younger than [`BACKSTOP`], otherwise
    /// whatever `read` returns, remembered from now.
    fn get(&self, now: Instant, read: impl FnOnce() -> Option<u8>) -> Option<u8> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((index, at)) = *last {
            if now.saturating_duration_since(at) < BACKSTOP {
                return Some(index);
            }
        }
        let index = read();
        *last = index.map(|index| (index, now));
        index
    }

    /// Remembers an index known to be current. `None`, a read that failed, is
    /// not remembered: the next caller reads again rather than being told
    /// "unreadable" for a minute.
    fn put(&self, index: Option<u8>, now: Instant) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = index.map(|index| (index, now));
    }

    /// Reads now and remembers the answer, holding the lock across the read so
    /// a value recorded meanwhile is not overwritten by an older one.
    fn refresh(&self, now: Instant, read: impl FnOnce() -> Option<u8>) -> Option<u8> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let index = read();
        *last = index.map(|index| (index, now));
        index
    }

    /// Forgets the index, so the next caller reads it.
    fn clear(&self) {
        self.put(None, Instant::now());
    }
}

static INDEX: FirmwareByteCache = FirmwareByteCache::new();

static SUPPORTED_MASK: FirmwareByteCache = FirmwareByteCache::new();

fn read_index() -> Option<u8> {
    read_trimmed(&index_path())?.parse().ok()
}

/// Currently active firmware index, as last read or written.
///
/// Remembered rather than read on every call; see [`FirmwareByteCache`]. Callers that
/// must see the firmware itself, such as calibration confirming a write took,
/// use [`read`].
pub fn current() -> Option<u8> {
    INDEX.get(Instant::now(), read_index)
}

/// The firmware index read now, bypassing the remembered one (and replacing
/// it).
pub fn read() -> Option<u8> {
    INDEX.refresh(Instant::now(), read_index)
}

/// An index as the attribute prints it.
fn parse_index(value: &str) -> Option<u8> {
    value.trim().parse().ok()
}

/// Records an index just read from `thermal_profile` by someone else, such as
/// the change notification that had to read the attribute to re-arm.
pub fn observed(value: &str) {
    INDEX.put(parse_index(value), Instant::now());
}

/// Makes the next [`current`] read the firmware: the mode may have changed
/// with nothing to say what to (a change through `platform_profile`, or a
/// suspend, during which the firmware does not always keep its index).
pub fn forget() {
    INDEX.clear();
}

/// Identity of the firmware currently installed, empty when unreadable.
fn firmware_identity() -> String {
    shared::firmware_identity(Path::new(SYSFS_ROOT))
}

fn read_supported_mask() -> Option<u8> {
    read_trimmed(&supported_path())
        .as_deref()
        .and_then(shared::parse_mask)
}

/// Indices the firmware says it accepts, read directly from the firmware.
pub fn supported() -> Vec<u8> {
    SUPPORTED_MASK
        .refresh(Instant::now(), read_supported_mask)
        .map(shared::indices_from_mask)
        .unwrap_or_default()
}

/// Supported indices for profile readback, without querying the firmware
/// on every UI timer tick.
pub fn cached_supported() -> Vec<u8> {
    SUPPORTED_MASK
        .get(Instant::now(), read_supported_mask)
        .map(shared::indices_from_mask)
        .unwrap_or_default()
}

/// Apply an index.
///
/// The driver checks it against the firmware's own supported bitmask, so an
/// index this machine does not have comes back as `EINVAL` rather than being
/// written and silently ignored.
pub fn set(index: u8) -> Result<(), String> {
    crate::hardware::helper::execute(HelperAction::ThermalProfile, &[&index.to_string()])?;
    // Forgotten rather than recorded: the helper reporting success does not
    // prove the firmware took the index (this firmware advertises indices it
    // refuses, and a refused write leaves no notification behind). The next
    // caller reads what the firmware actually holds.
    INDEX.clear();
    Ok(())
}

/// Records the index so the boot service can put the machine back on it.
///
/// The firmware resets its own index on every power cycle - on a PHN16-73 to
/// index 2, which it then refuses to be set back to - so without this the
/// profile silently reverts to the weakest one on every reboot.
///
/// Best-effort: failing to remember a profile must never fail applying it.
pub fn remember(index: u8) {
    let Some(path) = shared::last_profile_path() else {
        return;
    };
    if let Err(error) = shared::remember(&path, index) {
        crate::hardware::applog::error(&format!(
            "could not record thermal profile {index} for boot reapply: {error}"
        ));
    }
}

/// Locates the package power limits, preferring the interface the firmware
/// actually reprograms.
///
/// Returns `None` on machines with no readable RAPL at all - AMD models and
/// older Intel - which is the case [`Calibration::is_ranked`] exists for.
fn package_limits() -> Option<(PathBuf, PathBuf)> {
    for driver in RAPL_DRIVERS {
        let mut zones: Vec<PathBuf> = fs::read_dir(POWERCAP_CLASS)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|zone| {
                zone.file_name()
                    .and_then(|name| name.to_str())
                    // `intel-rapl:0:0` is a subzone (core/uncore), not the
                    // package; only top-level `<driver>:<n>` zones qualify.
                    .map(|name| {
                        name.strip_prefix(driver)
                            .and_then(|rest| rest.strip_prefix(':'))
                            .is_some_and(|rest| !rest.contains(':'))
                    })
                    .unwrap_or(false)
            })
            .filter(|zone| read_trimmed(&zone.join("name")).as_deref() == Some(PACKAGE_ZONE))
            .collect();
        // Deterministic when a machine somehow reports two package-0 zones.
        zones.sort();
        if let Some(zone) = zones.into_iter().next() {
            return Some((zone.join(PL1_ATTRIBUTE), zone.join(PL2_ATTRIBUTE)));
        }
    }
    None
}

fn sample_limits(limits: Option<&(PathBuf, PathBuf)>) -> (Option<u64>, Option<u64>) {
    let Some((pl1, pl2)) = limits else {
        return (None, None);
    };
    (
        read_trimmed(pl1).and_then(|v| v.parse().ok()),
        read_trimmed(pl2).and_then(|v| v.parse().ok()),
    )
}

/// Whether the samples actually distinguish the profiles.
///
/// The fallback to plain `intel-rapl` matters here: that interface reports the
/// CPU's own ceiling and does not move when the firmware profile changes, so on
/// a machine where only it is readable every profile samples identically. Left
/// unchecked that would be stored as a measured ranking and the tiers would
/// then be assigned from raw index order while claiming to be measured - which
/// is exactly how Quiet and Turbo end up on the wrong firmware index.
///
/// Three conditions, all necessary:
///
/// 1. **Every** profile has a sustained reading. `Measured::rank` treats a
///    missing limit as zero watts, so one transient read failure among
///    otherwise good samples would sort that profile below every real reading
///    and hand the strongest firmware profile to Quiet. A partial sample set
///    is not a ranking, even though the readings it does have look fine.
/// 2. The burst readings are **all or nothing**. PL2 is the tie-breaker in
///    `rank`, so where two profiles share a PL1 it is what separates them -
///    and a machine that exposes no PL2 at all still ranks fine on PL1 alone.
///    What must not happen is a mix: one missing PL2 among real ones is the
///    same zero-watt problem as above, just one field over.
/// 3. At least two of the readings differ, which is what proves the samples
///    track the profile rather than some fixed ceiling.
fn readings_are_meaningful(profiles: &[Measured]) -> bool {
    if profiles.len() < 2 || !profiles.iter().all(|p| p.pl1_uw.is_some()) {
        return false;
    }
    let with_burst = profiles.iter().filter(|p| p.pl2_uw.is_some()).count();
    if with_burst != 0 && with_burst != profiles.len() {
        return false;
    }
    let distinct: std::collections::HashSet<_> =
        profiles.iter().map(|p| (p.pl1_uw, p.pl2_uw)).collect();
    distinct.len() > 1
}

/// Probe every supported index and rank them by the power limit observed.
///
/// Intrusive: it switches profiles one by one, so fans and clocks move while it
/// runs and it takes `SETTLE_MS` per profile. Ask the user first, and call it
/// off the UI thread.
///
/// The profile active on entry is restored on every exit path, success or
/// failure - but note the firmware may boot into an index it then refuses to
/// accept back, in which case the restore fails and the weakest profile just
/// measured is left active instead.
///
/// All or nothing on the profiles the firmware really has: an index that
/// cannot be held still long enough to measure aborts the run rather than
/// being left out. A calibration missing one of them would still validate
/// against the firmware later (the advertised set records it), so the profile
/// would quietly disappear from the UI and from the mode key's cycle order -
/// and if it was the strongest, Turbo would map to the wrong index. Indices
/// the firmware *refuses to set at all* are a different case and are simply
/// skipped, since those are not profiles the machine has.
pub fn calibrate() -> Result<Calibration, String> {
    if !is_available() {
        return Err("this machine does not expose thermal_profile".to_string());
    }

    let indices = supported();
    if indices.is_empty() {
        return Err("firmware reported no supported thermal profiles".to_string());
    }

    let limits = package_limits();
    if limits.is_none() {
        crate::hardware::applog::info(
            "no readable package RAPL; thermal profiles will be listed but not ranked",
        );
    }

    let original = read();
    let mut profiles = Vec::new();

    for index in &indices {
        let index = *index;
        match measure_one(index, limits.as_ref()) {
            Ok(Some(profile)) => profiles.push(profile),
            // Bitmask said yes, firmware said no - consistently, across
            // retries. Expected on this very firmware (index 2 is advertised
            // and refused on every write) and recorded as such: `advertised`
            // below keeps the full set, so this does not look like a profile
            // that went missing. Already logged by apply_for_measurement.
            Ok(None) => {}
            // Something outside this app kept moving the index. Aborting beats
            // saving a calibration that is missing a profile the firmware
            // really does have: `advertised` would still list it, so the result
            // would validate as current while the missing profile silently
            // vanished from the UI and the key's cycle order - and if it was
            // the strongest one, Turbo would land on the wrong index.
            Err(error) => {
                restore(original, &profiles);
                return Err(error);
            }
        }
    }

    if profiles.is_empty() {
        restore(original, &profiles);
        return Err("firmware refused every profile it advertised".to_string());
    }

    // Not "did we read anything" but "do the readings tell the profiles
    // apart" - see readings_are_meaningful().
    let measured = readings_are_meaningful(&profiles);
    if !measured && profiles.iter().any(|p| p.pl1_uw.is_some()) {
        crate::hardware::applog::error(
            "thermal profiles did not produce a usable set of power readings; \
             listing them in index order and not as a ranking",
        );
    }

    restore(original, &profiles);

    if measured {
        profiles.sort_by_key(Measured::rank);
    } else {
        profiles.sort_by_key(|p| p.index);
    }

    let calibration = Calibration {
        profiles,
        measured,
        // What the firmware advertised at this moment, not what was probed
        // successfully - see Calibration::matches_firmware.
        advertised: indices,
        // What it was measured against, so a BIOS update that reuses the same
        // indices for different power limits retires these numbers.
        firmware: firmware_identity(),
    };
    // A calibration that cannot be stored is a failed calibration, not a
    // successful one with a warning: the boot service and the hotkey daemon
    // read it from disk, so half the feature would silently not work while the
    // UI reported success.
    save(&calibration).map_err(|error| format!("measured, but could not be saved: {error}"))?;
    Ok(calibration)
}

/// Writes one index, waits for the EC, and samples it.
///
/// `Ok(None)` means the firmware refused the write, consistently - expected for
/// indices the bitmask advertises but the machine does not implement. `Err`
/// means the write never reached the hardware, or the index would not stay put
/// long enough to be measured; neither is something this function may paper
/// over by dropping the profile, see the caller.
fn measure_one(index: u8, limits: Option<&(PathBuf, PathBuf)>) -> Result<Option<Measured>, String> {
    match apply_for_measurement(index) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) => return Err(error),
    }

    // The settle window is long enough for something else to move the index:
    // the hotkey daemon acts on a key press without asking anyone, and the
    // auto-profile switcher fires on AC changes. Attributing this reading to
    // the wrong profile would bake a wrong ranking in permanently, so the
    // index is confirmed after settling and the write is retried if it moved.
    for attempt in 1..=SETTLE_ATTEMPTS {
        std::thread::sleep(std::time::Duration::from_millis(SETTLE_MS));
        if read() == Some(index) {
            let (pl1_uw, pl2_uw) = sample_limits(limits);
            return Ok(Some(Measured {
                index,
                pl1_uw,
                pl2_uw,
            }));
        }
        crate::hardware::applog::error(&format!(
            "thermal profile moved away from {index} while measuring it \
             (attempt {attempt}/{SETTLE_ATTEMPTS})"
        ));
        if attempt < SETTLE_ATTEMPTS {
            match apply_for_measurement(index) {
                Ok(true) => {}
                // Whatever went wrong on the rewrite is the real answer, and
                // it is more specific than the generic message below: a
                // dismissed pkexec dialog sends someone who just clicked
                // Cancel looking for a profile-switching culprit that does not
                // exist.
                Ok(false) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    Err(format!(
        "thermal profile {index} would not stay set long enough to measure - \
         something else is changing profiles; try again"
    ))
}

/// Writes an index during calibration, separating the three outcomes that
/// matter here.
///
/// `Ok(true)` applied, `Ok(false)` the machine does not really have this
/// profile, `Err` the write never reached the hardware.
///
/// That last distinction is the point. Treating every failure as "the firmware
/// refused" - which is what a bare `set()` cannot tell apart - lets a dismissed
/// pkexec dialog or a helper that could not launch quietly delete a profile
/// from the calibration, while `advertised` keeps listing it so the result
/// still validates as current. The profile then disappears from the UI and the
/// key's cycle order, and if it was the strongest one Turbo lands on the wrong
/// index.
///
/// A rejection is retried before being believed, because one transient helper
/// failure should not be read as a permanent statement about the hardware.
/// Only a rejection that repeats is taken as one - which is what the firmware
/// does on an index the bitmask advertises but the machine does not implement.
fn apply_for_measurement(index: u8) -> Result<bool, String> {
    let mut last = String::new();
    for _ in 0..SETTLE_ATTEMPTS {
        match crate::hardware::helper::execute_checked(
            HelperAction::ThermalProfile,
            &[&index.to_string()],
        ) {
            Ok(()) => return Ok(true),
            Err(crate::hardware::helper::Failure::NotAuthorized(error)) => {
                return Err(format!(
                    "thermal profile {index} could not be applied: {error}"
                ))
            }
            Err(crate::hardware::helper::Failure::Rejected(error)) => last = error,
        }
    }
    crate::hardware::applog::error(&format!(
        "thermal profile {index} is in the supported bitmask but was refused: {last}"
    ));
    Ok(false)
}

/// Puts the machine back where calibration found it.
///
/// Split out because it must run whether or not the readings turned out to be
/// usable: leaving the user on whichever profile happened to be probed last is
/// the one outcome calibration must never have.
fn restore(original: Option<u8>, probed: &[Measured]) {
    // `None` means the index could not be read when calibration started - a
    // transient WMI failure. That is not a reason to skip restoring: probing
    // has since walked the firmware through every supported index, so
    // returning here leaves the machine on whichever one happened to be last,
    // possibly the hottest, with nothing said about it. It takes the same
    // fallback as a refused write.
    let restored = match original {
        Some(original) => set(original).is_ok(),
        None => {
            crate::hardware::applog::error(
                "thermal profile before calibration was unreadable; \
                 falling back to the weakest one measured",
            );
            false
        }
    };
    if restored {
        return;
    }
    // The firmware boots into an index it then refuses to be set back to, so
    // a failed restore is expected on some machines rather than exceptional.
    //
    // Falls back to the *weakest measured* profile, not the lowest index: on
    // this firmware index 6 is the weakest and index 0 is mid-range, so
    // picking by index could silently leave the machine on a high power limit
    // the user never asked for.
    //
    // Only profiles with a complete reading are eligible, because `rank()`
    // scores a missing limit as zero watts: an incomplete sample would win
    // this comparison outright while possibly being the strongest profile
    // there is - the exact outcome this fallback exists to avoid. This runs
    // before the readings are judged as a ranking, so it cannot lean on that
    // check having rejected them. With nothing complete to choose from, the
    // lowest index is a neutral guess rather than a wrong claim about power.
    let fallback = restore_fallback(probed);
    let Some(fallback) = fallback else {
        crate::hardware::applog::error(&format!(
            "could not restore thermal profile {original:?} and had nothing to fall back to; \
             the machine is on whichever profile was probed last"
        ));
        return;
    };
    // Reported after the write, not before it: the fallback is itself a helper
    // call that can fail, and claiming a profile is active without confirming
    // it is how a machine ends up somewhere nobody expects with the log saying
    // otherwise. The active index is read back rather than assumed.
    match set(fallback) {
        Ok(()) => crate::hardware::applog::error(&format!(
            "could not restore thermal profile {original:?}; left {fallback} active instead"
        )),
        Err(error) => crate::hardware::applog::error(&format!(
            "could not restore thermal profile {original:?}, and the fallback to {fallback} \
             also failed ({error}); the machine is now on {:?}",
            read()
        )),
    }
}

/// Which profile to leave active when the original cannot be restored.
///
/// Eligibility mirrors [`readings_are_meaningful`] rather than just checking
/// PL1: `rank()` compares burst as well, so where two profiles share a
/// sustained limit a sample that lost only its PL2 would score zero there and
/// win this comparison while possibly being the stronger of the two. This runs
/// before the readings are judged, so it has to apply the rule itself.
fn restore_fallback(probed: &[Measured]) -> Option<u8> {
    let any_burst = probed.iter().any(|profile| profile.pl2_uw.is_some());
    probed
        .iter()
        .filter(|profile| profile.pl1_uw.is_some() && (!any_burst || profile.pl2_uw.is_some()))
        .min_by_key(|profile| (profile.rank(), profile.index))
        .or_else(|| probed.iter().min_by_key(|profile| profile.index))
        .map(|profile| profile.index)
}

fn cache_path() -> Option<PathBuf> {
    shared::calibration_path()
}

/// Parsed calibration, kept in memory because the fan page re-reads it on a
/// timer and it only changes when this process writes it.
static CACHE: OnceLock<Mutex<Option<Option<Calibration>>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<Option<Calibration>>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

pub fn save(calibration: &Calibration) -> Result<(), String> {
    let path = cache_path().ok_or("no config directory")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(calibration).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| e.to_string())?;
    if let Ok(mut cached) = cache().lock() {
        *cached = Some(Some(calibration.clone()));
    }
    Ok(())
}

/// Cached calibration, if this machine was probed before.
///
/// Discarded when the firmware's supported set no longer covers it - a BIOS
/// update can change that set, and a stale ranking would silently pick an
/// index the firmware now rejects.
pub fn load() -> Option<Calibration> {
    if let Ok(cached) = cache().lock() {
        if let Some(value) = cached.as_ref() {
            return value.clone();
        }
    }
    let (value, conclusive) = load_uncached();
    // A verdict reached without being able to read the firmware is not a
    // verdict. Caching it would make one transient WMI failure at the wrong
    // moment permanent for the life of the process: the tiers would stop
    // driving the firmware and the UI would keep asking for a calibration that
    // is sitting right there on disk, until the app restarts.
    if conclusive {
        if let Ok(mut cached) = cache().lock() {
            *cached = Some(value.clone());
        }
    }
    value
}

/// The calibration on disk, plus whether that answer is worth remembering.
///
/// `false` means the file could not be judged - the firmware's supported set
/// was unreadable - rather than judged and rejected.
fn load_uncached() -> (Option<Calibration>, bool) {
    let Some(path) = cache_path() else {
        return (None, true);
    };
    let Ok(text) = fs::read_to_string(path) else {
        return (None, true); // No calibration yet. Settled until one is saved.
    };
    let Ok(calibration) = serde_json::from_str::<Calibration>(&text) else {
        return (None, true); // Corrupt; recalibrating is the only way out.
    };
    let supported = supported();
    if supported.is_empty() {
        return (None, false);
    }
    (
        calibration
            .matches_firmware(&supported, &firmware_identity())
            .then_some(calibration),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreadable(index: u8) -> Measured {
        Measured {
            index,
            pl1_uw: None,
            pl2_uw: None,
        }
    }

    fn measured(index: u8, pl1: u64, pl2: u64) -> Measured {
        Measured {
            index,
            pl1_uw: Some(pl1),
            pl2_uw: Some(pl2),
        }
    }

    #[test]
    fn identical_readings_are_not_a_measured_ranking() {
        // A machine where only plain intel-rapl is readable samples the same
        // unchanged ceiling for every profile. Treating that as measured would
        // rank by raw index while claiming otherwise.
        let same = vec![
            measured(0, 55_000_000, 160_000_000),
            measured(1, 55_000_000, 160_000_000),
            measured(4, 55_000_000, 160_000_000),
        ];
        assert!(!readings_are_meaningful(&same));

        let mut mixed = same.clone();
        mixed.push(measured(5, 115_000_000, 160_000_000));
        assert!(readings_are_meaningful(&mixed));
    }

    #[test]
    fn unreadable_rapl_is_not_meaningful() {
        assert!(!readings_are_meaningful(&[unreadable(0), unreadable(1)]));
    }

    /// The failure this guards against: one transient RAPL read failure among
    /// otherwise good samples. `rank()` reads a missing limit as zero watts,
    /// so that profile would sort below every real reading and Quiet would
    /// inherit whatever the firmware's strongest profile happens to be.
    #[test]
    fn one_unreadable_sample_disqualifies_the_whole_ranking() {
        let partial = vec![
            measured(0, 55_000_000, 160_000_000),
            measured(5, 115_000_000, 160_000_000),
            unreadable(4),
        ];
        assert!(!readings_are_meaningful(&partial));

        // Without the incomplete one, the same samples are a valid ranking.
        assert!(readings_are_meaningful(&partial[..2]));
    }

    /// A lone profile has nothing to be ranked against, whatever it reported.
    #[test]
    fn a_single_sample_is_never_a_ranking() {
        assert!(!readings_are_meaningful(&[measured(
            4,
            95_000_000,
            160_000_000
        )]));
        assert!(!readings_are_meaningful(&[]));
    }

    /// The safety net has to cover the case where the *original* index was
    /// never readable, not just the one where writing it back fails: probing
    /// has walked the firmware through every index by then, so returning early
    /// leaves the machine on whichever was last - possibly the hottest.
    #[test]
    fn an_unreadable_original_still_picks_a_fallback() {
        let probed = vec![
            measured(5, 115_000_000, 160_000_000),
            measured(6, 45_000_000, 50_000_000),
        ];
        assert_eq!(restore_fallback(&probed), Some(6));
    }

    /// `restore()` runs before the readings are judged, so it cannot lean on
    /// an incomplete set having been rejected. `rank()` scores a missing limit
    /// as zero watts, which would make the unreadable profile look like the
    /// weakest one available - and it may in fact be the strongest, leaving
    /// the machine at a high power limit nobody asked for.
    #[test]
    fn the_restore_fallback_ignores_profiles_it_could_not_read() {
        let probed = vec![
            measured(0, 55_000_000, 160_000_000),
            unreadable(5),
            measured(6, 45_000_000, 50_000_000),
        ];
        assert_eq!(restore_fallback(&probed), Some(6), "the weakest *read* one");

        // Nothing complete to compare: the lowest index is a neutral guess
        // rather than a wrong claim about which profile is weakest.
        let none_readable = vec![unreadable(5), unreadable(0)];
        assert_eq!(restore_fallback(&none_readable), Some(0));
        assert_eq!(restore_fallback(&[]), None);
    }

    /// The fallback compares with `rank()`, which scores a missing burst as
    /// zero - so a sample that lost only its PL2 would beat a complete one
    /// they tie with on sustained power, and be left active while actually
    /// being the stronger profile.
    #[test]
    fn the_restore_fallback_also_rejects_partial_burst_samples() {
        let probed = vec![
            measured(0, 55_000_000, 90_000_000),
            Measured {
                index: 5,
                pl1_uw: Some(55_000_000),
                pl2_uw: None,
            },
        ];
        assert_eq!(restore_fallback(&probed), Some(0));
    }

    /// PL2 is the tie-breaker in `rank`, so a missing one among real ones is
    /// the same zero-watt trap as a missing PL1, just one field over: where
    /// two profiles share a sustained limit, the one whose burst failed to
    /// read would be ranked the weaker of the two.
    #[test]
    fn a_missing_burst_reading_among_real_ones_disqualifies_the_ranking() {
        let mixed = vec![
            measured(0, 55_000_000, 160_000_000),
            Measured {
                index: 5,
                pl1_uw: Some(55_000_000),
                pl2_uw: None,
            },
        ];
        assert!(!readings_are_meaningful(&mixed));
    }

    /// But a machine that exposes no burst limit at all still ranks fine on
    /// sustained power alone - the rule is all-or-nothing, not mandatory.
    #[test]
    fn sustained_only_readings_are_still_a_ranking() {
        let sustained_only = vec![
            Measured {
                index: 0,
                pl1_uw: Some(55_000_000),
                pl2_uw: None,
            },
            Measured {
                index: 5,
                pl1_uw: Some(115_000_000),
                pl2_uw: None,
            },
        ];
        assert!(readings_are_meaningful(&sustained_only));
    }

    #[test]
    fn a_profile_differing_only_in_burst_still_counts_as_measured() {
        // The PHN16-73's weakest profile is the one that pins PL2 down to the
        // sustained value; a machine whose profiles differ only there is still
        // being tracked by the samples.
        let profiles = vec![
            measured(0, 45_000_000, 160_000_000),
            measured(6, 45_000_000, 50_000_000),
        ];
        assert!(readings_are_meaningful(&profiles));
    }

    // --- the remembered index ---

    fn reads_none() -> Option<u8> {
        panic!("the remembered index should have been used")
    }

    #[test]
    fn a_fresh_index_is_served_without_reading_the_firmware() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        assert_eq!(cache.get(start, || Some(4)), Some(4));
        assert_eq!(cache.get(start + Duration::from_secs(59), reads_none), Some(4));
    }

    /// The backstop: a change nothing announced is seen within a minute.
    #[test]
    fn an_index_older_than_the_backstop_is_read_again() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        cache.get(start, || Some(4));
        assert_eq!(cache.get(start + BACKSTOP, || Some(5)), Some(5));
        assert_eq!(cache.get(start + BACKSTOP + Duration::from_secs(1), reads_none), Some(5));
    }

    /// A notification replaces the index outright and
    /// restarts the backstop, with no read of its own.
    #[test]
    fn a_notified_index_replaces_the_remembered_one() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        cache.get(start, || Some(4));
        let later = start + Duration::from_secs(50);
        cache.put(Some(6), later);
        assert_eq!(cache.get(later + Duration::from_secs(30), reads_none), Some(6));
    }

    /// Resume and a change through platform_profile: the next caller reads.
    #[test]
    fn a_forgotten_index_is_read_by_the_next_caller() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        cache.get(start, || Some(4));
        cache.clear();
        assert_eq!(cache.get(start, || Some(1)), Some(1));
    }

    /// A failed read says nothing about the mode, so it must not hide the
    /// next successful one for a minute.
    #[test]
    fn a_failed_read_is_not_remembered() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        assert_eq!(cache.get(start, || None), None);
        assert_eq!(cache.get(start, || Some(4)), Some(4));
        cache.put(None, start);
        assert_eq!(cache.get(start, || Some(5)), Some(5));
    }

    /// What the change notification hands over: the attribute's text, with
    /// its newline. Anything else is no index, which clears the cache.
    #[test]
    fn the_notified_text_parses_as_an_index() {
        assert_eq!(parse_index("4\n"), Some(4));
        assert_eq!(parse_index(""), None);
        assert_eq!(parse_index("quiet\n"), None);
    }

    /// A live read replaces whatever was remembered, however fresh.
    #[test]
    fn a_live_read_replaces_the_remembered_index() {
        let cache = FirmwareByteCache::new();
        let start = Instant::now();
        cache.put(Some(4), start);
        assert_eq!(cache.refresh(start, || Some(6)), Some(6));
        assert_eq!(cache.get(start, reads_none), Some(6));
        assert_eq!(cache.refresh(start, || None), None);
        assert_eq!(cache.get(start, || Some(1)), Some(1));
    }
}

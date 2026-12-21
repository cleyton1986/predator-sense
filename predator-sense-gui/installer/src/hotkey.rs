use crate::constants::{app, command, hardware, logging, path, timing};
use crate::process::{process_running, spawn_reaped};
use crate::i18n::Language;
use crate::AppResult;
use predator_sense_protocol::battery;
use predator_sense_protocol::cover_logo;
use predator_sense_protocol::darfon;
use predator_sense_protocol::helper::Action as HelperAction;
use predator_sense_protocol::sunrex;
use predator_sense_protocol::temp_limit;
use predator_sense_protocol::thermal_profile;
use serde::{Deserialize, Deserializer};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::mem::{size_of, MaybeUninit};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const USER_CONFIG: &str = ".config/predator-sense/config.json";
const USER_LOG_DIR: &str = ".local/share/predator-sense";
const DAEMON_LOG: &str = "daemon.log";
const DEBUG_LOG_LEVEL: &str = "debug";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LightingCommand {
    target: u8,
    mode: u8,
    brightness: u8,
    speed: u8,
    flag: u8,
    red: u8,
    green: u8,
    blue: u8,
    zones: u16,
}

impl LightingCommand {
    const fn into_bytes(self) -> [u8; hardware::HID_FEATURE_REPORT_LEN] {
        [
            hardware::HID_REPORT_LIGHTING,
            self.target,
            self.mode,
            self.brightness,
            self.speed,
            self.flag,
            self.red,
            self.green,
            self.blue,
            self.zones as u8,
            (self.zones >> 8) as u8,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetCapabilities {
    zone_mask: u16,
    mode_mask: u32,
}

impl TargetCapabilities {
    fn supports(self, mode: u8) -> bool {
        (1..=32).contains(&mode) && self.mode_mask & (1u32 << (mode - 1)) != 0
    }
}

#[derive(Debug, Deserialize)]
struct Config {
    #[serde(default)]
    debug_logging: bool,
    #[serde(default, deserialize_with = "deserialize_rgb_zones")]
    rgb_static_zones: Vec<RgbZone>,
    #[serde(default = "default_brightness")]
    rgb_brightness: i64,
    /// Mirrors the GUI's `rgb_is_static`/`rgb_dynamic_last` (issue #29): which
    /// of the two the keyboard should restore to. Previously this daemon only
    /// ever knew about `rgb_static_zones` and reapplied it unconditionally,
    /// so a keyboard last set to a real native effect (Breath/Neon) got
    /// silently forced back to the old static color on every login/resume.
    #[serde(default = "default_true")]
    rgb_is_static: bool,
    #[serde(default)]
    rgb_dynamic_last: Option<SavedLightingConfig>,
    #[serde(default)]
    cover_logo: Option<CoverLogoConfig>,
    /// Which modes the mode key steps through, per power source, as
    /// `PowerProfile::to_id()` values. Empty means "whatever the firmware
    /// offers", which is what this did before the lists existed.
    #[serde(default)]
    mode_cycle_ac: Vec<String>,
    #[serde(default)]
    mode_cycle_battery: Vec<String>,
    /// What the PredatorSense key does: "app" (open Predator Sense, the
    /// default), "command" (run `predator_key_command`), or "none".
    #[serde(default = "default_predator_key_action")]
    predator_key_action: String,
    #[serde(default)]
    predator_key_command: String,
    /// The GUI's record of what the 2024+ Sunrex keyboard shows
    /// (`magic_rgb_keyboard`). Replayed here only on the PT14-51 family,
    /// whose keyboard forgets it at power-off (issue #76).
    #[serde(default)]
    magic_rgb_keyboard: Option<SavedMagicKeyboard>,
    /// The GUI's record of what the chassis light bar shows (`light_bar`).
    /// Replayed here for a chassis whose bar is the USB strip: it runs its own
    /// boot animation until an effect frame tells it otherwise, and at login
    /// the GUI is not necessarily running (issue #106). A chassis whose bar is
    /// the WMI node has no strip to find, so this does nothing there.
    #[serde(default)]
    light_bar: Option<SavedLightBar>,
    /// The GUI's record of the 2024+ cover logo (`magic_rgb_logo`), written
    /// again after the USB strip's replay: the rear bar shares its lamps.
    #[serde(default)]
    magic_rgb_logo: Option<SavedMagicLogo>,
}

/// The fields of the GUI's `MagicRgbLogoState` the replay needs.
#[derive(Debug, Default, Deserialize)]
struct SavedMagicLogo {
    #[serde(default)]
    effect: Option<String>,
    #[serde(default)]
    brightness: u8,
    #[serde(default)]
    red: u8,
    #[serde(default)]
    green: u8,
    #[serde(default)]
    blue: u8,
}

/// The fields of the GUI's `LightBarState` the replay needs. The mode stays a
/// string: [`darfon::effect_named`] turns it into the strip's numbering, and a
/// mode that grammar cannot spell replays nothing rather than a frame the
/// device would only store.
#[derive(Debug, Default, Deserialize)]
struct SavedLightBar {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    brightness: u8,
    #[serde(default)]
    red: u8,
    #[serde(default)]
    green: u8,
    #[serde(default)]
    blue: u8,
    /// Which of the two USB bars the state addresses: 0 both, 1 front strip and
    /// hand rest, 2 the rear bar (`hardware::light_bar::strip_select`). The
    /// replay has to send to the same node the page wrote, or a user who chose
    /// one bar would get both back after every resume.
    #[serde(default)]
    strip_select: u8,
}

/// The fields of the GUI's `MagicRgbKeyboardState` the replay needs.
#[derive(Debug, Default, Deserialize)]
struct SavedMagicKeyboard {
    #[serde(default)]
    effect: String,
    #[serde(default)]
    brightness: u8,
    #[serde(default)]
    speed: u8,
    #[serde(default)]
    reverse: bool,
    #[serde(default)]
    red: u8,
    #[serde(default)]
    green: u8,
    #[serde(default)]
    blue: u8,
}

fn default_predator_key_action() -> String {
    "app".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            debug_logging: false,
            rgb_static_zones: Vec::new(),
            rgb_brightness: default_brightness(),
            rgb_is_static: true,
            rgb_dynamic_last: None,
            cover_logo: None,
            mode_cycle_ac: Vec::new(),
            mode_cycle_battery: Vec::new(),
            predator_key_action: default_predator_key_action(),
            predator_key_command: String::new(),
            magic_rgb_keyboard: None,
            light_bar: None,
            magic_rgb_logo: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RgbZone {
    zone: i64,
    #[serde(default)]
    red: i64,
    #[serde(default)]
    green: i64,
    #[serde(default)]
    blue: i64,
}

fn deserialize_rgb_zones<'de, D>(deserializer: D) -> Result<Vec<RgbZone>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<RgbZone>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct CoverLogoConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    config: SavedLightingConfig,
}

#[derive(Debug, Deserialize)]
struct SavedLightingConfig {
    #[serde(default)]
    mode: SavedRgbMode,
    #[serde(default = "default_effect_speed")]
    speed: u8,
    #[serde(default = "default_brightness_u8")]
    brightness: u8,
    #[serde(default)]
    direction: SavedDirection,
    #[serde(default)]
    red: u8,
    #[serde(default = "default_green_blue")]
    green: u8,
    #[serde(default = "default_green_blue")]
    blue: u8,
}

impl Default for SavedLightingConfig {
    fn default() -> Self {
        Self {
            mode: SavedRgbMode::Static,
            speed: default_effect_speed(),
            brightness: default_brightness_u8(),
            direction: SavedDirection::default(),
            red: 0,
            green: default_green_blue(),
            blue: default_green_blue(),
        }
    }
}

#[derive(Debug, Default, Deserialize, Clone, Copy, PartialEq, Eq)]
enum SavedRgbMode {
    #[default]
    Static,
    Breath,
    Neon,
    Wave,
    Shifting,
    Zoom,
    #[serde(other)]
    Unsupported,
}

#[derive(Debug, Default, Deserialize, Clone, Copy, PartialEq, Eq)]
enum SavedDirection {
    LeftToRight,
    #[default]
    RightToLeft,
    #[serde(other)]
    Unsupported,
}

impl SavedDirection {
    fn wire_value(self) -> u8 {
        match self {
            Self::LeftToRight => hardware::ENEK5130_DIRECTION_LEFT_TO_RIGHT,
            Self::RightToLeft => hardware::ENEK5130_DIRECTION_RIGHT_TO_LEFT,
            Self::Unsupported => 0,
        }
    }
}

const VERIFIED_PHN16S71_MODEL: &str = "PHN16S-71";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyboardProtocol {
    Generic,
    Phn16s71,
}

fn keyboard_protocol_for_product(product_name: &str) -> KeyboardProtocol {
    if product_name
        .split_whitespace()
        .any(|part| part.eq_ignore_ascii_case(VERIFIED_PHN16S71_MODEL))
    {
        KeyboardProtocol::Phn16s71
    } else {
        KeyboardProtocol::Generic
    }
}

fn default_brightness() -> i64 {
    hardware::RGB_MAX_BRIGHTNESS
}

fn default_brightness_u8() -> u8 {
    hardware::RGB_MAX_BRIGHTNESS as u8
}

fn default_effect_speed() -> u8 {
    hardware::RGB_DEFAULT_SPEED
}

fn default_green_blue() -> u8 {
    u8::MAX
}

fn default_true() -> bool {
    true
}

struct Logger {
    file: Option<File>,
    debug: bool,
}

impl Logger {
    fn from_config(config: &Config, home: &Path) -> Self {
        if !config.debug_logging {
            return Self {
                file: None,
                debug: false,
            };
        }
        let directory = home.join(USER_LOG_DIR);
        let path = directory.join(DAEMON_LOG);
        let _ = fs::create_dir_all(&directory);
        rotate_log(&path);
        let file = OpenOptions::new().create(true).append(true).open(path).ok();
        Self {
            file,
            debug: std::env::var("PREDATOR_LOG_LEVEL").as_deref() == Ok(DEBUG_LOG_LEVEL),
        }
    }

    fn info(&mut self, message: impl AsRef<str>) {
        self.write("INFO", message.as_ref());
    }

    fn debug(&mut self, message: impl AsRef<str>) {
        if self.debug {
            self.write("DEBUG", message.as_ref());
        }
    }

    fn error(&mut self, message: impl AsRef<str>) {
        self.write("ERROR", message.as_ref());
    }

    fn write(&mut self, level: &str, message: &str) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(file, "{timestamp} {level} {message}");
        let _ = file.flush();
    }
}

pub(crate) fn run() -> AppResult {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "predator-sense-hotkey: HOME não está definido".to_string())?;
    let config_path = home.join(USER_CONFIG);
    let config = load_config(&config_path);
    let mut logger = Logger::from_config(&config, &home);
    logger.info(format!("Daemon Rust iniciado, PID {}", std::process::id()));

    // Before the lighting, and before any device is opened.
    //
    // Before the lighting because on models where the firmware ties keyboard
    // colour to the power mode, writing the profile repaints the keyboard -
    // restoring the user's colours first would just have them overwritten a
    // moment later.
    //
    // Before the devices because this is the fallback for a home that was not
    // mounted when the boot service ran (systemd-homed, eCryptfs, NFS), and a
    // machine with no recognised input device would otherwise return below and
    // never reach it - leaving the firmware on its boot default all session.
    reapply_thermal_profile(&mut logger);
    reapply_temp_limit(&mut logger);

    restore_lighting_with_retries(&config_path, &mut logger);
    reapply_sunrex_keyboard(&config_path, &mut logger);
    reapply_ph18_73_keyboard(&config_path, &mut logger);
    reapply_wmi_cover_logo(&config_path, &mut logger);
    reapply_darfon_strip(&config_path, &mut logger);

    // Not an error on its own: the mode key below is an independent report
    // source on an entirely different device, and a model whose keyboard is
    // named something this does not recognise would otherwise lose the mode key
    // too - the very hardware mode_key.json exists to support. Only the absence
    // of *both* ends the daemon, which is checked once they have all been
    // opened.
    let paths = match find_keyboards(Path::new(path::INPUT_DEVICES)) {
        Ok(paths) if paths.is_empty() => {
            logger.info(
                "Nenhum teclado de hotkey compatível encontrado; seguindo só com a tecla de modo",
            );
            paths
        }
        Ok(paths) => {
            logger.info(format!("Monitorando: {:?}", paths));
            paths
        }
        // Kept loud even though it is no longer fatal: this used to exit with
        // the real reason, and "permission denied" or "/proc not mounted"
        // points somewhere completely different from the generic input-group
        // advice the daemon would otherwise end on.
        Err(error) => {
            logger.error(format!("Falha ao ler {}: {error}", path::INPUT_DEVICES));
            Vec::new()
        }
    };

    // Polls between attempts to reopen a device that went away. The poll
    // interval is timing::HOTKEY_POLL_MS (5 s), so this retries about every
    // 30 s: fast enough that a module reload or a replug is not noticed, slow
    // enough that a genuinely absent node costs one open() a minute.
    const REOPEN_EVERY_POLLS: u8 = 6;

    // O terceiro campo marca o EC HID. Guardar um indice separado seria um bug:
    // devices sao removidos quando desconectam, e os indices dos seguintes
    // deslizam - fazendo o "indice do EC" apontar para um teclado.
    let mut devices: Vec<(PathBuf, File, DeviceKind)> = Vec::new();
    for path in paths {
        match File::open(&path) {
            Ok(file) => devices.push((path, file, DeviceKind::Input)),
            Err(error) => logger.error(format!("Falha ao abrir {}: {error}", path.display())),
        }
    }
    // The mode-switch key reports only here, as a raw HID input report, and
    // produces no input-subsystem event - so it is polled alongside the
    // keyboards but parsed differently. Optional: older models have no such
    // key, and without the udev rule the node stays root-only.
    // Loaded first: on a chassis where both keys share the EC node, the user's
    // mode_key.json decides which of the two a report belongs to.
    let mode_key = ModeKey::load(&home);
    match find_predator_key_hid(&mode_key) {
        Some((path, kind)) => match File::open(&path) {
            Ok(file) => {
                logger.info(format!("Tecla PredatorSense: monitorando {}", path.display()));
                devices.push((path, file, kind));
            }
            Err(error) => logger.error(format!(
                "Tecla PredatorSense: {} não pôde ser aberto: {error}",
                path.display()
            )),
        },
        None => logger.info(
            "Tecla PredatorSense: nenhum nó HID acessível (regra udev ausente?)".to_string(),
        ),
    }

    let (ec_hids, ec_candidates) = find_ec_hid(&mode_key);
    // Every matching node is polled, not just the first: see find_ec_hid. One
    // node failing to open must not drop the others - on a composite keyboard
    // the one that carries the key may well be the one after the failure.
    for path in &ec_hids {
        match File::open(path) {
            Ok(file) => {
                logger.info(format!("Tecla de modo: monitorando {}", path.display()));
                devices.push((path.clone(), file, DeviceKind::ModeKey));
            }
            Err(error) => logger.info(format!(
                "Tecla de modo indisponível em {} ({error}); confira o grupo input",
                path.display()
            )),
        }
    }
    // Logged rather than silent: on a model whose EC reports a different
    // product id this list is what lets the user point mode_key.json at
    // the right device instead of concluding the key is unsupported.
    if !ec_hids.is_empty() {
        // Already logged per node above.
    } else if ec_candidates.is_empty() {
        logger.debug("Tecla de modo: nenhum dispositivo HID Acer encontrado")
    } else {
        logger.info(format!(
            "Tecla de modo: nenhum dispositivo casou com {}:{}; candidatos Acer: {}",
            mode_key.vendor,
            mode_key.product,
            ec_candidates.join(", ")
        ))
    }

    if devices.is_empty() {
        return Err(Language::detect()
            .select(
                "predator-sense-hotkey: no input device could be opened; check the input group (log out and back in after it is added)",
                "predator-sense-hotkey: nenhum dispositivo pôde ser aberto; verifique o grupo input",
            )
            .into());
    }

    let mut last_activation =
        Instant::now() - Duration::from_secs(timing::HOTKEY_INITIAL_DEBOUNCE_SECS);
    // A debounce of its own: the mode key and the PredatorSense key are
    // different keys on different report sources doing different things, so
    // sharing one timestamp would make pressing one swallow the other for
    // HOTKEY_DEBOUNCE_SECS. This only ever suppresses key repeat on the mode
    // key itself.
    let mut last_mode_activation = last_activation;
    let mut last_suspend_offset = suspend_offset();
    // Devices that went away, kept so they can be picked up again. A node
    // disappearing is routine rather than terminal: a facer reload removes
    // and recreates its input device (so does every DKMS rebuild after a
    // kernel upgrade, and --reload-module), a USB keyboard can be replugged,
    // and a Bluetooth one reconnects. Dropping such a device permanently
    // leaves whatever it served dead - the mode key or the PredatorSense key -
    // with the daemon still running and nothing to say it is half deaf.
    let mut lost: Vec<(PathBuf, DeviceKind)> = Vec::new();
    let mut reopen_countdown = REOPEN_EVERY_POLLS;
    while !devices.is_empty() || !lost.is_empty() {
        let mut poll_fds = devices
            .iter()
            .map(|(_, file, _)| libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect::<Vec<_>>();
        // SAFETY: poll_fds points to initialized pollfd values for the duration of this call.
        let ready = unsafe {
            libc::poll(
                poll_fds.as_mut_ptr(),
                poll_fds.len() as _,
                timing::HOTKEY_POLL_MS,
            )
        };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("predator-sense-hotkey: poll falhou: {error}"));
        }

        let current_suspend_offset = suspend_offset();
        if resumed_since(last_suspend_offset, current_suspend_offset) {
            logger.info("Retorno de suspensão detectado; restaurando perfil e iluminação");
            // Thermal first, for the same reason as at startup: writing the
            // firmware profile repaints the keyboard on models that tie the
            // two together, so restoring the lighting first would lose it.
            // The firmware does not always keep its profile across a suspend
            // cycle, and unlike the lighting nothing else would notice - the
            // index changes with no event anywhere.
            reapply_thermal_profile(&mut logger);
            // The TCC offset does not always survive a suspend cycle either -
            // it is a register the firmware owns, restored to its own value on
            // resume on some machines - and like the firmware profile, nothing
            // else would notice: the ceiling silently goes back up with no
            // event anywhere. A no-op when the hardware still holds it.
            reapply_temp_limit(&mut logger);
            restore_lighting_with_retries(&config_path, &mut logger);
            reapply_sunrex_keyboard(&config_path, &mut logger);
            reapply_ph18_73_keyboard(&config_path, &mut logger);
            reapply_wmi_cover_logo(&config_path, &mut logger);
            reapply_darfon_strip(&config_path, &mut logger);
        }
        last_suspend_offset = current_suspend_offset;

        for index in (0..devices.len()).rev() {
            let events = poll_fds[index].revents;
            if events & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                logger.error(format!(
                    "Dispositivo {} foi desconectado",
                    devices[index].0.display()
                ));
                let (path, _, is_ec) = devices.remove(index);
                lost.push((path, is_ec));
                continue;
            }
            if events & libc::POLLIN == 0 {
                continue;
            }
            let kind = devices[index].2;
            if matches!(kind, DeviceKind::PredatorKey | DeviceKind::EcPredatorKey) {
                match read_predator_key(&mut devices[index].1, kind) {
                    Ok(ConsumerReport::PredatorKey) => {
                        if last_activation.elapsed()
                            > Duration::from_secs(timing::HOTKEY_DEBOUNCE_SECS)
                        {
                            last_activation = Instant::now();
                            let config = load_config(&config_path);
                            run_predator_key_action(&mut logger, &config);
                        }
                    }
                    // No debounce: every press is one step of the keyboard's
                    // own brightness, and the app reads the level it ends on
                    // (or takes the step itself while it draws the keyboard).
                    Ok(ConsumerReport::Brightness(key)) => {
                        notify_keyboard_brightness(&mut logger, key)
                    }
                    Ok(ConsumerReport::Other) => {}
                    Err(error) => {
                        logger.error(format!("Tecla PredatorSense: leitura falhou: {error}"));
                        // Queued for reopening like every other branch here. It
                        // used to be dropped outright, so one transient read
                        // error - a re-enumeration on resume, say - disabled
                        // the key until the daemon was restarted.
                        let (path, _, is_ec) = devices.remove(index);
                        lost.push((path, is_ec));
                    }
                }
                continue;
            }
            if devices[index].2 == DeviceKind::ModeKey {
                match read_mode_key(&mut devices[index].1, &mode_key) {
                    Ok(true) => {
                        if last_mode_activation.elapsed()
                            > Duration::from_secs(timing::HOTKEY_DEBOUNCE_SECS)
                        {
                            last_mode_activation = Instant::now();
                            cycle_thermal_profile(&mut logger, &config_path);
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        logger.error(format!("Leitura do EC falhou: {error}"));
                        let (path, _, is_ec) = devices.remove(index);
                        lost.push((path, is_ec));
                    }
                }
                continue;
            }
            match read_input_event(&mut devices[index].1) {
                Ok(event)
                    if event.type_ == hardware::INPUT_EVENT_KEY
                        && event.value == hardware::INPUT_VALUE_PRESS
                        && predator_key_code_matches(
                            event.code,
                            predator_sense_protocol::dmi::product_name(),
                            || is_internal_keyboard(&devices[index].0),
                        ) =>
                {
                    logger.debug(format!(
                        "Keycode {} em {}",
                        event.code,
                        devices[index].0.display()
                    ));
                    if last_activation.elapsed() > Duration::from_secs(timing::HOTKEY_DEBOUNCE_SECS)
                    {
                        last_activation = Instant::now();
                        activate_app(&mut logger);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    logger.error(format!(
                        "Leitura de {} falhou: {error}",
                        devices[index].0.display()
                    ));
                    let (path, _, is_ec) = devices.remove(index);
                    lost.push((path, is_ec));
                }
            }
        }

        // Reopening is attempted on a timer, not on every poll: with the node
        // genuinely absent this would otherwise be an open() per poll
        // interval for as long as the machine runs.
        if !lost.is_empty() {
            reopen_countdown -= 1;
            if reopen_countdown == 0 {
                reopen_countdown = REOPEN_EVERY_POLLS;
                lost.retain(|(path, is_ec)| match File::open(path) {
                    Ok(file) => {
                        logger.info(format!("Dispositivo {} reconectado", path.display()));
                        devices.push((path.clone(), file, *is_ec));
                        false
                    }
                    // Still gone, or still root-only: keep waiting quietly.
                    Err(_) => true,
                });
            }
        }
    }
    Err("predator-sense-hotkey: todos os dispositivos foram desconectados".into())
}

/// Which HID device the physical mode-switch key reports on, and what it
/// sends.
///
/// The defaults are what was captured on a Predator PHN16-73. The vendor is
/// Acer's and holds everywhere; the product id and the report bytes are the
/// parts expected to differ across models, and there is no way to derive them
/// without the hardware in hand - so they are overridable through
/// `~/.config/predator-sense/mode_key.json`:
///
/// ```json
/// { "product": "0000174B", "report": [4, 133, 255] }
/// ```
///
/// A file of its own rather than a key in `config.json`, because the GUI
/// reserializes that file wholesale and would drop a field it does not know.
/// Anyone whose key does not work can find the right values from the candidate
/// list this daemon logs at startup plus `sudo hexdump -C /dev/hidrawN`, and
/// report them so the defaults can grow a per-model table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModeKey {
    vendor: String,
    product: String,
    report: Vec<u8>,
}

/// `mode_key.json` as written: every field optional, so a partial override
/// keeps this chassis's defaults for what it omits rather than the EC's.
#[derive(Deserialize)]
struct ModeKeyOverride {
    vendor: Option<String>,
    product: Option<String>,
    report: Option<Vec<u8>>,
}

fn default_ec_vendor() -> String {
    hardware::EC_HID_VENDOR.to_string()
}

fn default_ec_product() -> String {
    hardware::EC_HID_PRODUCT.to_string()
}

fn default_mode_key_report() -> Vec<u8> {
    hardware::EC_HID_MODE_KEY_REPORT.to_vec()
}

impl Default for ModeKey {
    fn default() -> Self {
        Self {
            vendor: default_ec_vendor(),
            product: default_ec_product(),
            report: default_mode_key_report(),
        }
    }
}

/// Chassis whose mode key does not report through the EC, as
/// `(model, vendor, product, report)`.
///
/// On the PT14-51 the key reports on the Sunrex keyboard's interface 1.2
/// instead (issue #76). Gated by model like [`PREDATOR_KEY_MODELS`]: the same
/// keyboard may ship on other chassis where `04 81 FF` means something else.
///
/// The product is the whole `766A`-`766E` range, one id per keyboard layout
/// SKU of the same keyboard: `766D` was measured, and a `766A` unit needed
/// `mode_key.json` with the same report before this (issue #76).
///
/// On the PHN16-I71 the key does report through the EC, with the usual report,
/// but the EC's product id there is `1825` (issue #107).
const MODE_KEY_MODELS: &[(&str, &str, &str, [u8; 3])] = &[
    ("PT14-51", "05AF", "766A-766E", [0x04, 0x81, 0xFF]),
    ("PHN16-I71", "1025", "1825", hardware::EC_HID_MODE_KEY_REPORT),
];

impl ModeKey {
    const CONFIG: &'static str = ".config/predator-sense/mode_key.json";

    /// The built-in mapping for a DMI product name: the entry from
    /// [`MODE_KEY_MODELS`] when one names this chassis, compared as whole
    /// words, and the EC's otherwise.
    fn for_product(name: &str) -> Self {
        name.split_whitespace()
            .find_map(|part| {
                MODE_KEY_MODELS
                    .iter()
                    .find(|(model, ..)| part.eq_ignore_ascii_case(model))
            })
            .map(|(_, vendor, product, report)| Self {
                vendor: vendor.to_string(),
                product: product.to_string(),
                report: report.to_vec(),
            })
            .unwrap_or_default()
    }

    fn chassis_default() -> Self {
        Self::for_product(&fs::read_to_string(path::PRODUCT_NAME).unwrap_or_default())
    }

    fn load(home: &Path) -> Self {
        let path = home.join(Self::CONFIG);
        let Ok(data) = fs::read(&path) else {
            return Self::chassis_default();
        };
        // Reported rather than silently defaulted: someone who wrote this file
        // is trying to make a dead key work, and falling back without a word
        // looks exactly like the key still being unsupported.
        match serde_json::from_slice::<ModeKeyOverride>(&data) {
            Ok(file) => {
                let base = Self::chassis_default();
                Self {
                    vendor: file.vendor.unwrap_or(base.vendor),
                    product: file.product.unwrap_or(base.product),
                    report: file.report.unwrap_or(base.report),
                }
            }
            Err(error) => {
                eprintln!(
                    "predator-sense-hotkey: {} é inválido ({error}); usando os valores padrão",
                    path.display()
                );
                Self::chassis_default()
            }
        }
    }

    /// Whether a `HID_ID=` line names this device.
    ///
    /// `HID_ID` is `BUS:VENDOR:PRODUCT` with the ids zero-padded to 8 hex
    /// digits; the comparison ignores case and any leading zeroes so a
    /// hand-written override may say `1025` or `00001025`. The product may
    /// also be an inclusive range, `766A-766E`.
    fn matches(&self, hid_id: &str) -> bool {
        let mut parts = hid_id.split(':');
        let (Some(_bus), Some(vendor), Some(product)) = (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        fn same(a: &str, b: &str) -> bool {
            a.trim_start_matches('0')
                .eq_ignore_ascii_case(b.trim_start_matches('0'))
        }
        fn hex(s: &str) -> Option<u32> {
            u32::from_str_radix(s.trim(), 16).ok()
        }
        let product_matches = match self.product.split_once('-') {
            Some((first, last)) => match (hex(first), hex(last), hex(product)) {
                (Some(first), Some(last), Some(product)) => (first..=last).contains(&product),
                _ => false,
            },
            None => same(product, &self.product),
        };
        same(vendor, &self.vendor) && product_matches
    }

    /// Whether a report just read from the device is a mode-key press.
    ///
    /// The EC sends one short report per press with no separate release, so
    /// there is nothing to debounce on the report itself - the caller still
    /// debounces to protect against key repeat.
    fn is_press(&self, report: &[u8]) -> bool {
        !self.report.is_empty()
            && report.len() >= self.report.len()
            && report.starts_with(&self.report)
    }
}

/// Locates the hidraw nodes the mode-switch key may report on.
///
/// Never hard-code /dev/hidrawN: the numbering changes between boots.
///
/// Returns **every** matching node, not just the first. A composite keyboard
/// exposes one hidraw node per USB interface, all answering to the same vendor
/// and product id, and only one of them carries the key: on a PT14-51 (issue
/// #44) four nodes share `05AF:766D` and the key reports on interface 1.2
/// alone, so keeping the first match is a one-in-four guess that leaves the key
/// silently dead the other three times. Extra nodes cost an idle file
/// descriptor each and the report itself identifies the press, so listening to
/// all of them removes the guess for free.
///
/// Also returns every HID device seen whose vendor is either the Acer EC or
/// whatever `mode_key.json` asks for. The candidate list is what makes this
/// diagnosable on a model whose key lives somewhere else entirely: the daemon
/// logs it, and the user can point `mode_key.json` at the right one instead of
/// the key simply staying dead.
fn find_ec_hid(mode_key: &ModeKey) -> (Vec<PathBuf>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
        return (found, candidates);
    };
    for entry in entries.flatten() {
        // Skip, never abort: one unreadable node among a dozen must not hide
        // the EC behind it. An earlier revision used `?` here and gave up on
        // the whole scan at the first hidraw without a readable uevent.
        let Ok(uevent) = fs::read_to_string(entry.path().join("device/uevent")) else {
            continue;
        };
        let Some(hid_id) = uevent
            .lines()
            .find_map(|line| line.strip_prefix("HID_ID="))
            .map(str::trim)
        else {
            continue;
        };
        let node = PathBuf::from("/dev").join(entry.file_name());
        if hid_id.split(':').nth(1).is_some_and(|vendor| {
            let vendor = vendor.trim_start_matches('0');
            vendor.eq_ignore_ascii_case(hardware::EC_HID_VENDOR.trim_start_matches('0'))
                || vendor.eq_ignore_ascii_case(mode_key.vendor.trim_start_matches('0'))
        }) {
            let name = uevent
                .lines()
                .find_map(|line| line.strip_prefix("HID_NAME="))
                .unwrap_or("?");
            candidates.push(format!("{} [{hid_id}] {name}", node.display()));
        }
        if mode_key.matches(hid_id) {
            found.push(node);
        }
    }
    // Directory order is not stable between boots; sorting keeps the log and
    // the polled order reading the same way twice.
    found.sort();
    candidates.sort();
    (found, candidates)
}

/// Reads one input report and reports whether it is the mode-switch key.
/// What a watched node reports, so one loop can serve three sources.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceKind {
    /// evdev node carrying `PREDATOR_KEY_CODE`.
    Input,
    /// Raw HID node the mode-switch key reports on (older/other models).
    ModeKey,
    /// Raw HID node the PredatorSense key reports on.
    PredatorKey,
    /// The same key where it reports on the EC's node (PHN16-I71).
    EcPredatorKey,
}

/// The PredatorSense key's HID report on the Chicony keyboard's consumer
/// interface.
///
/// The key reports usage 0xC9 on the keyboard interface and this vendor
/// consumer usage on interface 2, and the kernel maps neither - it produces no
/// input event whatsoever, which is why the key appears dead. Interface 2
/// carries consumer controls rather than the keystroke stream, so watching it
/// does not mean watching what is typed.
const PREDATOR_KEY_HID_REPORT: [u8; 3] = [0x04, 0x81, 0xFF];
/// The Fn backlight keys, up and down, on the same node (PH16-71). The
/// keyboard has already changed its own brightness when these arrive; they
/// only say that it did. With Fn held the node also sends `04 8a ff`, and
/// `04 00 00` on release; neither means anything here.
const BACKLIGHT_UP_HID_REPORT: [u8; 3] = [0x04, 0x7C, 0xFF];
const BACKLIGHT_DOWN_HID_REPORT: [u8; 3] = [0x04, 0x7D, 0xFF];
const PREDATOR_KEY_HID_VENDOR: &str = "04F2";
const PREDATOR_KEY_HID_PRODUCT: &str = "0117";
const PREDATOR_KEY_HID_INTERFACE: &str = "02";

/// Chassis whose PredatorSense key reports on the EC's HID node instead of the
/// Chicony keyboard, as `(model, vendor, product)`. The report is the same,
/// and the mode key shares the node with `04 85 ff` (issue #107).
const EC_PREDATOR_KEY_MODELS: &[(&str, &str, &str)] = &[("PHN16-I71", "1025", "1825")];

/// Where this chassis's PredatorSense key reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PredatorKeySource {
    /// Interface 2 of the Chicony keyboard.
    Chicony,
    /// The EC's HID node with these ids.
    Ec {
        vendor: &'static str,
        product: &'static str,
    },
}

/// `None` unless DMI names one of
/// [`predator_sense_protocol::dmi::PREDATOR_KEY_MODELS`], compared as whole
/// whitespace-separated words so `PH16-71` does not match `PH16-71X`.
fn predator_key_source(product_name: &str) -> Option<PredatorKeySource> {
    use predator_sense_protocol::dmi;
    if !dmi::matches_model(product_name, dmi::PREDATOR_KEY_MODELS) {
        return None;
    }
    let ec = EC_PREDATOR_KEY_MODELS
        .iter()
        .find(|(model, ..)| dmi::matches_model(product_name, &[model]));
    Some(match ec {
        Some(&(_, vendor, product)) => PredatorKeySource::Ec { vendor, product },
        None => PredatorKeySource::Chicony,
    })
}

/// Whether the EC node named by `hid_id` is to be watched for the key.
///
/// Not when `mode_key.json` gave the key's own report on this node to the mode
/// key: the user's file wins, and one press must not do both.
fn ec_predator_key_matches(vendor: &str, product: &str, mode_key: &ModeKey, hid_id: &str) -> bool {
    let key = ModeKey {
        vendor: vendor.to_string(),
        product: product.to_string(),
        report: PREDATOR_KEY_HID_REPORT.to_vec(),
    };
    key.matches(hid_id) && !(mode_key.matches(hid_id) && mode_key.is_press(&PREDATOR_KEY_HID_REPORT))
}

/// Chassis the Chicony report was confirmed on.
///
/// `04F2:0117` is not unique to it - the same Chicony controller ships on the
/// Helios 300 / PH317-56 generation. Without this gate the daemon would open
/// interface 2 there too and treat any report starting `04 81 FF` as the
/// PredatorSense key, launching the app (or, if the user bound a command,
/// running it) when some ordinary consumer key is pressed.
/// Locates that node. `None` when this is not a chassis with the key, when
/// the device is absent, or when the udev rule granting group access was
/// never installed.
///
/// DMI is read through [`predator_sense_protocol::dmi::product_name`], which
/// honours `PREDATOR_SENSE_FORCE_MODEL` like the GUI does: forcing a model
/// must not give the rebinding page without the daemon that makes the key work.
fn find_predator_key_hid(mode_key: &ModeKey) -> Option<(PathBuf, DeviceKind)> {
    match predator_key_source(predator_sense_protocol::dmi::product_name())? {
        PredatorKeySource::Chicony => {
            find_chicony_predator_key_hid().map(|node| (node, DeviceKind::PredatorKey))
        }
        PredatorKeySource::Ec { vendor, product } => {
            find_ec_predator_key_hid(vendor, product, mode_key)
                .map(|node| (node, DeviceKind::EcPredatorKey))
        }
    }
}

fn find_ec_predator_key_hid(vendor: &str, product: &str, mode_key: &ModeKey) -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hidraw").ok()?;
    for entry in entries.flatten() {
        let Ok(uevent) = fs::read_to_string(entry.path().join("device/uevent")) else {
            continue;
        };
        let matches_device = uevent.lines().any(|line| {
            line.strip_prefix("HID_ID=")
                .is_some_and(|id| ec_predator_key_matches(vendor, product, mode_key, id.trim()))
        });
        if !matches_device {
            continue;
        }
        let node = PathBuf::from("/dev").join(entry.file_name());
        if node.exists() {
            return Some(node);
        }
    }
    None
}

fn find_chicony_predator_key_hid() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hidraw").ok()?;
    for entry in entries.flatten() {
        let base = entry.path();
        let Ok(uevent) = fs::read_to_string(base.join("device/uevent")) else {
            continue;
        };
        let matches_device = uevent.lines().any(|line| {
            line.strip_prefix("HID_ID=").is_some_and(|id| {
                let id = id.to_ascii_uppercase();
                id.contains(PREDATOR_KEY_HID_VENDOR) && id.contains(PREDATOR_KEY_HID_PRODUCT)
            })
        });
        if !matches_device {
            continue;
        }
        let interface = fs::read_to_string(base.join("device/../bInterfaceNumber"))
            .unwrap_or_default();
        if interface.trim() != PREDATOR_KEY_HID_INTERFACE {
            continue;
        }
        let node = PathBuf::from("/dev").join(entry.file_name());
        if node.exists() {
            return Some(node);
        }
    }
    None
}

/// What one report on the PredatorSense key's node was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsumerReport {
    PredatorKey,
    /// An Fn backlight key: the keyboard's brightness changed, up or down.
    Brightness(BacklightKey),
    Other,
}

/// Which Fn backlight key was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BacklightKey {
    Up,
    Down,
}

impl BacklightKey {
    /// Its name in the app action's parameter.
    fn name(self) -> &'static str {
        match self {
            BacklightKey::Up => app::KEYBOARD_BRIGHTNESS_UP,
            BacklightKey::Down => app::KEYBOARD_BRIGHTNESS_DOWN,
        }
    }
}

/// The Fn backlight key a report is, if it is one.
fn backlight_key(buffer: &[u8]) -> Option<BacklightKey> {
    if buffer.starts_with(&BACKLIGHT_UP_HID_REPORT) {
        Some(BacklightKey::Up)
    } else if buffer.starts_with(&BACKLIGHT_DOWN_HID_REPORT) {
        Some(BacklightKey::Down)
    } else {
        None
    }
}

fn classify_consumer_report(buffer: &[u8]) -> ConsumerReport {
    if buffer.starts_with(&PREDATOR_KEY_HID_REPORT) {
        ConsumerReport::PredatorKey
    } else if let Some(key) = backlight_key(buffer) {
        ConsumerReport::Brightness(key)
    } else {
        ConsumerReport::Other
    }
}

/// What a report means on the node it came from. The Fn backlight reports were
/// only ever seen on the Chicony keyboard, so on the EC node the PredatorSense
/// key is the one report acted on.
fn classify_predator_key_report(buffer: &[u8], kind: DeviceKind) -> ConsumerReport {
    match classify_consumer_report(buffer) {
        ConsumerReport::Brightness(_) if kind == DeviceKind::EcPredatorKey => ConsumerReport::Other,
        report => report,
    }
}

fn read_predator_key(file: &mut File, kind: DeviceKind) -> Result<ConsumerReport, std::io::Error> {
    let mut buffer = [0u8; 64];
    let read = file.read(&mut buffer)?;
    Ok(classify_predator_key_report(&buffer[..read], kind))
}

/// Runs whatever the user bound the PredatorSense key to.
fn run_predator_key_action(logger: &mut Logger, config: &Config) {
    match config.predator_key_action.as_str() {
        "none" => {}
        "command" => {
            let command = config.predator_key_command.trim();
            if command.is_empty() {
                logger.error("Tecla PredatorSense: nenhum comando configurado".to_string());
                return;
            }
            let mut shell = Command::new("/bin/sh");
            shell
                .arg("-c")
                .arg(command)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            ensure_display(&mut shell);
            if let Err(error) = spawn_reaped(&mut shell) {
                logger.error(format!("Tecla PredatorSense: '{command}' falhou: {error}"));
            }
        }
        // "app" and anything unrecognised: open the app, the default.
        _ => activate_app(logger),
    }
}

fn read_mode_key(file: &mut File, mode_key: &ModeKey) -> Result<bool, std::io::Error> {
    let mut buffer = [0u8; 64];
    let read = file.read(&mut buffer)?;
    Ok(mode_key.is_press(&buffer[..read]))
}

/// Everything the firmware currently says about its thermal profiles.
struct FirmwareProfiles {
    current: Option<u8>,
    supported: Vec<u8>,
}

fn read_firmware_profiles() -> Option<FirmwareProfiles> {
    let sysfs = Path::new(thermal_profile::SYSFS_ROOT);
    let index = sysfs.join(thermal_profile::SYSFS_INDEX);
    if !index.exists() {
        return None;
    }
    let supported = fs::read_to_string(sysfs.join(thermal_profile::SYSFS_SUPPORTED))
        .ok()
        .as_deref()
        .and_then(thermal_profile::parse_mask)
        .map(thermal_profile::indices_from_mask)
        .unwrap_or_default();
    Some(FirmwareProfiles {
        current: fs::read_to_string(&index)
            .ok()
            .and_then(|value| value.trim().parse().ok()),
        supported,
    })
}

/// The order the key steps through, weakest to strongest where that is known.
///
/// The GUI's calibration is preferred because raw index order is NOT power
/// order on this firmware - index 6 is the weakest and 5 the strongest - so
/// cycling by bit position jumps around instead of stepping up as the key is
/// meant to. A calibration that no longer matches what the firmware accepts
/// (BIOS update) is discarded rather than used to write a rejected index.
/// App tier for a `PowerProfile::to_id()` value. The GUI crate owns the enum,
/// so the daemon maps the ids by hand rather than depending on it.
fn tier_for_profile_id(id: &str) -> Option<u8> {
    match id {
        "eco" => Some(0),
        "quiet" => Some(1),
        "balanced" => Some(2),
        "performance" => Some(3),
        "turbo" => Some(4),
        _ => None,
    }
}

fn on_ac_power() -> Option<bool> {
    let entries = fs::read_dir(Path::new(battery::SYSFS_ROOT).join("class/power_supply")).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        // Skip an entry that will not answer rather than abandoning the scan:
        // a wireless mouse, a headset or a UPS shows up here too, and `?` on
        // its unreadable `type` used to return None for the whole function
        // before the real Mains supply was ever reached. The caller defaults
        // to AC on None, so that silently ran the AC cycle while on battery.
        let Ok(kind) = fs::read_to_string(path.join("type")) else {
            continue;
        };
        if kind.trim() != "Mains" {
            continue;
        }
        let Ok(online) = fs::read_to_string(path.join("online")) else {
            continue;
        };
        return Some(online.trim() == "1");
    }
    None
}

/// The user's own cycle for the current power source, as firmware indices.
///
/// `None` when no list is configured, or when none of the listed modes map to
/// a profile this firmware actually supports - in either case the caller falls
/// back to the firmware's full order rather than leaving the key doing nothing.
fn custom_cycle_order(config: &Config, on_ac: bool, supported: &[u8]) -> Option<Vec<u8>> {
    let ids = if on_ac {
        &config.mode_cycle_ac
    } else {
        &config.mode_cycle_battery
    };
    if ids.is_empty() {
        return None;
    }
    let calibration = thermal_profile::calibration_path()
        .and_then(|path| fs::read(path).ok())
        .and_then(|data| serde_json::from_slice::<thermal_profile::Calibration>(&data).ok())?;
    let mut order = Vec::new();
    for id in ids {
        let Some(tier) = tier_for_profile_id(id) else {
            continue;
        };
        let Some(index) = calibration.index_for_tier(tier) else {
            continue;
        };
        if supported.contains(&index) && !order.contains(&index) {
            order.push(index);
        }
    }
    (!order.is_empty()).then_some(order)
}

fn cycle_order(supported: &[u8]) -> Vec<u8> {
    let calibration = thermal_profile::calibration_path()
        .and_then(|path| fs::read(path).ok())
        .and_then(|data| serde_json::from_slice::<thermal_profile::Calibration>(&data).ok());
    cycle_order_from(calibration, supported)
}

fn cycle_order_from(
    calibration: Option<thermal_profile::Calibration>,
    supported: &[u8],
) -> Vec<u8> {
    calibration
        .filter(|calibration| {
            calibration.matches_firmware(
                supported,
                &thermal_profile::firmware_identity(Path::new(thermal_profile::SYSFS_ROOT)),
            )
        })
        .map(|calibration| {
            calibration
                .profiles
                .iter()
                .map(|profile| profile.index)
                .collect::<Vec<u8>>()
        })
        .unwrap_or_else(|| supported.to_vec())
}

/// Cycles to the next firmware thermal profile, wrapping at the top.
///
/// Mirrors the "Mode Cycle Switching" behaviour the Windows app offers for this
/// key.
///
/// The manual notes mode switching only works with the battery at 40% or above;
/// below that the firmware silently refuses, so say so instead of leaving the
/// user wondering why the key did nothing.
fn cycle_thermal_profile(logger: &mut Logger, config_path: &Path) {
    let Some(firmware) = read_firmware_profiles() else {
        logger.debug("Tecla de modo: firmware não expõe thermal_profile");
        return;
    };
    if firmware.supported.is_empty() {
        logger.error("Tecla de modo: firmware não reportou perfis suportados");
        return;
    }

    // Resolved, not assumed: the battery is BAT0 on some Acer models and BAT1
    // on others (issue #28). Unreadable capacity is not a reason to refuse the
    // key - the firmware is the one enforcing the rule, this only explains it.
    if let Some(percent) = battery::device(Path::new(battery::SYSFS_ROOT))
        .and_then(|device| fs::read_to_string(device.join("capacity")).ok())
        .and_then(|value| value.trim().parse::<u32>().ok())
    {
        if percent < hardware::MODE_KEY_MIN_BATTERY_PERCENT {
            logger.info(format!(
                "Tecla de modo ignorada: bateria em {percent}%, o firmware exige {}%",
                hardware::MODE_KEY_MIN_BATTERY_PERCENT
            ));
            return;
        }
    }

    // Re-read per press rather than caching: the lists are edited in the GUI,
    // and a mode key that needed a daemon restart to pick up a setting change
    // would feel broken.
    let config = load_config(config_path);
    let on_ac = on_ac_power().unwrap_or(true);
    let order = custom_cycle_order(&config, on_ac, &firmware.supported)
        .unwrap_or_else(|| cycle_order(&firmware.supported));
    let next = match firmware
        .current
        .and_then(|current| order.iter().position(|index| *index == current))
    {
        Some(position) => order[(position + 1) % order.len()],
        // Either the firmware booted into an index it refuses to accept back,
        // or the user picked a mode outside their own cycle in the app. Both
        // resolve the same way: step back onto the start of the cycle.
        None => order[0],
    };

    logger.info(format!(
        "Tecla de modo: perfil {:?} -> {next}",
        firmware.current
    ));
    if write_thermal_profile(next, logger) {
        remember_thermal_profile(next, logger);
    }
}

/// Puts the firmware back on the recorded profile after a resume.
///
/// Only writes when the index actually drifted: going through the helper means
/// a possible polkit prompt, and a prompt on every lid open would be worse than
/// the drift it fixes.
fn reapply_thermal_profile(logger: &mut Logger) {
    let Some(firmware) = read_firmware_profiles() else {
        return;
    };
    let Some(recorded) =
        thermal_profile::last_profile_path().and_then(|path| thermal_profile::remembered(&path))
    else {
        return;
    };
    if firmware.current == Some(recorded) {
        return;
    }
    if !firmware.supported.is_empty() && !firmware.supported.contains(&recorded) {
        logger.error(format!(
            "Perfil salvo {recorded} não é suportado por este firmware; ignorando"
        ));
        return;
    }
    logger.info(format!(
        "Retorno de suspensão: restaurando perfil de firmware {:?} -> {recorded}",
        firmware.current
    ));
    write_thermal_profile(recorded, logger);
}

/// Restores the recorded temperature ceiling, for the same reason as
/// [`reapply_thermal_profile`]: the boot service reads the record from the
/// user's home, and on systemd-homed, eCryptfs or NFS that home is not mounted
/// yet when it runs. Without this the ceiling is silently skipped for the whole
/// session, even though applying it reported the value as persisted.
///
/// Does nothing when the hardware already holds the recorded value, which is
/// the normal case on a machine whose home was mounted in time - so this costs
/// nothing but a sysfs read there.
fn reapply_temp_limit(logger: &mut Logger) {
    let Some((celsius, bound)) =
        temp_limit::last_limit_path().and_then(|path| temp_limit::remembered(&path))
    else {
        return;
    };
    if temp_limit_current_celsius() == Some(celsius) {
        return;
    }
    logger.info(format!(
        "Restaurando limite de temperatura da CPU: {celsius} °C"
    ));
    write_temp_limit(celsius, bound, logger);
}

/// Same shape as [`write_thermal_profile`]: run the helper directly when
/// already root, otherwise through pkexec.
fn write_temp_limit(celsius: u8, bound: temp_limit::Bound, logger: &mut Logger) -> bool {
    // SAFETY: geteuid has no preconditions.
    let mut command = if unsafe { libc::geteuid() } == 0 {
        Command::new(path::HELPER)
    } else {
        let mut command = Command::new("pkexec");
        command.arg(path::HELPER);
        command
    };
    let status = command
        .args([
            HelperAction::TempLimit.as_str(),
            &celsius.to_string(),
            bound.as_str(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => true,
        Ok(status) => {
            logger.error(format!(
                "Falha ao restaurar limite de temperatura ({status})"
            ));
            false
        }
        Err(error) => {
            logger.error(format!("Falha ao invocar o helper: {error}"));
            false
        }
    }
}

/// Ceiling the kernel currently holds, or `None` when there is no such control.
fn temp_limit_current_celsius() -> Option<u8> {
    let sysfs = Path::new(thermal_profile::SYSFS_ROOT);
    let device = fs::read_dir(sysfs.join(temp_limit::THERMAL_CLASS))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            fs::read_to_string(path.join("type"))
                .is_ok_and(|kind| kind.trim() == temp_limit::COOLING_DEVICE_TYPE)
        })?;
    let offset: u8 = fs::read_to_string(device.join("cur_state"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let tjmax = fs::read_dir(sysfs.join(temp_limit::HWMON_CLASS))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            fs::read_to_string(path.join("name"))
                .is_ok_and(|name| name.trim() == temp_limit::CORETEMP_NAME)
        })
        .and_then(|path| fs::read_to_string(path.join("temp1_crit")).ok())
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .and_then(|millicelsius| u8::try_from(millicelsius / 1000).ok())?;
    Some(tjmax.saturating_sub(offset))
}

fn remember_thermal_profile(index: u8, logger: &mut Logger) {
    let Some(path) = thermal_profile::last_profile_path() else {
        return;
    };
    if let Err(error) = thermal_profile::remember(&path, index) {
        logger.error(format!(
            "Não foi possível registrar o perfil {index}: {error}"
        ));
    }
}

/// Writes the index through the privileged helper. Returns whether it stuck.
///
/// The helper writes to sysfs, so it needs privilege. This daemon runs as the
/// user, so it goes through the same broker the GUI uses instead of exec'ing
/// the helper directly - doing that just fails with EACCES.
///
/// Caveat worth knowing: the shipped polkit policy is `auth_admin_keep`, so the
/// first press after the credential expires pops an auth dialog. That is poor
/// for a physical key. Making it seamless means either a polkit rule allowing
/// this one action for active local sessions, or moving the daemon to a system
/// service - both are policy calls, not something to decide here.
fn write_thermal_profile(index: u8, logger: &mut Logger) -> bool {
    // SAFETY: geteuid has no preconditions.
    let mut command = if unsafe { libc::geteuid() } == 0 {
        Command::new(path::HELPER)
    } else {
        let mut command = Command::new("pkexec");
        command.arg(path::HELPER);
        command
    };
    let status = command
        .args([HelperAction::ThermalProfile.as_str(), &index.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => true,
        Ok(status) => {
            logger.error(format!("Tecla de modo: helper falhou ({status})"));
            false
        }
        Err(error) => {
            logger.error(format!("Tecla de modo: helper não executou: {error}"));
            false
        }
    }
}

fn load_config(path: &Path) -> Config {
    fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn rotate_log(path: &Path) {
    let needs_rotation = fs::metadata(path)
        .map(|metadata| metadata.len() >= logging::MAX_BYTES)
        .unwrap_or(false);
    if !needs_rotation {
        return;
    }
    let backup = |index: u8| path.with_extension(format!("log.{index}"));
    let _ = fs::remove_file(backup(logging::BACKUP_COUNT));
    for index in (1..logging::BACKUP_COUNT).rev() {
        let _ = fs::rename(backup(index), backup(index + 1));
    }
    let _ = fs::rename(path, backup(1));
}

fn find_keyboards(devices_file: &Path) -> AppResult<Vec<PathBuf>> {
    let contents = fs::read_to_string(devices_file).map_err(|error| {
        format!(
            "predator-sense-hotkey: não foi possível ler {}: {error}",
            devices_file.display()
        )
    })?;
    Ok(parse_keyboard_devices(&contents)
        .into_iter()
        .map(|handler| PathBuf::from(path::INPUT_DEVICE_DIR).join(handler))
        .collect())
}

fn parse_keyboard_devices(contents: &str) -> Vec<String> {
    let mut handlers = Vec::new();
    for block in contents.split("\n\n") {
        if !hardware::INPUT_DEVICE_NAMES
            .iter()
            .any(|name| block.contains(name))
        {
            continue;
        }
        for line in block
            .lines()
            .filter(|line| line.starts_with("H: Handlers="))
        {
            for item in line
                .split_whitespace()
                .filter(|item| item.starts_with("event"))
            {
                if !handlers.iter().any(|existing| existing == item) {
                    handlers.push(item.to_string());
                }
            }
        }
    }
    handlers
}

/// Match the standard PredatorSense key or a verified chassis-specific
/// alternative from the laptop's internal keyboard.
fn predator_key_code_matches(
    code: u16,
    product_name: &str,
    is_internal_keyboard: impl FnOnce() -> bool,
) -> bool {
    code == hardware::PREDATOR_KEY_CODE
        || (code == hardware::PHN16_72_PREDATOR_KEY_CODE
            && predator_sense_protocol::dmi::matches_model(
                product_name,
                &["PHN16-72"],
            )
            && is_internal_keyboard())
}

fn is_internal_keyboard(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| {
            fs::read_to_string(
                Path::new("/sys/class/input")
                    .join(name)
                    .join("device/name"),
            )
            .ok()
        })
        .is_some_and(|name| {
            name.trim() == "AT Translated Set 2 keyboard"
        })
}

fn read_input_event(file: &mut File) -> std::io::Result<libc::input_event> {
    let mut event = MaybeUninit::<libc::input_event>::zeroed();
    // SAFETY: the byte slice covers the initialized allocation for input_event exactly. read_exact
    // fills every byte before assume_init is reached.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            event.as_mut_ptr().cast::<u8>(),
            size_of::<libc::input_event>(),
        )
    };
    file.read_exact(bytes)?;
    // SAFETY: read_exact initialized every byte and the kernel ABI uses this plain C struct.
    Ok(unsafe { event.assume_init() })
}

fn activate_app(logger: &mut Logger) {
    let mut bus = Command::new(command::GDBUS);
    bus.args([
        "call",
        "--session",
        "--dest",
        app::DBUS_ID,
        "--object-path",
        app::DBUS_OBJECT_PATH,
        "--method",
        app::DBUS_ACTIVATE_METHOD,
        "[]",
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    ensure_display(&mut bus);
    if let Err(error) = spawn_reaped(&mut bus) {
        logger.error(format!("Falha ao chamar gdbus: {error}"));
    }

    if !process_running(path::APPLICATION) {
        let mut application = Command::new(path::APPLICATION);
        application
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ensure_display(&mut application);
        match spawn_reaped(&mut application) {
            Ok(_) => logger.info("Aplicação iniciada"),
            Err(error) => logger.error(format!("Falha ao iniciar aplicação: {error}")),
        }
    } else {
        logger.info("Aplicação ativada");
    }
}

/// The keyboard-brightness action's parameter for `key`, as `gdbus` takes it:
/// GVariant text for an array of one variant holding the key's name.
fn keyboard_brightness_parameter(key: BacklightKey) -> String {
    format!("[<'{}'>]", key.name())
}

/// The `gdbus` arguments that run the app's keyboard-brightness action with
/// `parameter` ([`keyboard_brightness_parameter`]).
/// `ActivateAction` runs only the action: unlike `Activate` it does not raise
/// the window. The timeout bounds a call to an app that holds its name but
/// does not answer, which would otherwise keep `gdbus` waiting 25 s per press.
fn keyboard_brightness_call_args(parameter: &str) -> [&str; 13] {
    [
        "call",
        "--session",
        "--timeout",
        "2",
        "--dest",
        app::DBUS_ID,
        "--object-path",
        app::DBUS_OBJECT_PATH,
        "--method",
        app::DBUS_ACTIVATE_ACTION_METHOD,
        app::KEYBOARD_BRIGHTNESS_KEY_ACTION,
        parameter,
        "{}",
    ]
}

/// `gdbus` prints `NameHasOwner`'s reply as `(true,)` or `(false,)`.
fn name_has_owner_reply(stdout: &str) -> bool {
    stdout.trim() == "(true,)"
}

/// Whether a running app owns its bus name. Asked before the brightness call
/// because that call must never start the app: with nobody to update there is
/// nothing to do.
fn app_owns_bus_name() -> bool {
    let mut bus = Command::new(command::GDBUS);
    bus.args([
        "call",
        "--session",
        "--timeout",
        "1",
        "--dest",
        "org.freedesktop.DBus",
        "--object-path",
        "/org/freedesktop/DBus",
        "--method",
        "org.freedesktop.DBus.NameHasOwner",
        app::DBUS_ID,
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null());
    ensure_display(&mut bus);
    bus.output().is_ok_and(|output| {
        output.status.success() && name_has_owner_reply(&String::from_utf8_lossy(&output.stdout))
    })
}

/// The Fn backlight keys change the brightness inside the keyboard. Tells a
/// running app which key it was; the app reads the new level and saves it, so
/// that its next write does not put the old one back. Does nothing when the
/// app is not running: the new level then goes unsaved, and the
/// app's restore at its next start brings the saved one back.
fn notify_keyboard_brightness(logger: &mut Logger, key: BacklightKey) {
    if !app_owns_bus_name() {
        logger.debug("Brilho do teclado mudou pelas teclas Fn; aplicação não está rodando");
        return;
    }
    let parameter = keyboard_brightness_parameter(key);
    let mut bus = Command::new(command::GDBUS);
    bus.args(keyboard_brightness_call_args(&parameter))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ensure_display(&mut bus);
    match spawn_reaped(&mut bus) {
        Ok(_) => logger.debug("Brilho do teclado mudou pelas teclas Fn; aplicação avisada"),
        Err(error) => logger.error(format!("Falha ao chamar gdbus: {error}")),
    }
}

/// What a child needs to reach the graphical session.
const SESSION_VARIABLES: [&str; 5] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
];

/// The service can start before the desktop has exported its environment (seen
/// on KDE Wayland), and a running process never receives it later. The user
/// manager does, so it is asked at the moment of the launch.
fn ensure_display(command: &mut Command) {
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    apply_display_environment(command, has_display, user_manager_environment);
}

fn user_manager_environment() -> Option<String> {
    let output = Command::new(command::SYSTEMCTL)
        .args(["--user", "show-environment"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn apply_display_environment(
    command: &mut Command,
    has_display: bool,
    environment: impl FnOnce() -> Option<String>,
) {
    if has_display {
        return;
    }
    let mut found_display = false;
    for line in environment().unwrap_or_default().lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let value = unquote_environment_value(value);
        if !SESSION_VARIABLES.contains(&name) || value.is_empty() {
            continue;
        }
        found_display |= name == "DISPLAY" || name == "WAYLAND_DISPLAY";
        command.env(name, value);
    }
    if !found_display {
        command.env("DISPLAY", app::DEFAULT_DISPLAY);
    }
}

/// `show-environment` prints a value with special characters as `$'...'`.
fn unquote_environment_value(value: &str) -> String {
    let Some(quoted) = value
        .strip_prefix("$'")
        .and_then(|rest| rest.strip_suffix('\''))
    else {
        return value.to_string();
    };
    let mut plain = String::with_capacity(quoted.len());
    let mut characters = quoted.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            plain.extend(characters.next());
        } else {
            plain.push(character);
        }
    }
    plain
}

#[cfg(test)]
mod display_environment_tests {
    use super::*;

    fn forwarded(has_display: bool, environment: Option<&str>) -> Vec<(String, String)> {
        let mut command = Command::new("true");
        apply_display_environment(&mut command, has_display, || {
            environment.map(str::to_string)
        });
        command
            .get_envs()
            .filter_map(|(name, value)| {
                Some((
                    name.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect()
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    #[test]
    fn a_daemon_with_a_display_changes_nothing() {
        let mut command = Command::new("true");
        apply_display_environment(&mut command, true, || panic!("must not ask systemd"));
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn the_session_variables_of_the_user_manager_are_forwarded() {
        let environment = "HOME=/home/u\nWAYLAND_DISPLAY=wayland-0\nXAUTHORITY=$'/run/a b'\n\
                           XDG_CURRENT_DESKTOP=KDE\nXDG_SESSION_TYPE=wayland\n";
        assert_eq!(
            forwarded(false, Some(environment)),
            vec![
                pair("WAYLAND_DISPLAY", "wayland-0"),
                pair("XAUTHORITY", "/run/a b"),
                pair("XDG_CURRENT_DESKTOP", "KDE"),
                pair("XDG_SESSION_TYPE", "wayland"),
            ]
        );
    }

    #[test]
    fn the_default_display_is_only_the_last_resort() {
        let fallback = vec![pair("DISPLAY", app::DEFAULT_DISPLAY)];
        assert_eq!(forwarded(false, None), fallback);
        assert_eq!(forwarded(false, Some("DISPLAY=\nHOME=/home/u\n")), fallback);
        assert_eq!(
            forwarded(false, Some("DISPLAY=:1\n")),
            vec![pair("DISPLAY", ":1")]
        );
    }
}

fn find_enek5130() -> Option<PathBuf> {
    let entries = fs::read_dir(path::HIDRAW_CLASS).ok()?;
    for entry in entries.flatten() {
        let Ok(uevent) = fs::read_to_string(entry.path().join("device/uevent")) else {
            continue;
        };
        if uevent_matches_enek5130(&uevent) {
            return Some(PathBuf::from(path::DEVICE_DIR).join(entry.file_name()));
        }
    }
    None
}

fn uevent_matches_enek5130(uevent: &str) -> bool {
    uevent.lines().any(|line| {
        (line.starts_with("HID_NAME=") && line.contains(hardware::HID_NAME_MATCH))
            || line
                .strip_prefix("HID_ID=")
                .and_then(|id| {
                    let mut fields = id.split(':');
                    Some((fields.next()?, fields.next()?, fields.next()?))
                })
                .map(|(_, vendor, product)| {
                    vendor.eq_ignore_ascii_case(hardware::HID_VENDOR)
                        && product.eq_ignore_ascii_case(hardware::HID_PRODUCT)
                })
                .unwrap_or(false)
    })
}

fn hid_feature_ioctl(operation: libc::c_ulong, length: usize) -> libc::c_ulong {
    hardware::HID_IOCTL_READ_WRITE
        | ((length as libc::c_ulong) << hardware::HID_IOCTL_LENGTH_SHIFT)
        | hardware::HID_IOCTL_TYPE
        | operation
}

fn get_feature<const N: usize>(file: &File, report_id: u8) -> AppResult<Vec<u8>> {
    let mut report = [0u8; N];
    report[0] = report_id;
    // SAFETY: the ioctl request encodes N and `report` is a writable N-byte buffer
    // that remains valid for the duration of the call.
    let received = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            hid_feature_ioctl(hardware::HID_IOCTL_GET_FEATURE, N),
            report.as_mut_ptr(),
        )
    };
    if received <= 0 || received as usize > N {
        let detail = if received < 0 {
            std::io::Error::last_os_error().to_string()
        } else {
            format!("comprimento inválido {received}")
        };
        return Err(format!(
            "leitura do relatório HID 0x{report_id:02x} falhou: {detail}"
        ));
    }
    Ok(report[..received as usize].to_vec())
}

fn set_feature(file: &File, report: &mut [u8]) -> AppResult {
    // SAFETY: the ioctl request encodes the slice length and `report` remains a
    // valid mutable buffer while the kernel consumes the feature report.
    let written = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            hid_feature_ioctl(hardware::HID_IOCTL_SET_FEATURE, report.len()),
            report.as_mut_ptr(),
        )
    };
    if written == report.len() as libc::c_int {
        Ok(())
    } else {
        let detail = if written < 0 {
            std::io::Error::last_os_error().to_string()
        } else {
            format!("comprimento inválido {written}")
        };
        Err(format!(
            "escrita do relatório HID 0x{:02x} falhou: {detail}",
            report.first().copied().unwrap_or_default()
        ))
    }
}

fn parse_targets(report: &[u8]) -> AppResult<Vec<u8>> {
    if report.len() < 2 || report[0] != hardware::HID_REPORT_TARGET_LIST {
        return Err("relatório A1 de alvos HID inválido".into());
    }
    let count = report[1] as usize;
    if count > report.len() - 2 {
        return Err(format!(
            "relatório A1 anuncia {count} alvos, mas contém somente {}",
            report.len() - 2
        ));
    }
    Ok(report[2..2 + count].to_vec())
}

fn read_targets(file: &File) -> AppResult<Vec<u8>> {
    parse_targets(&get_feature::<{ hardware::HID_TARGET_LIST_REPORT_LEN }>(
        file,
        hardware::HID_REPORT_TARGET_LIST,
    )?)
}

fn parse_target_capabilities(target: u8, report: &[u8]) -> AppResult<TargetCapabilities> {
    if report.len() < hardware::HID_TARGET_CAPABILITIES_MIN_LEN
        || report[0] != hardware::HID_REPORT_TARGET_CAPABILITIES
        || report[1] != target
    {
        return Err(format!("relatório A3 inválido para o alvo 0x{target:02x}"));
    }
    // byte[3] and byte[4] are two separate vendor usages per the ENEK5130
    // report descriptor (0x32 and 0x35), not two readings of the same field.
    // byte[4] is the real per-target zone count (confirmed against AN16S-61
    // hardware, issue #31): it matches the physical LED count on all three
    // targets, while byte[3] is a fixed per-target-class constant. This
    // mirrors the GUI's `hid_rgb.rs::parse_target_capabilities`, which reads
    // the same field.
    let zone_count = report[4];
    if !(1..=hardware::HID_TARGET_MAX_ZONES).contains(&zone_count) {
        return Err(format!(
            "quantidade de zonas inválida {zone_count} para o alvo 0x{target:02x}"
        ));
    }
    let mut mode_bytes = [0u8; 4];
    let available = report.len().saturating_sub(5).min(mode_bytes.len());
    mode_bytes[..available].copy_from_slice(&report[5..5 + available]);
    let zone_mask = if zone_count == hardware::HID_TARGET_MAX_ZONES {
        u16::MAX
    } else {
        (1u16 << zone_count) - 1
    };
    Ok(TargetCapabilities {
        zone_mask,
        mode_mask: u32::from_le_bytes(mode_bytes),
    })
}

fn target_capabilities(file: &File, target: u8) -> AppResult<TargetCapabilities> {
    let mut select = [hardware::HID_REPORT_TARGET_SELECT, target];
    set_feature(file, &mut select)?;
    let report = get_feature::<{ hardware::HID_TARGET_CAPABILITIES_REPORT_LEN }>(
        file,
        hardware::HID_REPORT_TARGET_CAPABILITIES,
    )?;
    parse_target_capabilities(target, &report)
}

fn keyboard_packets(config: &Config) -> Vec<[u8; hardware::HID_FEATURE_REPORT_LEN]> {
    let brightness = config
        .rgb_brightness
        .clamp(hardware::RGB_MIN_BRIGHTNESS, hardware::RGB_MAX_BRIGHTNESS)
        as u8;
    config
        .rgb_static_zones
        .iter()
        .filter_map(|zone| {
            let index = zone
                .zone
                .checked_sub(1)
                .filter(|index| (0..hardware::RGB_ZONE_COUNT as i64).contains(index))?;
            Some(
                LightingCommand {
                    target: hardware::HID_TARGET_KEYBOARD,
                    mode: hardware::HID_MODE_STATIC,
                    brightness,
                    speed: 0,
                    // The deployed keyboard static ABI uses a zero flag.
                    flag: hardware::HID_FEATURE_RESERVED,
                    red: zone
                        .red
                        .clamp(hardware::RGB_MIN_CHANNEL, hardware::RGB_MAX_CHANNEL)
                        as u8,
                    green: zone
                        .green
                        .clamp(hardware::RGB_MIN_CHANNEL, hardware::RGB_MAX_CHANNEL)
                        as u8,
                    blue: zone
                        .blue
                        .clamp(hardware::RGB_MIN_CHANNEL, hardware::RGB_MAX_CHANNEL)
                        as u8,
                    zones: hardware::RGB_ZONE_MASKS[index as usize] as u16,
                }
                .into_bytes(),
            )
        })
        .collect()
}

/// Builds the single feature report to restore a native Dynamic effect
/// (Breath/Neon) on the keyboard target. Mirrors `cover_logo_packet` below,
/// but there's no "off" branch here - keyboard Off is a momentary action in
/// the GUI, not a persisted steady state like it is for the cover logo.
/// Any mode this daemon doesn't recognize as HID-native (Static handled
/// separately via `keyboard_packets`, everything else is preview-only on
/// this hardware per issue #12) deserializes to `SavedRgbMode::Unsupported`
/// and returns `None` here - same "nothing real to restore" outcome as the
/// GUI's own `mode_is_hid_native` gate, so the keyboard is left untouched
/// rather than guessing.
fn keyboard_dynamic_packet(
    saved: &SavedLightingConfig,
    capabilities: TargetCapabilities,
    protocol: KeyboardProtocol,
) -> Option<[u8; hardware::HID_FEATURE_REPORT_LEN]> {
    // Wave/Shifting/Zoom wire codes are the ENE K5130 controller's own, not a
    // model quirk (issue #31): the A3 bitmap check below decides whether this
    // unit has them. Only the Breath/Neon flag byte stays per-model.
    let mode = match saved.mode {
        SavedRgbMode::Breath => hardware::HID_MODE_BREATH,
        SavedRgbMode::Neon => hardware::HID_MODE_NEON,
        SavedRgbMode::Wave => hardware::ENEK5130_MODE_WAVE,
        SavedRgbMode::Shifting => hardware::ENEK5130_MODE_METEOR,
        SavedRgbMode::Zoom => hardware::ENEK5130_MODE_ZOOM,
        _ => return None,
    };
    if !capabilities.supports(mode) {
        return None;
    }
    Some(
        LightingCommand {
            target: hardware::HID_TARGET_KEYBOARD,
            mode,
            brightness: saved.brightness.min(hardware::RGB_MAX_BRIGHTNESS as u8),
            speed: saved.speed.min(hardware::RGB_MAX_SPEED),
            flag: match saved.mode {
                SavedRgbMode::Wave => saved.direction.wire_value(),
                SavedRgbMode::Shifting | SavedRgbMode::Zoom => {
                    hardware::ENEK5130_KEYBOARD_NEUTRAL_DIRECTION
                }
                _ => match protocol {
                    KeyboardProtocol::Generic => hardware::HID_GENERIC_KEYBOARD_EFFECT_FLAG,
                    KeyboardProtocol::Phn16s71 => {
                        hardware::ENEK5130_KEYBOARD_NEUTRAL_DIRECTION
                    }
                },
            },
            red: saved.red,
            green: saved.green,
            blue: saved.blue,
            zones: capabilities.zone_mask,
        }
        .into_bytes(),
    )
}

fn cover_logo_packet(
    saved: &CoverLogoConfig,
    capabilities: TargetCapabilities,
) -> Option<[u8; hardware::HID_FEATURE_REPORT_LEN]> {
    let (mode, brightness, speed, flag, color) = if saved.enabled {
        let mode = match saved.config.mode {
            SavedRgbMode::Static => hardware::HID_MODE_STATIC,
            SavedRgbMode::Breath => hardware::HID_MODE_BREATH,
            SavedRgbMode::Neon => hardware::HID_MODE_NEON,
            SavedRgbMode::Wave
            | SavedRgbMode::Shifting
            | SavedRgbMode::Zoom
            | SavedRgbMode::Unsupported => return None,
        };
        if !capabilities.supports(mode) {
            return None;
        }
        let speed = if mode == hardware::HID_MODE_STATIC {
            0
        } else {
            saved.config.speed.min(hardware::RGB_MAX_SPEED)
        };
        let flag = if mode == hardware::HID_MODE_STATIC {
            hardware::HID_COVER_LOGO_STATIC_FLAG
        } else {
            hardware::HID_COVER_LOGO_EFFECT_FLAG
        };
        (
            mode,
            saved
                .config
                .brightness
                .min(hardware::RGB_MAX_BRIGHTNESS as u8),
            speed,
            flag,
            (saved.config.red, saved.config.green, saved.config.blue),
        )
    } else {
        if !capabilities.supports(hardware::HID_MODE_STATIC) {
            return None;
        }
        (
            hardware::HID_MODE_STATIC,
            0,
            0,
            hardware::HID_COVER_LOGO_STATIC_FLAG,
            (0, 0, 0),
        )
    };
    Some(
        LightingCommand {
            target: hardware::HID_TARGET_COVER_LOGO,
            mode,
            brightness,
            speed,
            flag,
            red: color.0,
            green: color.1,
            blue: color.2,
            zones: capabilities.zone_mask,
        }
        .into_bytes(),
    )
}

/// What a single [`reapply_lighting`] attempt achieved.
///
/// Split out from the old `bool` so the daemon can tell "this chassis has no
/// ENE controller at all" apart from "the controller is there but did not
/// answer yet". The first is permanent and worth one calm line; the second is
/// the transient the retries exist for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LightingRestore {
    /// Everything the config asked for was written (or there was nothing).
    Done,
    /// No ENEK5130 on this machine. Every Chicony-keyboard chassis (PH16-71
    /// and the Helios 300 generation) and every 2024+ Sunrex/Darfon board
    /// lands here - retrying cannot conjure a controller that is not fitted.
    NoController,
    /// Controller present, but target discovery came back empty and the
    /// config wants a cover logo - worth another attempt.
    Incomplete,
}

fn reapply_lighting(config_path: &Path) -> AppResult<LightingRestore> {
    let config = match fs::read(config_path) {
        Ok(data) => serde_json::from_slice::<Config>(&data)
            .map_err(|error| format!("configuração de iluminação inválida: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LightingRestore::Done)
        }
        Err(error) => {
            return Err(format!(
                "não foi possível ler {}: {error}",
                config_path.display()
            ))
        }
    };
    let has_dynamic_keyboard = !config.rgb_is_static && config.rgb_dynamic_last.is_some();
    let restore_ene_logo = config.cover_logo.is_some()
        && !Path::new(thermal_profile::SYSFS_ROOT)
            .join(cover_logo::SYSFS_ATTR)
            .is_file();

    if config.rgb_static_zones.is_empty() && !restore_ene_logo && !has_dynamic_keyboard {
        return Ok(LightingRestore::Done);
    }
    let Some(device) = find_enek5130() else {
        return Ok(LightingRestore::NoController);
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&device)
        .map_err(|error| format!("não foi possível abrir {}: {error}", device.display()))?;
    let keyboard_protocol = fs::read_to_string(path::PRODUCT_NAME)
        .map(|name| keyboard_protocol_for_product(name.trim()))
        .unwrap_or(KeyboardProtocol::Generic);
    let (targets, discovery_failed) = match read_targets(&file) {
        Ok(targets) if !targets.is_empty() => (targets, false),
        Ok(_) | Err(_) => (vec![hardware::HID_TARGET_KEYBOARD], true),
    };

    if targets.contains(&hardware::HID_TARGET_KEYBOARD) {
        if config.rgb_is_static {
            for mut packet in keyboard_packets(&config) {
                set_feature(&file, &mut packet)?;
            }
        } else if let Some(saved) = &config.rgb_dynamic_last {
            let capabilities = target_capabilities(&file, hardware::HID_TARGET_KEYBOARD)?;
            if let Some(mut packet) =
                keyboard_dynamic_packet(saved, capabilities, keyboard_protocol)
            {
                set_feature(&file, &mut packet)?;
            }
        }
    }
    if restore_ene_logo && targets.contains(&hardware::HID_TARGET_COVER_LOGO) {
        if let Some(saved) = &config.cover_logo {
            let capabilities = target_capabilities(&file, hardware::HID_TARGET_COVER_LOGO)?;
            if let Some(mut packet) = cover_logo_packet(saved, capabilities) {
                set_feature(&file, &mut packet)?;
            }
        }
    }
    if discovery_failed && restore_ene_logo {
        Ok(LightingRestore::Incomplete)
    } else {
        Ok(LightingRestore::Done)
    }
}

fn restore_lighting_with_retries(config_path: &Path, logger: &mut Logger) -> bool {
    let mut last_error = None;
    for delay in timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS {
        if delay != 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        match reapply_lighting(config_path) {
            Ok(LightingRestore::Done) => return true,
            // Not a failure: this chassis simply has no ENE controller, so
            // this path has nothing to drive. Retrying would sleep through
            // every delay and then log an error on every boot and every
            // resume, on every Chicony and Sunrex/Darfon machine.
            Ok(LightingRestore::NoController) => {
                logger.info(
                    "Sem controlador ENEK5130 nesta máquina; \
                     restauração da iluminação por HID não se aplica",
                );
                return false;
            }
            Ok(LightingRestore::Incomplete) => {
                last_error = Some("descoberta de alvos indisponível".into())
            }
            Err(error) => last_error = Some(error),
        }
    }
    logger.error(format!(
        "Restauração da iluminação falhou após {} tentativas: {}",
        timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS.len(),
        last_error.unwrap_or_else(|| "erro desconhecido".into())
    ));
    false
}

/// The static WMI logo state recorded by the GUI after successful application.
fn wmi_logo_to_replay(config: &Config) -> Option<cover_logo::State> {
    let saved = config.cover_logo.as_ref()?;

    if saved.config.mode != SavedRgbMode::Static {
        return None;
    }

    let enabled = saved.enabled && saved.config.brightness > 0;

    Some(cover_logo::State {
        rgb: [
            saved.config.red,
            saved.config.green,
            saved.config.blue,
        ],
        brightness: if enabled {
            saved.config.brightness.min(100)
        } else {
            0
        },
        enabled,
    })
}

/// Restore only when the hardware differs, then verify the resulting state.
/// The writer is supplied separately so this can be tested without hardware.
fn restore_wmi_logo_at(
    sysfs: &Path,
    wanted: cover_logo::State,
    write: impl FnOnce(&str) -> AppResult,
) -> AppResult<bool> {
    if !sysfs.join(cover_logo::SYSFS_ATTR).is_file() {
        return Ok(false);
    }

    if cover_logo::State::read(sysfs) == Some(wanted) {
        return Ok(false);
    }

    write(&wanted.wire_value())?;

    if cover_logo::State::read(sysfs) != Some(wanted) {
        return Err("WMI cover logo restoration: firmware readback mismatch".into());
    }

    Ok(true)
}

/// Restore the dedicated WMI cover logo at login and after suspend.
/// An open GUI restores the active lighting setup itself.
fn reapply_wmi_cover_logo(config_path: &Path, logger: &mut Logger) {
    let sysfs = Path::new(thermal_profile::SYSFS_ROOT);

    if !sysfs.join(cover_logo::SYSFS_ATTR).is_file()
        || process_running(path::APPLICATION)
    {
        return;
    }

    let Some(wanted) = wmi_logo_to_replay(&load_config(config_path)) else {
        return;
    };

    let result = restore_wmi_logo_at(sysfs, wanted, |value| {
        // SAFETY: geteuid has no preconditions.
        let mut command = if unsafe { libc::geteuid() } == 0 {
            Command::new(path::HELPER)
        } else {
            let mut command = Command::new("pkexec");
            command.arg(path::HELPER);
            command
        };

        let status = command
            .args([HelperAction::CoverLogo.as_str(), value])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| {
                format!("WMI cover logo: helper não executou: {error}")
            })?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("WMI cover logo: helper falhou ({status})"))
        }
    });

    match result {
        Ok(true) => logger.info(format!(
            "WMI cover logo restaurado: {}",
            wanted.wire_value()
        )),
        Ok(false) => {}
        Err(error) => logger.error(error),
    }
}

/// The per-key frame that puts back what the GUI's record says the PT14-51
/// keyboard shows, or `None` when there is nothing this can replay: no
/// record, or an animated effect (only a solid colour and off are known to
/// work through this frame). Off and brightness 0 are the dark frame, as the
/// GUI sends them (`lighting_model::magic_keyboard_command`).
fn sunrex_frame_to_replay(config: &Config) -> Option<sunrex::DirectFrame> {
    let saved = config.magic_rgb_keyboard.as_ref()?;
    match saved.effect.as_str() {
        "Off" => Some(sunrex::direct_frame((0, 0, 0), 0)),
        "Static" if saved.brightness == 0 => Some(sunrex::direct_frame((0, 0, 0), 0)),
        "Static" => Some(sunrex::direct_frame(
            (saved.red, saved.green, saved.blue),
            saved.brightness,
        )),
        _ => None,
    }
}

/// The vendor-collection hidraw node (usage page `0xFF02`) of a `05AF:766A`-`766E`
/// keyboard, the one node of its four that takes the frame. `None` on every
/// other machine.
fn find_sunrex_direct_keyboard() -> Option<PathBuf> {
    let mut nodes: Vec<_> = fs::read_dir("/sys/class/hidraw")
        .ok()?
        .flatten()
        .filter(|entry| {
            let device = entry.path().join("device");
            let direct = fs::read_to_string(device.join("uevent"))
                .ok()
                .and_then(|uevent| sunrex::parse_hid_id(&uevent))
                .is_some_and(|(vendor, product)| sunrex::is_direct_keyboard(vendor, product));
            direct
                && fs::read(device.join("report_descriptor"))
                    .ok()
                    .and_then(|descriptor| sunrex::descriptor_usage_page(&descriptor))
                    == Some(sunrex::VENDOR_USAGE_PAGE)
        })
        .map(|entry| PathBuf::from("/dev").join(entry.file_name()))
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

fn send_sunrex_frame(node: &Path, frame: &sunrex::DirectFrame) -> AppResult {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|error| format!("não foi possível abrir {}: {error}", node.display()))?;
    let mut writer = &file;
    sunrex::send(
        frame,
        |report| {
            writer
                .write_all(report)
                .map_err(|error| format!("escrita em {} falhou: {error}", node.display()))
        },
        |report| set_feature(&file, report),
        std::thread::sleep,
    )
}

/// Puts back the PT14-51 keyboard's colour at login and on resume, from the
/// GUI's record: that keyboard does not keep it across a power-off (issue
/// #76). Nothing happens on any other machine, or without a record this can
/// replay. A failed write is retried like the ENE restore.
fn reapply_sunrex_keyboard(config_path: &Path, logger: &mut Logger) {
    let Some(frame) = sunrex_frame_to_replay(&load_config(config_path)) else {
        return;
    };
    let Some(node) = find_sunrex_direct_keyboard() else {
        logger.debug("Teclado Sunrex 766A-766E não encontrado; nada a restaurar");
        return;
    };
    let mut last_error = None;
    for delay in timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS {
        if delay != 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        match send_sunrex_frame(&node, &frame) {
            Ok(()) => {
                logger.info(format!("Cor do teclado restaurada via {}", node.display()));
                return;
            }
            Err(error) => last_error = Some(error),
        }
    }
    logger.error(format!(
        "Restauração da cor do teclado falhou após {} tentativas: {}",
        timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS.len(),
        last_error.unwrap_or_else(|| "erro desconhecido".into())
    ));
}

/// Unlike the 766x keyboards (only Static and Off are replayed), this replays
/// whatever effect the GUI saved, animations included: the keyboard falls back
/// to its firmware Wave on power-off and resume, so putting the saved effect
/// back is the point (kept as the PR author wrote it).
/// The feature-report sequence that puts back what the GUI's record says the
/// PH18-73 (`05AF:867B`) keyboard shows, or `None` without a record or with an
/// unrecognised effect name.
fn ph18_73_reports_to_replay(config: &Config) -> Option<Vec<[u8; sunrex::FEATURE_REPORT_LEN]>> {
    let saved = config.magic_rgb_keyboard.as_ref()?;
    let code = sunrex::effect_wire_code(&saved.effect)?;
    Some(sunrex::ph18_73_effect_reports(
        code,
        saved.brightness,
        saved.speed,
        saved.reverse,
        (saved.red, saved.green, saved.blue),
    ))
}

/// The vendor-collection hidraw node (usage page `0xFF02`) of a `05AF:867B`
/// keyboard. `None` on every other machine.
fn find_sunrex_ph18_73_keyboard() -> Option<PathBuf> {
    let mut nodes: Vec<_> = fs::read_dir("/sys/class/hidraw")
        .ok()?
        .flatten()
        .filter(|entry| {
            let device = entry.path().join("device");
            let ph18_73 = fs::read_to_string(device.join("uevent"))
                .ok()
                .and_then(|uevent| sunrex::parse_hid_id(&uevent))
                .is_some_and(|(vendor, product)| sunrex::is_ph18_73_keyboard(vendor, product));
            ph18_73
                && fs::read(device.join("report_descriptor"))
                    .ok()
                    .and_then(|descriptor| sunrex::descriptor_usage_page(&descriptor))
                    == Some(sunrex::VENDOR_USAGE_PAGE)
        })
        .map(|entry| PathBuf::from("/dev").join(entry.file_name()))
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

fn send_ph18_73_reports(node: &Path, reports: &[[u8; sunrex::FEATURE_REPORT_LEN]]) -> AppResult {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .map_err(|error| format!("não foi possível abrir {}: {error}", node.display()))?;
    for (index, content) in reports.iter().enumerate() {
        if index != 0 {
            std::thread::sleep(sunrex::REPORT_GAP);
        }
        let mut report = content.to_vec();
        set_feature(&file, &mut report)?;
    }
    Ok(())
}

/// Puts back the PH18-73 (`05AF:867B`) keyboard's lighting at login and on
/// resume, from the GUI's record: that keyboard resets to its firmware Wave
/// animation on power-off and suspend/resume (issue #106). Nothing happens on
/// any other machine, or without a record.
fn reapply_ph18_73_keyboard(config_path: &Path, logger: &mut Logger) {
    // The USB id alone is not enough: DMI must say PH18-73 too, and an
    // unreadable DMI closes the gate.
    if !predator_sense_protocol::dmi::product_matches(
        predator_sense_protocol::dmi::PH18_73_KEYBOARD_MODELS,
    ) {
        return;
    }
    let Some(reports) = ph18_73_reports_to_replay(&load_config(config_path)) else {
        return;
    };
    let Some(node) = find_sunrex_ph18_73_keyboard() else {
        logger.debug("Teclado Sunrex 867B não encontrado; nada a restaurar");
        return;
    };
    let mut last_error = None;
    for delay in timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS {
        if delay != 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        match send_ph18_73_reports(&node, &reports) {
            Ok(()) => {
                logger.info(format!(
                    "Iluminação do teclado PH18-73 restaurada via {}",
                    node.display()
                ));
                return;
            }
            Err(error) => last_error = Some(error),
        }
    }
    logger.error(format!(
        "Restauração da iluminação do teclado PH18-73 falhou após {} tentativas: {}",
        timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS.len(),
        last_error.unwrap_or_else(|| "erro desconhecido".into())
    ));
}

/// The vendor-collection hidraw node (usage page `0xFF01`) of one Darfon strip
/// chip. Like the Sunrex keyboard, these devices expose several interfaces
/// and only the vendor collection takes a feature report: measured on a
/// PH18-73 on 2026-12-04, the strip's interface 0 answers `HIDIOCSFEATURE`
/// with the report length while its interface 1 - the one sysfs lists first -
/// answers `EINVAL` for the same bytes. `None` on a chassis without that chip.
fn find_darfon_chip(chip: darfon::StripChip) -> Option<PathBuf> {
    let mut nodes: Vec<_> = fs::read_dir("/sys/class/hidraw")
        .ok()?
        .flatten()
        .filter(|entry| {
            let device = entry.path().join("device");
            let is_strip = fs::read_to_string(device.join("uevent"))
                .ok()
                .and_then(|uevent| sunrex::parse_hid_id(&uevent))
                .is_some_and(|(vendor, product)| {
                    vendor == darfon::VENDOR && chip.products().contains(&product)
                });
            is_strip
                && fs::read(device.join("report_descriptor"))
                    .ok()
                    .and_then(|descriptor| sunrex::descriptor_usage_page(&descriptor))
                    == Some(darfon::VENDOR_USAGE_PAGE)
        })
        .map(|entry| PathBuf::from("/dev").join(entry.file_name()))
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

/// Which bar a saved `strip_select` number addresses. The GUI and the replay
/// must agree: a user who chose "rear" and woke the machine to find both bars
/// lit has been told the choice works.
fn saved_strip_light(select: u8) -> darfon::StripLight {
    match select {
        darfon::STRIP_SELECT_FRONT => darfon::StripLight::FrontStrip,
        darfon::STRIP_SELECT_REAR => darfon::StripLight::RearBar,
        _ => darfon::StripLight::All,
    }
}

#[cfg(test)]
mod strip_light_tests {
    use super::*;

    #[test]
    fn the_replayed_bar_is_the_one_the_page_saved() {
        // The numbers are `hardware::light_bar`'s: 0 both, 1 front, 2 rear.
        assert_eq!(saved_strip_light(0), darfon::StripLight::All);
        assert_eq!(saved_strip_light(1), darfon::StripLight::FrontStrip);
        assert_eq!(saved_strip_light(2), darfon::StripLight::RearBar);
        assert_eq!(
            saved_strip_light(9),
            darfon::StripLight::All,
            "a number from a newer build addresses both, as every older config did"
        );
    }
}

/// One strip setting on the wire: the reports of [`darfon::strip_command`],
/// each behind the report ID the kernel wants, spaced as the keyboard's
/// sequences are, and each group sent to the node of the chip it belongs to.
/// Cost per replay on a PH18-73, which has both chips: eight 9-byte feature
/// reports and seven 15 ms gaps for one [`darfon::StripLight::All`] setting, so
/// about 0.11 s; a chassis with a single chip pays half of that.
///
/// The nodes are named on success so the log says which bars came back, and a
/// chip with no node is skipped rather than fatal: the replay has to work on a
/// chassis that carries only one of the two.
fn send_strip_frames(
    light: darfon::StripLight,
    effect: darfon::StripEffect,
    brightness: u8,
    color: (u8, u8, u8),
) -> AppResult<Vec<PathBuf>> {
    let writes = darfon::strip_command(light, effect, brightness, color);
    let mut written = Vec::new();
    let mut last_error = None;
    for write in writes {
        let Some(node) = find_darfon_chip(write.chip) else {
            last_error = Some(format!("nenhum chip Darfon {:?} neste computador", write.chip));
            continue;
        };
        let file = match OpenOptions::new().read(true).write(true).open(&node) {
            Ok(file) => file,
            Err(error) => {
                last_error = Some(format!("não foi possível abrir {}: {error}", node.display()));
                continue;
            }
        };
        let mut failed = false;
        for (index, content) in write.frames.iter().enumerate() {
            let mut report = vec![0u8; darfon::WIRE_LEN];
            report[1..].copy_from_slice(content);
            if let Err(error) = set_feature(&file, &mut report) {
                last_error = Some(format!("escrita em {} falhou: {error}", node.display()));
                failed = true;
                break;
            }
            if index + 1 < write.frames.len() {
                std::thread::sleep(sunrex::REPORT_GAP);
            }
        }
        if !failed {
            written.push(node);
        }
    }
    if written.is_empty() {
        return Err(last_error.unwrap_or_else(|| "nenhum nó de faixa encontrado".into()));
    }
    Ok(written)
}

/// The saved cover logo as the reports of its class, or `None` without a
/// record this can spell.
fn logo_frames_to_replay(config: &Config) -> Option<Vec<[u8; darfon::FEATURE_LEN]>> {
    let saved = config.magic_rgb_logo.as_ref()?;
    match saved.effect.as_deref() {
        Some(effect) if saved.brightness > 0 => Some(darfon::logo_command(
            darfon::logo_mode_named(effect)?,
            saved.brightness,
            (saved.red, saved.green, saved.blue),
        )),
        _ => Some(darfon::logo_command(darfon::LOGO_MODE_OFF, 0, (0, 0, 0))),
    }
}

/// Writes the logo again where the bar's replay reached its lamps.
fn reapply_darfon_logo(config: &Config, light: darfon::StripLight, logger: &mut Logger) {
    if !light.touches_logo() {
        return;
    }
    let (Some(frames), Some(node)) = (
        logo_frames_to_replay(config),
        find_darfon_chip(darfon::StripChip::Logo),
    ) else {
        return;
    };
    let written = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node)
        .map_err(|error| error.to_string())
        .and_then(|file| {
            for content in &frames {
                std::thread::sleep(sunrex::REPORT_GAP);
                let mut report = vec![0u8; darfon::WIRE_LEN];
                report[1..].copy_from_slice(content);
                set_feature(&file, &mut report).map_err(|error| error.to_string())?;
            }
            Ok(())
        });
    if let Err(error) = written {
        logger.error(format!("Restauração do logo falhou em {}: {error}", node.display()));
    }
}

/// Puts the saved look back on the USB strip at login and on resume, from the
/// GUI's record. This is the light that keeps cycling from boot until an
/// effect frame stops it - a colour write cannot do it - so a chassis whose
/// user switched the strip off would otherwise start animating again on every
/// boot (issue #106). Nothing happens where there is no strip or no record,
/// and a failed write is retried like the other restores.
fn reapply_darfon_strip(config_path: &Path, logger: &mut Logger) {
    // Other chassis carry the same Darfon chips as a cover logo only.
    if !predator_sense_protocol::dmi::product_matches(
        predator_sense_protocol::dmi::DARFON_STRIP_MODELS,
    ) {
        return;
    }
    let config = load_config(config_path);
    let Some(saved) = config.light_bar.as_ref() else {
        return;
    };
    let Some(effect) = darfon::effect_named(&saved.mode).map(darfon::StripEffect::shown) else {
        logger.debug(format!(
            "Faixa USB: o modo {} não tem gravação na faixa; nada a restaurar",
            saved.mode
        ));
        return;
    };
    let strip_chip = darfon::StripChip::Strip;
    let logo_chip = darfon::StripChip::Logo;
    if find_darfon_chip(strip_chip).is_none() && find_darfon_chip(logo_chip).is_none() {
        logger.debug("Faixa USB (Darfon série a2xx/a0xx) não encontrada; nada a restaurar");
        return;
    }
    let color = (saved.red, saved.green, saved.blue);
    let light = saved_strip_light(saved.strip_select);
    let mut last_error = None;
    for delay in timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS {
        if delay != 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        match send_strip_frames(light, effect, saved.brightness, color) {
            Ok(nodes) => {
                logger.info(format!(
                    "Faixa restaurada ({}) via {}",
                    effect.vendor_name(),
                    nodes
                        .iter()
                        .map(|node| node.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                reapply_darfon_logo(&config, light, logger);
                return;
            }
            Err(error) => last_error = Some(error),
        }
    }
    logger.error(format!(
        "Restauração da faixa falhou após {} tentativas: {}",
        timing::LIGHTING_RESTORE_RETRY_DELAYS_SECS.len(),
        last_error.unwrap_or_else(|| "erro desconhecido".into())
    ));
}

fn suspend_offset() -> f64 {
    clock_seconds(libc::CLOCK_BOOTTIME)
        .zip(clock_seconds(libc::CLOCK_MONOTONIC))
        .map(|(boottime, monotonic)| boottime - monotonic)
        .unwrap_or_default()
}

fn clock_seconds(clock: libc::clockid_t) -> Option<f64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `value` is a valid writable timespec and the supplied clock IDs
    // are Linux constants selected by `suspend_offset`.
    (unsafe { libc::clock_gettime(clock, &mut value) } == 0)
        .then_some(value.tv_sec as f64 + value.tv_nsec as f64 / 1_000_000_000.0)
}

fn resumed_since(previous: f64, current: f64) -> bool {
    current - previous > timing::RESUME_THRESHOLD_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_predator_key_remains_supported() {
        for model in [
            "Predator PHN16-72",
            "Predator PH16-71",
            "Predator PH315-54",
            "",
        ] {
            assert!(predator_key_code_matches(
                hardware::PREDATOR_KEY_CODE,
                model,
                || panic!("standard key must not require a device lookup"),
            ));
        }
    }

    #[test]
    fn phn16_72_predator_key_requires_the_internal_keyboard() {
        assert!(predator_key_code_matches(
            hardware::PHN16_72_PREDATOR_KEY_CODE,
            "Predator PHN16-72",
            || true,
        ));

        assert!(!predator_key_code_matches(
            hardware::PHN16_72_PREDATOR_KEY_CODE,
            "Predator PHN16-72",
            || false,
        ));
    }

    #[test]
    fn phn16_72_predator_key_does_not_match_other_models() {
        for model in [
            "Predator PHN16-71",
            "Predator PHN16-73",
            "Predator PH16-71",
            "Predator PHN16-72X",
            "",
        ] {
            assert!(!predator_key_code_matches(
                hardware::PHN16_72_PREDATOR_KEY_CODE,
                model,
                || panic!("unmatched model must not require a device lookup"),
            ));
        }
    }

    #[test]
    fn unrelated_keycodes_do_not_activate_predator_sense() {
        for code in [0, 30, 57, 149, 424, 426] {
            assert!(!predator_key_code_matches(
                code,
                "Predator PHN16-72",
                || panic!("unrelated key must not require a device lookup"),
            ));
        }
    }

    /// `HID_ID` zero-pads to 8 hex digits, but a hand-written override is not
    /// going to, and neither format should be the one that silently fails.
    #[test]
    fn the_mode_key_device_matches_whatever_the_id_is_padded_to() {
        let key = ModeKey::default();
        assert!(key.matches("0018:00001025:0000174B"));
        assert!(key.matches("0018:00001025:0000174b"), "case-insensitive");
        assert!(key.matches("0003:1025:174B"), "unpadded");

        let overridden = ModeKey {
            product: "0xdead".to_string(),
            ..ModeKey::default()
        };
        assert!(!overridden.matches("0018:00001025:0000174B"));
        assert!(!key.matches("0018:00000CF2:00005130"), "the RGB controller");
        assert!(!key.matches("garbage"));

        // A range, padded or not, as mode_key.json may also say it.
        let range = ModeKey {
            vendor: "05AF".to_string(),
            product: "0000766A-0000766C".to_string(),
            report: vec![0x04, 0x81, 0xFF],
        };
        assert!(range.matches("0003:000005AF:0000766B"));
        assert!(!range.matches("0003:000005AF:0000766D"));
        let broken = ModeKey {
            product: "766A-zz".to_string(),
            ..range
        };
        assert!(!broken.matches("0003:000005AF:0000766A"), "a broken range matches nothing");
    }

    #[test]
    fn only_the_captured_report_counts_as_a_mode_key_press() {
        let key = ModeKey::default();
        assert!(key.is_press(&[0x04, 0x85, 0xff]));
        assert!(
            key.is_press(&[0x04, 0x85, 0xff, 0x00, 0x00]),
            "the EC pads shorter reports out"
        );
        assert!(!key.is_press(&[0x04, 0x85]), "truncated read");
        assert!(!key.is_press(&[0x04, 0x86, 0xff]), "a different key");
        assert!(!key.is_press(&[]));

        // A model whose EC uses another report can be pointed at it without a
        // rebuild - the whole reason this is configurable.
        let other = ModeKey {
            report: vec![0x05, 0x01],
            ..ModeKey::default()
        };
        assert!(other.is_press(&[0x05, 0x01, 0x99]));
        assert!(!other.is_press(&[0x04, 0x85, 0xff]));
    }

    #[test]
    fn a_missing_or_broken_override_falls_back_to_the_measured_defaults() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(ModeKey::load(home.path()), ModeKey::chassis_default());

        let path = home.path().join(ModeKey::CONFIG);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not json").unwrap();
        assert_eq!(ModeKey::load(home.path()), ModeKey::chassis_default());

        // A partial override keeps this chassis's defaults for everything it
        // omits - on a PT14-51 the keyboard's, not the EC's.
        fs::write(&path, r#"{"product":"0000ABCD"}"#).unwrap();
        let loaded = ModeKey::load(home.path());
        let base = ModeKey::chassis_default();
        assert_eq!(loaded.product, "0000ABCD");
        assert_eq!(loaded.vendor, base.vendor);
        assert_eq!(loaded.report, base.report);
    }

    #[test]
    fn the_phn16_i71_mode_key_is_on_its_own_ec_product() {
        for name in ["Predator PHN16-I71\n", "Predator PHN16-i71"] {
            let key = ModeKey::for_product(name);
            assert!(key.matches("0018:00001025:00001825"), "{name}");
            assert!(!key.matches("0018:00001025:0000174B"), "{name}");
            assert!(key.is_press(&[0x04, 0x85, 0xff]));
            assert!(!key.is_press(&PREDATOR_KEY_HID_REPORT));
        }
    }

    #[test]
    fn each_chassis_looks_for_the_predator_key_in_one_place() {
        let ec = Some(PredatorKeySource::Ec {
            vendor: "1025",
            product: "1825",
        });
        assert_eq!(predator_key_source("Predator PHN16-I71"), ec);
        assert_eq!(predator_key_source("Predator PHN16-i71"), ec);
        assert_eq!(
            predator_key_source("Predator PH16-71"),
            Some(PredatorKeySource::Chicony)
        );
        for other in ["Predator PT14-51", "Predator PHN16-71", "Predator PHN16-I71X", ""] {
            assert_eq!(predator_key_source(other), None, "{other}");
        }
    }

    #[test]
    fn the_ec_predator_key_node_yields_to_the_users_mode_key() {
        let id = "0018:00001025:00001825";
        let built_in = ModeKey::for_product("Predator PHN16-I71");
        let watches = |mode_key: &ModeKey, id: &str| {
            ec_predator_key_matches("1025", "1825", mode_key, id)
        };
        assert!(watches(&built_in, id));
        assert!(!watches(&built_in, "0018:00001025:0000174B"));
        // mode_key.json gave this very report to the mode key.
        let claimed = ModeKey {
            report: PREDATOR_KEY_HID_REPORT.to_vec(),
            ..built_in.clone()
        };
        assert!(!watches(&claimed, id));
        // The same report claimed on another device changes nothing here.
        assert!(watches(&ModeKey::for_product("Predator PT14-51"), id));
    }

    #[test]
    fn the_ec_node_only_acts_on_the_predator_key() {
        let on_ec = |report: &[u8]| classify_predator_key_report(report, DeviceKind::EcPredatorKey);
        assert_eq!(on_ec(&[0x04, 0x81, 0xFF]), ConsumerReport::PredatorKey);
        assert_eq!(on_ec(&[0x04, 0x85, 0xFF]), ConsumerReport::Other);
        assert_eq!(on_ec(&BACKLIGHT_UP_HID_REPORT), ConsumerReport::Other);
        assert_eq!(
            classify_predator_key_report(&BACKLIGHT_UP_HID_REPORT, DeviceKind::PredatorKey),
            ConsumerReport::Brightness(BacklightKey::Up)
        );
    }

    #[test]
    fn mode_key_default_follows_chassis() {
        let pt14 = ModeKey::for_product("Predator PT14-51\n");
        assert_eq!(pt14.vendor, "05AF");
        assert_eq!(pt14.product, "766A-766E");
        assert_eq!(pt14.report, [0x04, 0x81, 0xFF]);
        // Every layout SKU of the keyboard: 766D measured, 766A reported.
        for product in ["766A", "766B", "766C", "766D", "766E", "766a"] {
            assert!(pt14.matches(&format!("0003:000005AF:0000{product}")), "{product}");
        }
        assert!(!pt14.matches("0003:000005AF:00007669"));
        assert!(!pt14.matches("0003:000005AF:0000766F"));
        assert!(!pt14.matches("0003:000005AF:0000666A"), "another Sunrex family");
        assert!(!pt14.matches("0003:00000D62:0000766A"), "another vendor");
        assert!(pt14.is_press(&[0x04, 0x81, 0xFF]));
        assert!(!pt14.is_press(&[0x04, 0x00, 0x00]));

        // Whole words only, and every other chassis keeps the EC mapping.
        assert_eq!(ModeKey::for_product("Predator PHN16-71"), ModeKey::default());
        assert_eq!(ModeKey::for_product("Predator PT14-51X"), ModeKey::default());
        assert_eq!(ModeKey::for_product("Predator PH315-54"), ModeKey::default());
        assert_eq!(ModeKey::for_product(""), ModeKey::default());
    }

    fn calibration(indices: &[u8]) -> thermal_profile::Calibration {
        thermal_profile::Calibration {
            profiles: indices
                .iter()
                .map(|index| thermal_profile::Measured {
                    index: *index,
                    pl1_uw: Some(u64::from(*index) * 1_000_000),
                    pl2_uw: Some(160_000_000),
                })
                .collect(),
            measured: true,
            advertised: indices.to_vec(),
            firmware: String::new(),
        }
    }

    /// The key must step weakest-to-strongest, and on this firmware that is
    /// *not* index order: index 6 is the weakest and 5 the strongest.
    #[test]
    fn the_key_follows_the_measured_order_when_there_is_one() {
        let supported = [0, 1, 4, 5, 6];
        let measured = calibration(&[6, 0, 1, 4, 5]);
        assert_eq!(
            cycle_order_from(Some(measured), &supported),
            vec![6, 0, 1, 4, 5]
        );
    }

    #[test]
    fn without_a_calibration_the_key_still_reaches_every_profile() {
        let supported = [0, 1, 4, 5, 6];
        assert_eq!(cycle_order_from(None, &supported), supported.to_vec());
    }

    /// A BIOS update can drop a profile. Cycling through an index the firmware
    /// now rejects would make the key look broken on one press out of five.
    #[test]
    fn a_stale_calibration_is_discarded_rather_than_written() {
        let supported = [0, 1];
        let stale = calibration(&[6, 0, 1, 4, 5]);
        assert_eq!(cycle_order_from(Some(stale), &supported), vec![0, 1]);
    }

    /// The mode key is an independent report source on a different device, so
    /// a model whose keyboard this does not recognise must still get it - that
    /// is exactly the hardware `mode_key.json` exists for. An empty keyboard
    /// list is a fact to log, not a reason to exit.
    #[test]
    fn an_unrecognised_keyboard_does_not_rule_out_the_mode_key() {
        let devices = "N: Name=\"Some OEM keyboard\"\nH: Handlers=kbd event3 \n";
        assert!(parse_keyboard_devices(devices).is_empty());
    }

    #[test]
    fn finds_all_matching_input_handlers_without_duplicates() {
        let devices = "N: Name=\"Acer WMI hotkeys\"\nH: Handlers=kbd event7 \n\n\
                       N: Name=\"AT Translated Set 2 keyboard\"\nH: Handlers=sysrq kbd event3 event7 \n";
        assert_eq!(parse_keyboard_devices(devices), ["event7", "event3"]);
    }

    #[test]
    fn missing_config_uses_safe_defaults() {
        let config = load_config(Path::new("/definitely/missing/predator-sense.json"));
        assert!(!config.debug_logging);
        assert!(config.rgb_static_zones.is_empty());
        assert_eq!(config.rgb_brightness, hardware::RGB_MAX_BRIGHTNESS);
        assert!(config.rgb_is_static);
        assert!(config.rgb_dynamic_last.is_none());
        assert!(config.cover_logo.is_none());
    }

    #[test]
    fn static_keyboard_report_has_the_expected_wire_layout() {
        let report = LightingCommand {
            target: hardware::HID_TARGET_KEYBOARD,
            mode: hardware::HID_MODE_STATIC,
            brightness: 75,
            speed: 0,
            flag: 0,
            red: 1,
            green: 2,
            blue: 3,
            zones: hardware::RGB_ZONE_MASKS[2] as u16,
        }
        .into_bytes();
        assert_eq!(report.len(), hardware::HID_FEATURE_REPORT_LEN);
        assert_eq!(report[0], hardware::HID_REPORT_LIGHTING);
        assert_eq!(report[1], hardware::HID_TARGET_KEYBOARD);
        assert_eq!(report[2], hardware::HID_MODE_STATIC);
        assert_eq!(report[9], hardware::RGB_ZONE_MASKS[2]);
    }

    #[test]
    fn recognizes_enek5130_by_name_or_hid_id() {
        assert!(uevent_matches_enek5130("HID_NAME=ENEK5130:00\n"));
        assert!(uevent_matches_enek5130("HID_ID=0018:00000CF2:00005130\n"));
        assert!(!uevent_matches_enek5130("HID_ID=0018:00001234:00005678\n"));
    }

    #[test]
    fn ioctl_numbers_are_derived_from_operation_and_buffer_length() {
        assert_eq!(
            hid_feature_ioctl(
                hardware::HID_IOCTL_SET_FEATURE,
                hardware::HID_FEATURE_REPORT_LEN
            ),
            0xc00b_4806
        );
        assert_eq!(
            hid_feature_ioctl(
                hardware::HID_IOCTL_GET_FEATURE,
                hardware::HID_TARGET_CAPABILITIES_REPORT_LEN
            ),
            0xc009_4807
        );
    }

    #[test]
    fn validates_target_discovery_and_capabilities() {
        assert_eq!(
            parse_targets(&[
                hardware::HID_REPORT_TARGET_LIST,
                2,
                hardware::HID_TARGET_KEYBOARD,
                hardware::HID_TARGET_COVER_LOGO,
            ])
            .unwrap(),
            [
                hardware::HID_TARGET_KEYBOARD,
                hardware::HID_TARGET_COVER_LOGO
            ]
        );
        assert!(parse_targets(&[hardware::HID_REPORT_TARGET_LIST, 3, 0x21]).is_err());

        let capabilities = parse_target_capabilities(
            hardware::HID_TARGET_COVER_LOGO,
            &[
                hardware::HID_REPORT_TARGET_CAPABILITIES,
                hardware::HID_TARGET_COVER_LOGO,
                1,
                5,
                1,
                0x1a,
            ],
        )
        .unwrap();
        // byte[3]=5 is the single-LED class constant, byte[4]=1 is the real
        // zone count for this 1-LED target (real AN16S-61 dump, issue #31).
        assert_eq!(capabilities.zone_mask, 0x01);
        assert!(capabilities.supports(hardware::HID_MODE_STATIC));
        assert!(capabilities.supports(hardware::HID_MODE_BREATH));
        assert!(capabilities.supports(hardware::HID_MODE_NEON));
    }

    #[test]
    fn parses_keyboard_capabilities_with_four_physical_zones() {
        // Real AN16S-61 dump (issue #31): byte[3]=9 is the keyboard class
        // constant, byte[4]=4 is the real zone count (4 physical zones).
        let capabilities = parse_target_capabilities(
            hardware::HID_TARGET_KEYBOARD,
            &[
                hardware::HID_REPORT_TARGET_CAPABILITIES,
                hardware::HID_TARGET_KEYBOARD,
                1,
                9,
                4,
                0xfb,
                0x07,
                0,
                0,
            ],
        )
        .unwrap();
        assert_eq!(capabilities.zone_mask, 0x0f);
    }

    #[test]
    fn cover_logo_packet_restores_effects_and_off_state() {
        let capabilities = TargetCapabilities {
            zone_mask: 0x1f,
            mode_mask: 0x1a,
        };
        let mut saved = CoverLogoConfig {
            enabled: true,
            config: SavedLightingConfig {
                mode: SavedRgbMode::Breath,
                speed: 42,
                brightness: 200,
                direction: SavedDirection::RightToLeft,
                red: 12,
                green: 34,
                blue: 56,
            },
        };
        assert_eq!(
            cover_logo_packet(&saved, capabilities).unwrap(),
            [
                hardware::HID_REPORT_LIGHTING,
                hardware::HID_TARGET_COVER_LOGO,
                hardware::HID_MODE_BREATH,
                100,
                hardware::RGB_MAX_SPEED,
                hardware::HID_COVER_LOGO_EFFECT_FLAG,
                12,
                34,
                56,
                0x1f,
                0,
            ]
        );

        saved.enabled = false;
        assert_eq!(
            cover_logo_packet(&saved, capabilities).unwrap(),
            [
                hardware::HID_REPORT_LIGHTING,
                hardware::HID_TARGET_COVER_LOGO,
                hardware::HID_MODE_STATIC,
                0,
                0,
                hardware::HID_COVER_LOGO_STATIC_FLAG,
                0,
                0,
                0,
                0x1f,
                0,
            ]
        );
    }

    #[test]
    fn keyboard_dynamic_packet_restores_native_effects_only() {
        let capabilities = TargetCapabilities {
            zone_mask: 0x0f,
            mode_mask: 0x1a,
        };
        let breath = SavedLightingConfig {
            mode: SavedRgbMode::Breath,
            speed: 6,
            brightness: 80,
            direction: SavedDirection::RightToLeft,
            red: 10,
            green: 20,
            blue: 30,
        };
        assert_eq!(
            keyboard_dynamic_packet(&breath, capabilities, KeyboardProtocol::Generic)
                .unwrap(),
            [
                hardware::HID_REPORT_LIGHTING,
                hardware::HID_TARGET_KEYBOARD,
                hardware::HID_MODE_BREATH,
                80,
                6,
                2,
                10,
                20,
                30,
                0x0f,
                0,
            ]
        );

        // Static and unknown modes must not produce a dynamic packet.
        let static_mode = SavedLightingConfig {
            mode: SavedRgbMode::Static,
            speed: breath.speed,
            brightness: breath.brightness,
            direction: breath.direction,
            red: breath.red,
            green: breath.green,
            blue: breath.blue,
        };
        assert!(
            keyboard_dynamic_packet(&static_mode, capabilities, KeyboardProtocol::Generic)
                .is_none()
        );
        let unsupported = SavedLightingConfig {
            mode: SavedRgbMode::Unsupported,
            ..static_mode
        };
        assert!(
            keyboard_dynamic_packet(&unsupported, capabilities, KeyboardProtocol::Generic)
                .is_none()
        );

        let wave = SavedLightingConfig {
            mode: SavedRgbMode::Wave,
            direction: SavedDirection::LeftToRight,
            ..breath
        };
        // Not advertised by this unit's A3 bitmap: nothing to restore.
        assert!(
            keyboard_dynamic_packet(&wave, capabilities, KeyboardProtocol::Generic).is_none()
        );
        // Advertised on a non-PHN16S-71 unit (AN16S-61, issue #31): restored
        // with the same wire code and direction, not gated by DMI.
        let generic_packet = keyboard_dynamic_packet(
            &wave,
            TargetCapabilities {
                zone_mask: 0x0f,
                mode_mask: 0x7fb,
            },
            KeyboardProtocol::Generic,
        )
        .unwrap();
        assert_eq!(generic_packet[2], hardware::ENEK5130_MODE_WAVE);
        assert_eq!(generic_packet[5], hardware::ENEK5130_DIRECTION_LEFT_TO_RIGHT);
        let packet = keyboard_dynamic_packet(
            &wave,
            TargetCapabilities {
                zone_mask: 0x0f,
                mode_mask: u32::MAX,
            },
            KeyboardProtocol::Phn16s71,
        )
        .unwrap();
        assert_eq!(packet[2], hardware::ENEK5130_MODE_WAVE);
        assert_eq!(packet[5], hardware::ENEK5130_DIRECTION_LEFT_TO_RIGHT);
        let packet = keyboard_dynamic_packet(
            &breath,
            TargetCapabilities {
                zone_mask: 0x0f,
                mode_mask: u32::MAX,
            },
            KeyboardProtocol::Phn16s71,
        )
        .unwrap();
        assert_eq!(packet[5], hardware::ENEK5130_KEYBOARD_NEUTRAL_DIRECTION);
    }

    #[test]
    fn phn16s71_quirk_is_exactly_model_gated() {
        assert_eq!(
            keyboard_protocol_for_product("Predator PHN16S-71"),
            KeyboardProtocol::Phn16s71
        );
        assert_eq!(
            keyboard_protocol_for_product("Predator PHN16-73"),
            KeyboardProtocol::Generic
        );
        assert_eq!(
            keyboard_protocol_for_product("Predator PHN16S-71X"),
            KeyboardProtocol::Generic
        );
    }

    #[test]
    fn saved_gui_config_deserializes_with_cover_logo_state() {
        let config: Config = serde_json::from_str(
            r#"{
                "rgb_static_zones": [],
                "cover_logo": {
                    "enabled": true,
                    "config": {
                        "mode": "Neon",
                        "speed": 7,
                        "brightness": 80,
                        "direction": "RightToLeft",
                        "red": 1,
                        "green": 2,
                        "blue": 3
                    }
                }
            }"#,
        )
        .unwrap();
        let saved = config.cover_logo.unwrap();
        assert_eq!(saved.config.mode, SavedRgbMode::Neon);
        assert_eq!(saved.config.speed, 7);
    }

    #[test]
    fn null_keyboard_zones_do_not_discard_the_saved_cover_logo() {
        let config: Config = serde_json::from_str(
            r#"{
                "rgb_static_zones": null,
                "cover_logo": {
                    "enabled": true,
                    "config": {
                        "mode": "Breath",
                        "speed": 5,
                        "brightness": 70,
                        "red": 10,
                        "green": 20,
                        "blue": 30
                    }
                }
            }"#,
        )
        .unwrap();

        assert!(config.rgb_static_zones.is_empty());
        let saved = config.cover_logo.unwrap();
        assert_eq!(saved.config.mode, SavedRgbMode::Breath);
        assert_eq!(saved.config.brightness, 70);
    }

    fn config_with_keyboard(json: &str) -> Config {
        serde_json::from_str(&format!(r#"{{"magic_rgb_keyboard": {json}}}"#)).unwrap()
    }

    #[test]
    fn the_pt14_keyboard_replays_a_solid_colour_and_off_from_the_gui_record() {
        // As the GUI writes `MagicRgbKeyboardState`.
        let blue = config_with_keyboard(
            r#"{"effect":"Static","brightness":100,"speed":5,"reverse":false,"red":0,"green":0,"blue":255}"#,
        );
        assert_eq!(
            sunrex_frame_to_replay(&blue),
            Some(sunrex::direct_frame((0, 0, 255), 100))
        );
        let dark = Some(sunrex::direct_frame((0, 0, 0), 0));
        let off = config_with_keyboard(
            r#"{"effect":"Off","brightness":0,"speed":0,"reverse":false,"red":0,"green":0,"blue":0}"#,
        );
        assert_eq!(sunrex_frame_to_replay(&off), dark);
        let static_at_zero = config_with_keyboard(
            r#"{"effect":"Static","brightness":0,"speed":0,"reverse":false,"red":9,"green":9,"blue":9}"#,
        );
        assert_eq!(sunrex_frame_to_replay(&static_at_zero), dark);
        // An animated effect, or no record, is left alone.
        let wave = config_with_keyboard(
            r#"{"effect":"Wave","brightness":80,"speed":5,"reverse":true,"red":0,"green":200,"blue":230}"#,
        );
        assert_eq!(sunrex_frame_to_replay(&wave), None);
        assert_eq!(sunrex_frame_to_replay(&Config::default()), None);
        let null: Config = serde_json::from_str(r#"{"magic_rgb_keyboard": null}"#).unwrap();
        assert_eq!(sunrex_frame_to_replay(&null), None);
    }

    #[test]
    fn the_ph18_73_keyboard_replays_saved_static_and_off_from_the_gui_record() {
        let parse = |json| serde_json::from_str::<Config>(json).unwrap();
        let static_red = parse(
            r#"{"magic_rgb_keyboard": {"effect": "Static", "brightness": 1, "speed": 4, "reverse": false, "red": 255, "green": 0, "blue": 0}}"#,
        );
        let reports = ph18_73_reports_to_replay(&static_red).expect("Static replays");
        assert_eq!(reports.len(), 6);
        assert_eq!(reports[2][5], 1); // zone 0x01 brightness percent
        assert_eq!(reports[3][3], 0x41); // MAG_STATIC
        assert_eq!(&reports[4][3..7], &[0x00, 255, 0, 0]); // panel colour
        assert_eq!(&reports[5][3..7], &[0x01, 255, 0, 0]); // WASD colour

        let off = parse(
            r#"{"magic_rgb_keyboard": {"effect": "Off", "brightness": 80, "red": 255, "green": 0, "blue": 0}}"#,
        );
        let off_reports = ph18_73_reports_to_replay(&off).expect("Off replays");
        assert_eq!(off_reports[2][5], 0); // zone brightness forced to 0 on Off
        assert_eq!(off_reports[3][3], 0x40); // MAG_OFF

        assert_eq!(ph18_73_reports_to_replay(&Config::default()), None);
    }

    #[test]
    fn resume_detection_ignores_normal_clock_drift() {
        assert!(!resumed_since(2.0, 2.1));
        assert!(resumed_since(2.0, 2.6));
    }

    #[test]
    fn only_the_fn_backlight_keys_are_brightness_reports() {
        assert_eq!(backlight_key(&[0x04, 0x7c, 0xff]), Some(BacklightKey::Up));
        assert_eq!(
            backlight_key(&[0x04, 0x7d, 0xff, 0x00, 0x00]),
            Some(BacklightKey::Down)
        );
        // The PredatorSense key, Fn held, and the release.
        assert_eq!(backlight_key(&[0x04, 0x81, 0xff]), None);
        assert_eq!(backlight_key(&[0x04, 0x8a, 0xff]), None);
        assert_eq!(backlight_key(&[0x04, 0x00, 0x00]), None);
        assert_eq!(backlight_key(&[0x04, 0x7c]), None);
        assert_eq!(backlight_key(&[]), None);
    }

    #[test]
    fn one_read_of_the_consumer_node_tells_the_keys_apart() {
        use BacklightKey::{Down, Up};
        use ConsumerReport::{Brightness, Other, PredatorKey};
        assert_eq!(classify_consumer_report(&[0x04, 0x81, 0xff]), PredatorKey);
        assert_eq!(classify_consumer_report(&[0x04, 0x81, 0xff, 0x00]), PredatorKey);
        assert_eq!(
            classify_consumer_report(&[0x04, 0x7c, 0xff]),
            Brightness(Up)
        );
        assert_eq!(
            classify_consumer_report(&[0x04, 0x7d, 0xff]),
            Brightness(Down)
        );
        assert_eq!(classify_consumer_report(&[0x04, 0x8a, 0xff]), Other);
        assert_eq!(classify_consumer_report(&[0x04, 0x00, 0x00]), Other);
        assert_eq!(classify_consumer_report(&[]), Other);
    }

    #[test]
    fn the_bus_answers_whether_the_app_owns_its_name() {
        assert!(name_has_owner_reply("(true,)\n"));
        assert!(!name_has_owner_reply("(false,)\n"));
        assert!(!name_has_owner_reply(""));
    }

    #[test]
    fn the_brightness_event_runs_the_app_action_without_activating_it() {
        let up = keyboard_brightness_parameter(BacklightKey::Up);
        assert_eq!(up, "[<'up'>]");
        assert_eq!(
            keyboard_brightness_parameter(BacklightKey::Down),
            "[<'down'>]"
        );
        assert_eq!(
            keyboard_brightness_call_args(&up),
            [
                "call",
                "--session",
                "--timeout",
                "2",
                "--dest",
                "com.predator.sense",
                "--object-path",
                "/com/predator/sense",
                "--method",
                "org.freedesktop.Application.ActivateAction",
                "keyboard-brightness-key",
                "[<'up'>]",
                "{}",
            ]
        );
    }

    // The USB strip of a PH18-73: what the daemon replays at login and on
    // resume, read from the GUI's own config record.

    #[test]
    fn the_strips_saved_look_reads_back_from_the_apps_config() {
        let config: Config = serde_json::from_str(
            r#"{"light_bar": {"mode": "Off", "brightness": 0, "red": 0, "green": 0, "blue": 0}}"#,
        )
        .unwrap();
        let saved = config.light_bar.expect("the bar record the page writes");
        assert_eq!(
            darfon::effect_named(&saved.mode),
            Some(darfon::StripEffect::Off),
            "the record the Lighting page writes is the one login replays"
        );
        assert_eq!(saved.brightness, 0);
    }

    #[test]
    fn the_saved_logo_is_replayed_as_its_record_says() {
        let config = |json| serde_json::from_str::<Config>(json).unwrap();
        let lit = config(
            r#"{"magic_rgb_logo": {"effect": "Static", "brightness": 60, "speed": 0,
                "red": 1, "green": 2, "blue": 3}}"#,
        );
        assert_eq!(
            logo_frames_to_replay(&lit),
            Some(darfon::logo_command(0x01, 60, (1, 2, 3)))
        );
        let off = config(r#"{"magic_rgb_logo": {"effect": null, "brightness": 60}}"#);
        assert_eq!(
            logo_frames_to_replay(&off),
            Some(darfon::logo_command(darfon::LOGO_MODE_OFF, 0, (0, 0, 0)))
        );
        assert_eq!(logo_frames_to_replay(&config("{}")), None);
        assert!(!darfon::StripLight::FrontStrip.touches_logo());
        assert!(darfon::StripLight::RearBar.touches_logo());
    }

    #[test]
    fn a_chassis_with_no_bar_record_replays_nothing() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert!(config.light_bar.is_none());
    }

    #[test]
    fn a_saved_mode_the_strip_cannot_spell_is_not_replayed() {
        // A mode name with no entry in the numbering is refused rather than
        // written: the device would store the frame, echo it back and show
        // nothing, so a wrong name is indistinguishable from a working one.
        //
        // `Strobe` used to be that name - it was a WMI-bar mode the strip's
        // class table had no entry for - but the strip's numbering is the
        // official app's mode table, where `STROBE` is 0x07, so it now maps and
        // the guard is exercised with a name no table spells.
        let strobe: Config = serde_json::from_str(r#"{"light_bar": {"mode": "Strobe"}}"#).unwrap();
        assert_eq!(
            darfon::effect_named(&strobe.light_bar.unwrap().mode),
            Some(darfon::StripEffect::Strobe),
            "Strobe is in the app mode table"
        );
        for name in ["Firework", "Garden", "MilkyWay", ""] {
            let config: Config =
                serde_json::from_str(&format!(r#"{{"light_bar": {{"mode": "{}"}}}}"#, name)).unwrap();
            let saved = config.light_bar.unwrap();
            assert_eq!(darfon::effect_named(&saved.mode), None, "{name} must not map");
        }
    }
}

#[cfg(test)]
mod wmi_cover_logo_tests {
    use super::*;
    use tempfile::TempDir;

    fn configured(mode: &str, brightness: u8, enabled: bool) -> Config {
        serde_json::from_value(serde_json::json!({
            "cover_logo": {
                "enabled": enabled,
                "config": {
                    "mode": mode,
                    "brightness": brightness,
                    "red": 36,
                    "green": 0,
                    "blue": 255
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn replays_saved_static_colour_and_off() {
        assert_eq!(
            wmi_logo_to_replay(&configured("Static", 50, true))
                .unwrap()
                .wire_value(),
            "2400ff,50,1"
        );

        assert_eq!(
            wmi_logo_to_replay(&configured("Static", 100, false))
                .unwrap()
                .wire_value(),
            "2400ff,0,0"
        );

        assert_eq!(
            wmi_logo_to_replay(&configured("Static", 0, true))
                .unwrap()
                .wire_value(),
            "2400ff,0,0"
        );
    }

    #[test]
    fn unsupported_effects_and_missing_record_are_not_replayed() {
        assert!(wmi_logo_to_replay(&Config::default()).is_none());

        for mode in ["Breath", "Neon", "Wave"] {
            assert!(wmi_logo_to_replay(
                &configured(mode, 100, true)
            ).is_none());
        }
    }

    fn fixture(value: &str) -> (TempDir, PathBuf) {
        let root = TempDir::new().unwrap();
        let attr = root.path().join(cover_logo::SYSFS_ATTR);

        fs::create_dir_all(attr.parent().unwrap()).unwrap();
        fs::write(&attr, format!("{value}\n")).unwrap();

        (root, attr)
    }

    #[test]
    fn missing_hardware_is_not_written() {
        let root = TempDir::new().unwrap();
        let wanted = cover_logo::State::parse("2400ff,100,1").unwrap();

        let result = restore_wmi_logo_at(root.path(), wanted, |_| {
            panic!("must not write without a logo attribute");
        });

        assert!(!result.unwrap());
    }

    #[test]
    fn matching_firmware_state_is_not_written_again() {
        let (root, _) = fixture("2400ff,100,1");
        let wanted = cover_logo::State::parse("2400ff,100,1").unwrap();

        let result = restore_wmi_logo_at(root.path(), wanted, |_| {
            panic!("must not write when hardware already matches");
        });

        assert!(!result.unwrap());
    }

    #[test]
    fn restores_and_verifies_changed_firmware_state() {
        let (root, attr) = fixture("ff0000,100,1");
        let wanted = cover_logo::State::parse("2400ff,50,1").unwrap();

        let result = restore_wmi_logo_at(root.path(), wanted, |value| {
            assert_eq!(value, "2400ff,50,1");

            fs::write(&attr, format!("{value}\n"))
                .map_err(|error| error.to_string())
        });

        assert!(result.unwrap());
        assert_eq!(cover_logo::State::read(root.path()), Some(wanted));
    }

    #[test]
    fn successful_helper_with_wrong_readback_is_a_failure() {
        let (root, _) = fixture("ff0000,100,1");
        let wanted = cover_logo::State::parse("2400ff,100,1").unwrap();

        let result = restore_wmi_logo_at(root.path(), wanted, |_| Ok(()));

        assert!(result.is_err());
    }

    #[test]
    fn failed_helper_is_reported() {
        let (root, _) = fixture("ff0000,100,1");
        let wanted = cover_logo::State::parse("2400ff,100,1").unwrap();

        let result = restore_wmi_logo_at(root.path(), wanted, |_| {
            Err("simulated helper failure".into())
        });

        assert_eq!(
            result.unwrap_err(),
            "simulated helper failure"
        );
    }
}

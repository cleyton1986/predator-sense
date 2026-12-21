//! Chassis light bar on the PH16-71 generation, over the firmware's WMI
//! lighting method (`WMBH` method 20, the same method the keyboard backlight
//! used on older WMI-keyboard models) through facer's `/dev/acer-gkbbl-0`.
//!
//! The 16-byte frame is the one `AcerECLightbarController.dll` sends
//! (reverse-engineered and hardware-confirmed on a PH16-71 by
//! github.com/Exyons/Venator, `kernel/venator-gaming.c`):
//!
//! ```text
//! 0 mode  1 speed  2 brightness  3 0x00  4 direction  5 R  6 G  7 B
//! 8 0x03  9 0x02 (target: light bar - 0x01 is the keyboard)  10..15 0x00
//! ```
//!
//! Byte 9 is what kept the bar dark from the keyboard page: every WMI
//! keyboard write carries `0x01` there, so it addresses the keyboard channel
//! even on a chassis whose keyboard is USB. The firmware's mode IDs are
//! sparse: `0x00..0x07` are effects, `0xFF` is solid colour ("Direct" in the
//! OpenRGB SDK captures shipped with Order52/ph16-71-rgb), everything in
//! between is a silent no-op.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::hardware::blanking::Blanking;
use crate::hardware::lighting_renderer::{renderer, Light, LightingRenderer};
use crate::i18n::{t, tf};

const DEVICE: &str = "/dev/acer-gkbbl-0";
const TARGET_LIGHT_BAR: u8 = 0x02;
const TAIL_MARKER: u8 = 0x03;

/// Speed range the official app exposes for the bar (its SDK capture shows
/// `speed_min 1, speed_max 5`); the firmware accepts a full byte.
pub const SPEED_MIN: u8 = 1;
pub const SPEED_MAX: u8 = 5;

/// Which of the two USB bars a strip setting addresses. See
/// [`LightBarState::strip_select`].
pub const STRIP_BOTH: u8 = predator_sense_protocol::darfon::STRIP_SELECT_BOTH;
pub const STRIP_FRONT: u8 = predator_sense_protocol::darfon::STRIP_SELECT_FRONT;
pub const STRIP_REAR: u8 = predator_sense_protocol::darfon::STRIP_SELECT_REAR;
/// Brightness is a percentage in the official app's capture (`0..100`).
pub const BRIGHTNESS_MAX: u8 = 100;

/// Wire speed range for the path this chassis uses. The zone node adds one
/// step below 1.
pub fn speed_range() -> (u8, u8) {
    if crate::hardware::capabilities::get().light_bar_zones {
        (
            crate::hardware::light_bar_zones::SPEED_MIN,
            crate::hardware::light_bar_zones::SPEED_MAX,
        )
    } else {
        (SPEED_MIN, SPEED_MAX)
    }
}

static BLANKING: Blanking = Blanking::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum LightBarMode {
    Off,
    Breathing,
    Neon,
    Rainbow,
    Wave,
    Ripple,
    Scanner,
    Strobe,
    Static,
    // Rear-device effects from the official app's mode table (wire IDs
    // 0x08..=0x0D). Offered only where `has_extended_effects()` is true.
    Snake,
    SnakeRainbow,
    Lightning,
    Stack,
    MotionPoint,
    ZoomIn,
}

impl LightBarMode {
    pub const ALL: [LightBarMode; 9] = [
        Self::Static,
        Self::Breathing,
        Self::Neon,
        Self::Rainbow,
        Self::Wave,
        Self::Ripple,
        Self::Scanner,
        Self::Strobe,
        Self::Off,
    ];

    /// Effects added on top of [`LightBarMode::ALL`] on chassis whose light
    /// bar is the rear "Infinity Mirror" device in the official app.
    pub const EXTENDED: [LightBarMode; 6] = [
        Self::Snake,
        Self::SnakeRainbow,
        Self::Lightning,
        Self::Stack,
        Self::MotionPoint,
        Self::ZoomIn,
    ];

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Off => "lighting-off-symbolic",
            Self::Static => "lighting-static-symbolic",
            Self::Breathing => "lighting-breathing-symbolic",
            Self::Strobe => "lighting-strobe-symbolic",
            Self::Wave => "lighting-wave-symbolic",
            Self::Ripple => "lighting-ripple-symbolic",
            Self::Scanner => "lighting-scanner-symbolic",
            Self::Neon => "lighting-neon-symbolic",
            Self::Rainbow => "lighting-rainbow-symbolic",
            Self::Snake
            | Self::SnakeRainbow
            | Self::Lightning
            | Self::Stack
            | Self::MotionPoint
            | Self::ZoomIn => "lighting-scanner-symbolic",
        }
    }

    /// The modes this chassis offers, in display order (Off last).
    pub fn available() -> Vec<LightBarMode> {
        if crate::hardware::light_bar::transport() == Some(Transport::UsbStrip)
            || is_static_only()
        {
            return strip_modes();
        }
        let mut modes: Vec<LightBarMode> = Self::ALL
            .into_iter()
            .filter(|mode| *mode != Self::Off)
            .collect();
        if has_extended_effects() {
            modes.extend(Self::EXTENDED);
        }
        modes.push(Self::Off);
        modes
    }

    pub fn wire_id(self) -> u8 {
        match self {
            Self::Off => 0x00,
            Self::Breathing => 0x01,
            Self::Neon => 0x02,
            Self::Rainbow => 0x03,
            Self::Wave => 0x04,
            Self::Ripple => 0x05,
            Self::Scanner => 0x06,
            Self::Strobe => 0x07,
            Self::Static => 0xFF,
            Self::Snake => 0x08,
            Self::SnakeRainbow => 0x09,
            Self::Lightning => 0x0A,
            Self::Stack => 0x0B,
            Self::MotionPoint => 0x0C,
            Self::ZoomIn => 0x0D,
        }
    }

    /// i18n key for the mode's label.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Off => "light_bar_off",
            Self::Breathing => "breath",
            Self::Neon => "neon",
            Self::Rainbow => "effect_rainbow",
            Self::Wave => "wave",
            Self::Ripple => "light_bar_ripple",
            Self::Scanner => "light_bar_scanner",
            Self::Strobe => "light_bar_strobe",
            Self::Static => "static_mode",
            Self::Snake => "light_bar_snake",
            Self::SnakeRainbow => "light_bar_snake_rainbow",
            Self::Lightning => "light_bar_lightning",
            Self::Stack => "light_bar_stack",
            Self::MotionPoint => "light_bar_motion_point",
            Self::ZoomIn => "light_bar_zoom_in",
        }
    }

    pub fn uses_color(self) -> bool {
        !matches!(
            self,
            Self::Off | Self::Neon | Self::Rainbow | Self::SnakeRainbow
        )
    }

    pub fn uses_speed(self) -> bool {
        !matches!(self, Self::Off | Self::Static)
    }

    /// Effects whose movement has a direction on the zone-node path. Measured:
    /// Wave and Rainbow follow it, Ripple looked the same both ways.
    pub fn uses_direction(self) -> bool {
        matches!(self, Self::Wave | Self::Rainbow)
    }
}

/// Everything one frame carries; also what the config persists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LightBarState {
    pub mode: LightBarMode,
    pub speed: u8,
    pub brightness: u8,

    /// Which of the two USB bars a strip setting addresses: [`STRIP_BOTH`] (the
    /// default, and the only behaviour before §23 separated the chips),
    /// [`STRIP_FRONT`] or [`STRIP_REAR`]. A number rather than an enum because a
    /// hand-edited config must not fail the whole parse - the same reason
    /// [`LightBarState::zones`] holds numbers.
    #[serde(default)]
    pub strip_select: u8,

    pub red: u8,
    pub green: u8,
    pub blue: u8,
    /// Colour the three zones separately. Only honoured where
    /// `capabilities.light_bar_zones` is true; elsewhere the single colour
    /// above is all the firmware can show.
    #[serde(default)]
    pub per_zone: bool,
    /// Left, middle, right. Kept when `per_zone` is switched off, so turning
    /// it back on restores the user's three colours. Numbers rather than hex
    /// strings: a malformed hand edit would fail the whole config parse, and a
    /// failed parse silently runs on defaults.
    #[serde(default)]
    pub zones: Option<[[u8; 3]; 3]>,
    /// 1 left to right, 2 right to left. Wave and Rainbow use it, and only
    /// the zone-node path sends it.
    #[serde(default = "default_direction")]
    pub direction: u8,
}

fn default_direction() -> u8 {
    1
}

impl Default for LightBarState {
    fn default() -> Self {
        Self {
            mode: LightBarMode::Breathing,
            speed: 3,
            brightness: BRIGHTNESS_MAX,
            strip_select: STRIP_BOTH,
            red: 0,
            green: 174,
            blue: 199,
            per_zone: false,
            zones: None,
            direction: default_direction(),
        }
    }
}

impl LightBarState {
    pub fn single(&self) -> [u8; 3] {
        [self.red, self.green, self.blue]
    }

    /// What each zone shows: the stored zones when per-zone is on and has
    /// been filled, otherwise the single colour three times.
    pub fn zone_colours(&self) -> [[u8; 3]; 3] {
        match (self.per_zone, self.zones) {
            (true, Some(zones)) => zones,
            _ => [self.single(); 3],
        }
    }

    /// Turns per-zone on. The first time, the zones start as the single
    /// colour so the bar does not change; after that the user's own three
    /// colours come back.
    pub fn enable_per_zone(&mut self) {
        if self.zones.is_none() {
            self.zones = Some([self.single(); 3]);
        }
        self.per_zone = true;
    }
}

/// Chassis confirmed to actually have a chassis light bar behind WMI target
/// `0x02`.
///
/// `/dev/acer-gkbbl-0` alone is not evidence of one: facer creates that node
/// on every model with `ACER_CAP_GAMINGKB` (GUID3 + GUID4), most of which
/// drive only a keyboard through it. Without this gate a Light bar section
/// and capability chip appear on chassis that have no bar, where target
/// `0x02` means nothing.
const LIGHT_BAR_MODELS: &[&str] = &["PH16-71", "PH16-72", "PH18-72", "PH315-55"];

/// Chassis whose bar is confirmed only for the static colour (issue #100): on a
/// PH315-55 the PH16-71's static frame lit the bar and changed its setting, and
/// nothing is known of the effect ids there, so only Static and Off are offered
/// and anything else a saved config holds is written as Static.
const STATIC_ONLY_MODELS: &[&str] = &["PH315-55"];

/// Whether this chassis's WMI bar is confirmed for the static colour alone.
pub fn is_static_only() -> bool {
    transport() == Some(Transport::Wmi)
        && crate::hardware::sysinfo::product_matches(STATIC_ONLY_MODELS)
}

/// `state` with a mode the chassis has not confirmed turned into Static.
fn confined(state: &LightBarState, static_only: bool) -> LightBarState {
    if static_only && !matches!(state.mode, LightBarMode::Static | LightBarMode::Off) {
        return LightBarState {
            mode: LightBarMode::Static,
            ..*state
        };
    }
    *state
}

/// Chassis where the official app calls the bar "Infinity Mirror" (7 LEDs,
/// extra effects). Same `AcerECLightbarController` frame and target byte as
/// the PH16-71 bar, per the decompile; NOT yet confirmed on real hardware.
const EXTENDED_EFFECT_MODELS: &[&str] = &["PH16-72", "PH18-72"];

/// Whether this chassis also gets the extra rear-device effects.
pub fn has_extended_effects() -> bool {
    crate::hardware::sysinfo::product_matches(EXTENDED_EFFECT_MODELS)
}

/// The WMI lighting node *and* a chassis known to have the bar.
///
/// `PREDATOR_SENSE_FORCE_MODEL=PH16-71` opts an unlisted chassis in.
pub fn is_available() -> bool {
    transport().is_some()
}

/// Where this chassis's bar actually hangs off.
///
/// Three transports, never more than one per machine, in the order they were
/// confirmed:
/// - the per-zone node (`/dev/acer-lightbar-0`) on a PH16-71,
/// - facer's WMI node on the chassis named in [`LIGHT_BAR_MODELS`],
/// - the USB "Infinity Ring" strip (`0d62:a21a`) on a chassis whose bar is a
///   USB HID device instead: on a PH18-73 the WMI probe answers no method 20
///   light bar, so its bar is reached through `hardware::magic_rgb`.
///
///   The character node is *not* the discriminator, and this file used to say
///   it was: with this app's own `facer` quirk module loaded (the PH18-73 entry
///   added by `kernel/facer.c`), `/dev/acer-gkbbl-0` exists on that very
///   chassis, and the transport probe still chooses `UsbStrip` - re-measured
///   2026-12-05 with the module loaded, `--diagnose-lighting` reporting
///   `/dev/acer-gkbbl-0` present while the bar stays the USB strip. So the
///   question is what the firmware answers, never which nodes happen to exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Zones,
    Wmi,
    UsbStrip,
}

impl Transport {
    /// How the diagnostics report names it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Zones => "per-zone WMI node",
            Self::Wmi => "WMI lighting node",
            Self::UsbStrip => "USB strip (no WMI node on this chassis)",
        }
    }
}

pub fn transport() -> Option<Transport> {
    // The zone check goes to `light_bar_zones` directly, not through
    // `capabilities::get()`: the capability table asks `is_available()` while
    // it is still being built, and a `get()` from in there would re-enter the
    // cache that is filling it.
    if crate::hardware::light_bar_zones::is_available() {
        return Some(Transport::Zones);
    }
    if Path::new(DEVICE).exists() && crate::hardware::sysinfo::product_matches(LIGHT_BAR_MODELS) {
        return Some(Transport::Wmi);
    }
    if crate::hardware::magic_rgb::is_ring_available() {
        return Some(Transport::UsbStrip);
    }
    None
}

/// The bar's modes as this transport spells them. The numbering is the official
/// app's own mode table, one byte in the effect frame (`darfon::StripEffect`,
/// findings §22). What is written is narrower, see
/// [`predator_sense_protocol::darfon::StripEffect::shown`].
impl LightBarMode {
    /// The strip's id for this mode.
    pub fn strip_effect(self) -> predator_sense_protocol::darfon::StripEffect {
        use predator_sense_protocol::darfon::StripEffect;
        match self {
            Self::Static => StripEffect::Static,
            Self::Breathing => StripEffect::Breathing,
            Self::Neon => StripEffect::Neon,
            Self::Rainbow => StripEffect::Rainbow,
            Self::Wave => StripEffect::Wave,
            Self::Ripple => StripEffect::Ripple,
            Self::Scanner => StripEffect::Scanner,
            Self::Strobe => StripEffect::Strobe,
            Self::Snake => StripEffect::Snake,
            Self::SnakeRainbow => StripEffect::SnakeRainbow,
            Self::Lightning => StripEffect::Lightning,
            Self::Stack => StripEffect::Stack,
            Self::MotionPoint => StripEffect::MotionPoint,
            Self::ZoomIn => StripEffect::ZoomIn,
            Self::Off => StripEffect::Off,
        }
    }

    fn strip_light_for(state: &LightBarState) -> predator_sense_protocol::darfon::StripLight {
        match state.strip_select {
            STRIP_FRONT => predator_sense_protocol::darfon::StripLight::FrontStrip,
            STRIP_REAR => predator_sense_protocol::darfon::StripLight::RearBar,
            _ => predator_sense_protocol::darfon::StripLight::All,
        }
    }


}

/// Whether this machine has a Darfon node for both bars, which is what makes
/// the choice worth showing at all.
pub fn strip_has_two_chips() -> bool {
    transport() == Some(Transport::UsbStrip)
        && crate::hardware::magic_rgb::is_strip_chip_present(predator_sense_protocol::darfon::StripChip::Strip)
        && crate::hardware::magic_rgb::is_strip_chip_present(predator_sense_protocol::darfon::StripChip::Logo)
}

fn frame(state: &LightBarState) -> [u8; 16] {
    let mut f = [0u8; 16];
    f[0] = state.mode.wire_id();
    // A config written on the zone-node path can hold speed 0, which the WMI
    // path does not accept.
    f[1] = state.speed.clamp(SPEED_MIN, SPEED_MAX);
    f[2] = state.brightness;
    f[4] = 0x01;
    f[5] = state.red;
    f[6] = state.green;
    f[7] = state.blue;
    f[8] = TAIL_MARKER;
    f[9] = TARGET_LIGHT_BAR;
    f
}

/// The one place a light bar state reaches hardware. On a chassis with the
/// zone node every write goes there. The node itself sends method 20 and
/// then a per-zone method 6, so a bare method-20 frame from anywhere else
/// flattens the three zones to one colour; elsewhere it is the WMI frame as
/// before.
fn write_frame(state: &LightBarState) -> Result<(), String> {
    match transport() {
        Some(Transport::Zones) => crate::hardware::light_bar_zones::write(state),
        Some(Transport::Wmi) => write_wmi(&confined(state, is_static_only())),
        Some(Transport::UsbStrip) => write_strip(state),
        None => Err(no_bar_error()),
    }
}

/// What to say when this machine has no bar at all. The node named in the
/// message has to be the one actually looked for: a USB-strip chassis has no
/// `/dev/acer-gkbbl-0`, and a refusal naming it sends the next reader to the
/// wrong driver.
fn no_bar_error() -> String {
    if Path::new(DEVICE).exists() {
        tf("rgb_err_device_not_found", &[DEVICE])
    } else {
        t("magic_rgb_err_device_not_found").to_string()
    }
}

/// The USB strip's turn: four 9-byte feature reports per bar, 15 ms apart (the
/// vendor driver's own pacing), then the logo again where the write reached its
/// lamps. `speed` has no field in this grammar.
fn write_strip(state: &LightBarState) -> Result<(), String> {
    let light = LightBarMode::strip_light_for(state);
    then_logo(
        light,
        crate::config::load_app_config().magic_rgb_logo,
        || {
            crate::hardware::magic_rgb::set_strip(
                light,
                state.mode.strip_effect().shown(),
                state.brightness,
                state.red,
                state.green,
                state.blue,
            )
        },
        |logo| {
            crate::hardware::magic_rgb::set_logo(
                logo.effect,
                logo.brightness,
                logo.speed,
                (logo.red, logo.green, logo.blue),
            )
        },
    )
}

/// The rear bar and the lid logo are one lamp group (findings §34), so a bar
/// write that reaches it is followed by the saved logo. With no logo record the
/// bar keeps those lamps.
fn then_logo(
    light: predator_sense_protocol::darfon::StripLight,
    saved: Option<crate::config::MagicRgbLogoState>,
    bar: impl FnOnce() -> Result<(), String>,
    logo: impl FnOnce(&crate::config::MagicRgbLogoState) -> Result<(), String>,
) -> Result<(), String> {
    bar()?;
    match saved {
        Some(saved) if light.touches_logo() => logo(
            &crate::hardware::lighting_model::magic_logo_command(&saved),
        ),
        _ => Ok(()),
    }
}

fn write_wmi(state: &LightBarState) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .open(DEVICE)
        .map_err(|e| tf("rgb_err_open_device", &[DEVICE, &e.to_string()]))?;
    file.write_all(&frame(state))
        .map_err(|e| tf("rgb_err_write_device", &[DEVICE, &e.to_string()]))
}

/// `state` as it has to go on the wire.
///
/// `Off` becomes Static at zero brightness, because the mode id `0x00` is
/// *Static*, not Off: the firmware reports mode `0x00` after being sent
/// Static's `0xFF` while the bar is still visibly lit, so the "off" id
/// inherited from the Windows-derived mode tables blanks nothing here. See
/// [`blank`].
///
/// Everything that writes a saved state goes through this. It exists as one
/// function because it did not: [`unblank`] wrote the saved state raw, so a bar
/// the user had switched off came back at its last colour the first time the
/// idle watcher woke it.
fn on_wire(state: &LightBarState, transport: Transport) -> LightBarState {
    if state.mode == LightBarMode::Off {
        if transport == Transport::UsbStrip {
            // The strip's numbering has a real Off (byte `0x40`, the app
            // bundle's `MAG_OFF`), so it gets that rather than Static at zero
            // brightness. Zero brightness is
            // still carried with it: that is the frame measured to hold the
            // strip dark, and the device stores the brightness alongside the
            // effect.
            return LightBarState {
                brightness: 0,
                ..*state
            };
        }
        return LightBarState {
            mode: LightBarMode::Static,
            brightness: 0,
            ..*state
        };
    }
    *state
}

/// Applies `state`. `wake` first sends a Breathing frame: after the firmware
/// has been left in its "logical off" state (mode `Off`, or a fresh boot)
/// other modes are accepted but the strip stays dark until one Breathing
/// frame has gone through - the sequence Venator's `lightbar wake` uses.
pub fn apply(state: &LightBarState, wake: bool) -> Result<(), String> {
    let transport = transport().ok_or_else(no_bar_error)?;
    if state.mode == LightBarMode::Off {
        return write_frame(&on_wire(state, transport));
    }
    // The Breathing wake frame is a workaround for the single-colour node.
    // The zone node relights from brightness 0 directly: measured on the old
    // EC-window path first, and on its per-zone WMI path on a PH16-71 on
    // 2026-10-17 (Off to Static per zone, no wake frame). The strip needs no
    // wake either: it is a different controller, and its Off and Static
    // frames were seen to change the light directly on a PH18-73.
    // A static-only chassis gets no Breathing frame either: its effect ids are
    // unconfirmed, and the static frame was seen to light the bar directly.
    let needs_wake = !crate::hardware::capabilities::get().light_bar_zones
        && transport != Transport::UsbStrip
        && !is_static_only();
    if wake && needs_wake && state.mode != LightBarMode::Breathing && state.mode != LightBarMode::Off {
        write_frame(&LightBarState {
            mode: LightBarMode::Breathing,
            ..*state
        })?;
        thread::sleep(Duration::from_millis(300));
    }
    write_frame(state)
}

/// Whether this chassis's bar effects have to be shown as named-only, because
/// their appearance has not been seen on it.
///
/// `Lights::other_bar` already carries that meaning for the PH16-72's and
/// PH18-72's bar: the page names those effects and previews them
/// approximately instead of simulating the PH16-71's look. The USB strip gets
/// the same treatment: no animation has been watched on it.
pub fn effects_are_unseen(transport: Option<Transport>) -> bool {
    match transport {
        Some(Transport::UsbStrip) => true,
        Some(_) => has_extended_effects(),
        None => false,
    }
}

/// The modes the USB strip offers: no mode byte has been seen animating the
/// bar (findings §23), so a colour held and dark.
fn strip_modes() -> Vec<LightBarMode> {
    vec![LightBarMode::Static, LightBarMode::Off]
}

/// The state a blank writes.
///
/// On the WMI transports that is the saved mode at brightness 0, because the
/// "off" id inherited from the Windows tables does not blank anything there
/// (see [`blank`]). The strip has a real Off in its own numbering, and it is
/// the frame that stops the animation instead of only darkening it: a PH18-73
/// strip cycles from boot, and a dark-but-running strip still keeps the
/// controller moving.
fn blank_state(saved: LightBarState, transport: Transport) -> LightBarState {
    if transport == Transport::UsbStrip {
        // Blank is not a look the user chose a target for - it is the app
        // stopping the light it drives, at idle or on quit. The bar selection
        // picks which bar a colour or mode lands on; honouring it here would
        // leave the other bar animating behind a blanked one (§23: they are two
        // chips, so one Off frame does not reach both).
        return LightBarState {
            mode: LightBarMode::Off,
            brightness: 0,
            strip_select: STRIP_BOTH,
            ..saved
        };
    }
    LightBarState {
        brightness: 0,
        ..saved
    }
}

/// Blanks the bar without touching the saved state, so the idle watcher can
/// put back exactly what was showing.
///
/// Brightness 0 rather than mode `0x00`: that id is *Static*, not Off. The
/// firmware reports mode `0x00` after being sent Static's `0xFF` while the bar
/// is still visibly lit, so the "off" id inherited from the Windows-derived
/// mode tables does not blank anything on this firmware.
pub fn blank() -> Result<(), String> {
    let saved = crate::config::load_app_config()
        .light_bar
        .unwrap_or_default();
    blank_through(
        renderer(),
        &BLANKING,
        saved,
        transport().ok_or_else(no_bar_error)?,
        &mut write_frame,
    )
}

/// [`blank`] with its renderer, flag and writer passed in, for the tests.
fn blank_through(
    renderer: &LightingRenderer,
    blanking: &Blanking,
    saved: LightBarState,
    transport: Transport,
    write: &mut dyn FnMut(&LightBarState) -> Result<(), String>,
) -> Result<(), String> {
    // `Blanking::set` records the flag only after the write lands, which is
    // the rule this used to get wrong in both this module and keyboard_rgb.
    // The lighting renderer lets go of the bar first, so none of its frames
    // lands after the dark one.
    blanking.set(true, || {
        crate::hardware::blanking::blank_drawn(
            |blanked| renderer.set_blanked(Light::Bar, blanked),
            || write(&blank_state(saved, transport)),
        )
    })
}

/// True when the bar is currently blanked by the idle watcher.
pub fn is_blanked() -> bool {
    BLANKING.is_blanked()
}

/// Undoes [`blank`]. Blanking only zeroes brightness and leaves the mode
/// alone, so this is a single frame with no wake step - and therefore no
/// 300 ms sleep, which matters because the idle watcher calls it from the UI
/// thread the moment a key is pressed.
pub fn unblank() {
    let _ = unblank_checked();
}

/// At app exit, once the lighting renderer has stopped: shows `state`
/// (`lighting::exit_looks`), as the idle unblank when the idle timer has the
/// bar dark (`blanked`), else as a plain write.
pub fn show_at_exit(state: &LightBarState, blanked: bool) -> Result<(), String> {
    if blanked {
        unblank_through(
            renderer(),
            &BLANKING,
            *state,
            transport().ok_or_else(no_bar_error)?,
            &mut write_frame,
        )
    } else {
        apply(state, false)
    }
}

/// [`unblank`], with the failure returned.
fn unblank_checked() -> Result<(), String> {
    // The same fallback `blank` uses, as keyboard_rgb does in both. Returning
    // early here instead left the flag set after `blank` had darkened the bar
    // from the default, so on a machine with no saved light bar setting the
    // idle tick called this four times a second and the bar never relit.
    let saved = crate::config::load_app_config()
        .light_bar
        .unwrap_or_default();
    unblank_through(
        renderer(),
        &BLANKING,
        saved,
        transport().ok_or_else(no_bar_error)?,
        &mut write_frame,
    )
}

/// [`unblank_checked`] with its renderer, flag and writer passed in, for the tests.
/// The bar choice scopes a look the user is editing; it must not scope the idle
/// cycle. [`blank_state`] darkens every bar this app can reach, so the restore
/// addresses every bar it darkened - otherwise the one the user is not currently
/// editing stays off until they notice and re-apply it by hand.
fn both_bars(state: &LightBarState) -> LightBarState {
    LightBarState {
        strip_select: STRIP_BOTH,
        ..*state
    }
}

fn unblank_through(
    renderer: &LightingRenderer,
    blanking: &Blanking,
    saved: LightBarState,
    transport: Transport,
    write: &mut dyn FnMut(&LightBarState) -> Result<(), String>,
) -> Result<(), String> {
    // Through `on_wire`, not raw: a saved `Off` written literally relights the
    // bar, since its mode id does not blank this firmware. When the lighting
    // renderer draws the bar, its frame is the relight instead.
    blanking.set(false, || {
        crate::hardware::blanking::unblank_drawn(
            || renderer.unblank(Light::Bar),
            || write(&both_bars(&on_wire(&saved, transport))),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    mod through_the_renderer {
        use super::*;
        use crate::hardware::lighting_renderer::testing;
        use std::cell::RefCell;

        fn saved() -> LightBarState {
            LightBarState {
                mode: LightBarMode::Static,
                brightness: 70,
                ..LightBarState::default()
            }
        }

        #[test]
        fn blank_and_unblank_address_the_same_bars_when_a_look_targets_one() {
            use predator_sense_protocol::darfon::StripLight;
            let blanking = Blanking::new();
            let one_bar = LightBarState {
                strip_select: STRIP_REAR,
                ..saved()
            };
            let seen = RefCell::new(Vec::new());
            let mut write = |state: &LightBarState| {
                seen.borrow_mut().push(LightBarMode::strip_light_for(state));
                Ok(())
            };
            // Not a drawing renderer: when the renderer owns the bar, its frame
            // is the relight and this writer sees nothing - the neighbouring
            // cells show that split. Here the app writes, so both halves land.
            let idle = testing::renderer();
            assert!(
                blank_through(&idle, &blanking, one_bar, Transport::UsbStrip, &mut write).is_ok()
            );
            blanking.record(true);
            assert!(
                unblank_through(&idle, &blanking, one_bar, Transport::UsbStrip, &mut write).is_ok()
            );
            assert_eq!(
                *seen.borrow(),
                [StripLight::All, StripLight::All],
                "whatever blank darkened, unblank brings back"
            );
        }

        #[test]
        fn the_blank_lets_the_renderer_go_first_and_takes_it_back_on_a_failure() {
            let renderer = testing::drawing("test.time");
            let blanking = Blanking::new();
            let seen = RefCell::new(Vec::new());
            let result = blank_through(
                &renderer,
                &blanking,
                saved(),
                Transport::Wmi,
                &mut |state| {
                seen.borrow_mut()
                    .push((state.brightness, testing::blanked(&renderer, Light::Bar)));
                Ok(())
            });
            assert!(result.is_ok() && blanking.is_blanked());
            assert_eq!(
                *seen.borrow(),
                [(0, true)],
                "dark, with the renderer let go first"
            );
            let blanking = Blanking::new();
            renderer.set_blanked(Light::Bar, false);
            let failed =
                blank_through(&renderer, &blanking, saved(), Transport::Wmi, &mut |_| Err("EIO".into()));
            assert!(failed.is_err() && !blanking.is_blanked());
            assert!(
                !testing::blanked(&renderer, Light::Bar),
                "the renderer has it back"
            );
        }

        #[test]
        fn the_unblank_of_a_drawn_bar_is_the_renderers_frame_and_otherwise_the_record() {
            let renderer = testing::drawing("test.time");
            let blanking = Blanking::new();
            blanking.record(true);
            renderer.set_blanked(Light::Bar, true);
            let redraws = testing::redraws(&renderer, Light::Bar);
            let wrote = RefCell::new(Vec::new());
            let mut write = |state: &LightBarState| {
                wrote.borrow_mut().push(*state);
                Ok(())
            };
            assert!(unblank_through(&renderer, &blanking, saved(), Transport::Wmi, &mut write).is_ok());
            assert!(
                wrote.borrow().is_empty(),
                "the record is not written over the renderer"
            );
            assert!(!blanking.is_blanked());
            assert!(!testing::blanked(&renderer, Light::Bar));
            assert_eq!(testing::redraws(&renderer, Light::Bar), redraws + 1);
            // Nothing drawn: the record, as before.
            let idle = testing::renderer();
            blanking.record(true);
            assert!(unblank_through(&idle, &blanking, saved(), Transport::Wmi, &mut write).is_ok());
            assert_eq!(*wrote.borrow(), [saved()]);
        }
    }

    #[test]
    fn the_wmi_frame_keeps_speed_in_its_own_range() {
        let slowest_on_the_zone_node = LightBarState { speed: 0, ..LightBarState::default() };
        assert_eq!(frame(&slowest_on_the_zone_node)[1], SPEED_MIN);
        let too_fast = LightBarState { speed: 9, ..LightBarState::default() };
        assert_eq!(frame(&too_fast)[1], SPEED_MAX);
        let normal = LightBarState { speed: 3, ..LightBarState::default() };
        assert_eq!(frame(&normal)[1], 3);
    }

    #[test]
    fn off_goes_on_the_wire_as_static_at_zero_brightness() {
        let saved = LightBarState {
            mode: LightBarMode::Off,
            speed: 2,
            brightness: 90,
            red: 0x10,
            green: 0x20,
            blue: 0x30,
            ..Default::default()
        };
        let wire = on_wire(&saved, Transport::Wmi);
        assert_eq!(wire.mode, LightBarMode::Static, "Off's own id does not blank this firmware");
        assert_eq!(wire.brightness, 0, "zero brightness is what actually blanks it");
        // Everything else has to survive, so turning the bar back on restores
        // the colour the user chose rather than a default.
        assert_eq!((wire.speed, wire.red, wire.green, wire.blue), (2, 0x10, 0x20, 0x30));
    }

    #[test]
    fn every_other_mode_goes_on_the_wire_unchanged() {
        for mode in [
            LightBarMode::Static,
            LightBarMode::Breathing,
            LightBarMode::Neon,
            LightBarMode::Wave,
        ] {
            let state = LightBarState { mode, ..Default::default() };
            assert_eq!(on_wire(&state, Transport::Wmi), state, "{mode:?} must not be rewritten");
        }
    }

    #[test]
    fn an_off_state_on_the_wire_is_the_same_frame_blank_sends() {
        // `unblank()` restoring a saved `Off` must land on exactly what
        // `blank()` would have written, or the bar comes back lit.
        let saved = LightBarState { mode: LightBarMode::Off, ..Default::default() };
        let blanked = LightBarState { brightness: 0, ..saved };
        assert_eq!(frame(&on_wire(&saved, Transport::Wmi))[2], frame(&blanked)[2]);
        assert_eq!(frame(&on_wire(&saved, Transport::Wmi))[2], 0);
    }

    #[test]
    fn frame_matches_the_hardware_confirmed_layout() {
        let f = frame(&LightBarState {
            mode: LightBarMode::Breathing,
            speed: 3,
            brightness: 100,
            red: 0x80,
            green: 0x00,
            blue: 0xff,
            ..Default::default()
        });
        assert_eq!(
            f,
            [0x01, 0x03, 0x64, 0x00, 0x01, 0x80, 0x00, 0xff, 0x03, 0x02, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn blanking_uses_zero_brightness_not_the_off_mode_id() {
        // Mode 0x00 is Static on this firmware: it is what comes back after
        // sending 0xFF while the bar is still lit. Only brightness blanks.
        let f = frame(&LightBarState {
            brightness: 0,
            ..LightBarState::default()
        });
        assert_eq!(f[2], 0, "brightness byte must be zero to blank");
    }

    #[test]
    fn extended_effects_use_the_rear_device_wire_ids() {
        let ids: Vec<u8> = LightBarMode::EXTENDED.iter().map(|m| m.wire_id()).collect();
        assert_eq!(ids, vec![0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D]);
        // None of them collides with a mode the PH16-71 bar already has.
        for mode in LightBarMode::EXTENDED {
            assert!(!LightBarMode::ALL.iter().any(|m| m.wire_id() == mode.wire_id()));
        }
        assert!(!LightBarMode::SnakeRainbow.uses_color());
        assert!(LightBarMode::Snake.uses_color());
    }

    #[test]
    fn static_is_the_sparse_0xff_id_not_zero() {
        assert_eq!(LightBarMode::Static.wire_id(), 0xFF);
        assert_eq!(LightBarMode::Off.wire_id(), 0x00);
    }

    #[test]
    fn an_old_config_without_zone_fields_loads_as_single_colour() {
        let json = r#"{"mode":"Scanner","speed":3,"brightness":100,"red":255,"green":0,"blue":0}"#;
        let state: LightBarState = serde_json::from_str(json).expect("old shape must load");
        assert!(!state.per_zone);
        assert_eq!(state.zones, None);
        assert_eq!(state.direction, 1);
        assert_eq!(state.zone_colours(), [[255, 0, 0]; 3]);
    }

    #[test]
    fn zone_fields_round_trip_through_json() {
        let state = LightBarState {
            per_zone: true,
            zones: Some([[255, 0, 0], [0, 255, 0], [0, 0, 255]]),
            direction: 2,
            ..Default::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains(r#""zones":[[255,0,0],[0,255,0],[0,0,255]]"#), "{json}");
        let back: LightBarState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
    }

    #[test]
    fn zone_colours_follow_the_switch_not_the_stored_zones() {
        let mut state = LightBarState {
            red: 1, green: 2, blue: 3,
            zones: Some([[9, 9, 9], [8, 8, 8], [7, 7, 7]]),
            ..Default::default()
        };
        assert_eq!(state.zone_colours(), [[1, 2, 3]; 3], "switch off: single colour");
        state.per_zone = true;
        assert_eq!(state.zone_colours(), [[9, 9, 9], [8, 8, 8], [7, 7, 7]]);
        state.zones = None;
        assert_eq!(state.zone_colours(), [[1, 2, 3]; 3], "per-zone with nothing stored yet");
    }

    #[test]
    fn enabling_per_zone_fills_zones_only_the_first_time() {
        let mut state = LightBarState { red: 10, green: 20, blue: 30, ..Default::default() };
        state.enable_per_zone();
        assert!(state.per_zone);
        assert_eq!(state.zones, Some([[10, 20, 30]; 3]), "first time: no visible change");

        state.zones = Some([[1, 1, 1], [2, 2, 2], [3, 3, 3]]);
        state.per_zone = false;
        state.enable_per_zone();
        assert_eq!(state.zones, Some([[1, 1, 1], [2, 2, 2], [3, 3, 3]]), "user's zones kept");
    }

    #[test]
    fn only_wave_and_rainbow_take_a_direction() {
        let directional: Vec<_> = LightBarMode::ALL.into_iter().filter(|m| m.uses_direction()).collect();
        assert_eq!(directional, vec![LightBarMode::Rainbow, LightBarMode::Wave]);
    }

    #[test]
    fn mode_icons() {
        assert_eq!(LightBarMode::Static.icon_name(), "lighting-static-symbolic");
        assert_eq!(LightBarMode::Strobe.icon_name(), "lighting-strobe-symbolic");
        assert_eq!(LightBarMode::Snake.icon_name(), "lighting-scanner-symbolic");
    }

    // The USB strip of a PH18-73: a second bar transport, whose effects are
    // numbered per controller class rather than by the app's scenario enum.
    // Measured on that chassis on 2026-12-04, and transcribed from
    // `DarfonUSBController.dll` the same day.

    #[test]
    fn the_strip_has_a_real_off_so_it_is_not_rewritten_as_static() {
        // On the WMI transports mode `0x00` is Static, so Off has to be
        // rewritten to survive. The strip's numbering carries an Off of its
        // own (`MAG_OFF`), and rewriting it away is what left a PH18-73 strip
        // animating in the dark.
        let saved = LightBarState {
            mode: LightBarMode::Off,
            speed: 2,
            brightness: 90,
            ..Default::default()
        };
        let wire = on_wire(&saved, Transport::UsbStrip);
        assert_eq!(wire.mode, LightBarMode::Off, "the strip's own Off goes out");
        assert_eq!(wire.brightness, 0, "with the brightness the frame was measured at");
        assert_eq!(wire.speed, 2, "and nothing else touched");
        // The WMI answer for the same state is the old one.
        assert_eq!(on_wire(&saved, Transport::Wmi).mode, LightBarMode::Static);
        assert_eq!(on_wire(&saved, Transport::Zones).mode, LightBarMode::Static);
    }

    #[test]
    fn the_strip_blank_stops_the_animation_rather_than_darkening_it() {
        let saved = LightBarState {
            mode: LightBarMode::Wave,
            brightness: 70,
            ..Default::default()
        };
        let dark = blank_state(saved, Transport::UsbStrip);
        assert_eq!(dark.mode, LightBarMode::Off);
        assert_eq!(dark.brightness, 0);
        // A bar saved as Off is unblanked to exactly what blanking wrote.
        let off = LightBarState {
            mode: LightBarMode::Off,
            ..Default::default()
        };
        assert_eq!(
            on_wire(&off, Transport::UsbStrip),
            blank_state(off, Transport::UsbStrip)
        );
        assert_eq!(blank_state(saved, Transport::Wmi).mode, LightBarMode::Wave);
    }

    #[test]
    fn a_bar_state_written_before_the_split_parses_and_means_both_bars() {
        // The split added `strip_select`. A config written by an older build has
        // no such key, and it must not fail to parse (a failed parse runs on
        // defaults silently) nor change what the user had: no number means the
        // one bar the machine has, or both where there are two.
        let state: LightBarState = serde_json::from_str(
            r#"{"mode":"Static","speed":3,"brightness":100,
               "red":10,"green":20,"blue":30,"direction":2}"#,
        )
        .expect("an older config has to parse");
        assert_eq!(state.strip_select, STRIP_BOTH, "no stored number: both bars");
        assert_eq!(state.mode, LightBarMode::Static);
        assert_eq!(state.direction, 2, "the keys that were there are still read");
    }

    #[test]
    fn blanking_reaches_both_bars_even_when_a_look_was_addressed_to_one() {
        use predator_sense_protocol::darfon::StripLight;
        let saved = LightBarState {
            strip_select: STRIP_REAR,
            ..LightBarState::default()
        };
        assert_eq!(
            LightBarMode::strip_light_for(&saved),
            StripLight::RearBar,
            "the user's choice is honoured for a look"
        );
        assert_eq!(
            LightBarMode::strip_light_for(&blank_state(saved, Transport::UsbStrip)),
            StripLight::All,
            "but blanking stops the light the app drives, on both chips"
        );
    }

    #[test]
    fn the_pages_bar_choice_addresses_the_chip_the_measurement_named() {
        use predator_sense_protocol::darfon::{StripChip, StripLight};
        let state = |select: u8| LightBarState {
            strip_select: select,
            ..LightBarState::default()
        };
        assert_eq!(
            LightBarMode::strip_light_for(&state(STRIP_FRONT)).addresses(),
            &[(StripChip::Strip, 0x01)][..],
            "the front strip and hand rest: strip chip, zone 01 (findings §21)"
        );
        assert_eq!(
            LightBarMode::strip_light_for(&state(STRIP_REAR)).addresses(),
            &[(StripChip::Logo, 0x01)][..],
            "the rear bar: logo chip, its lamp zone - 0x5D is an effect selector that rainbows and ignores the colour (§34, superseding §23's reading)"
        );
        assert_eq!(
            LightBarMode::strip_light_for(&state(77)),
            StripLight::All,
            "a number this build did not write addresses both bars, as it always did"
        );
    }

    #[test]
    fn the_ph315_55_gets_the_bar_and_the_ph315_54_does_not() {
        use predator_sense_protocol::dmi::matches_model;
        assert!(matches_model("Predator PH315-55", LIGHT_BAR_MODELS));
        assert!(matches_model("Predator PH315-55", STATIC_ONLY_MODELS));
        // The owner's chassis and every near neighbour stay without a bar.
        for other in [
            "Predator PH315-54",
            "Predator PH315-53",
            "Predator PH315-52",
            "Predator PH315-55s",
            "Predator PH315-55X",
            "Predator PH315",
            "",
        ] {
            assert!(!matches_model(other, LIGHT_BAR_MODELS), "{other:?}");
            assert!(!matches_model(other, STATIC_ONLY_MODELS), "{other:?}");
        }
        // The static-only list is a subset of the bar list, and the
        // PH16-71 family keeps its full effect set.
        assert!(STATIC_ONLY_MODELS.iter().all(|m| LIGHT_BAR_MODELS.contains(m)));
        for m in ["PH16-71", "PH16-72", "PH18-72"] {
            assert!(!STATIC_ONLY_MODELS.contains(&m));
        }
    }

    #[test]
    fn a_static_only_chassis_writes_static_whatever_was_saved() {
        let base = LightBarState::default();
        for mode in LightBarMode::ALL.into_iter().chain(LightBarMode::EXTENDED) {
            let sent = confined(&LightBarState { mode, ..base }, true);
            let expected = if mode == LightBarMode::Off {
                LightBarMode::Off
            } else {
                LightBarMode::Static
            };
            assert_eq!(sent.mode, expected, "{mode:?}");
            assert_eq!(sent.single(), base.single());
            assert_eq!(sent.brightness, base.brightness);
            // Any other chassis is untouched.
            assert_eq!(confined(&LightBarState { mode, ..base }, false).mode, mode);
        }
    }

    #[test]
    fn the_ph315_55_static_frame_is_the_one_the_reporter_tested() {
        let state = LightBarState {
            mode: LightBarMode::Static,
            speed: 1,
            brightness: 100,
            red: 255,
            green: 0,
            blue: 0,
            ..LightBarState::default()
        };
        assert_eq!(
            frame(&state),
            [0xff, 0x01, 0x64, 0x00, 0x01, 0xff, 0x00, 0x00, 0x03, 0x02, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn the_strip_page_offers_static_and_off_only() {
        assert_eq!(strip_modes(), [LightBarMode::Static, LightBarMode::Off]);
        // A mode saved or set by a theme still goes out as a held colour.
        for mode in LightBarMode::ALL.into_iter().chain(LightBarMode::EXTENDED) {
            let expected = if mode == LightBarMode::Off {
                LightBarMode::Off
            } else {
                LightBarMode::Static
            };
            assert_eq!(mode.strip_effect().shown(), expected.strip_effect(), "{mode:?}");
        }
    }

    #[test]
    fn the_logo_is_written_again_after_the_bar_reaches_its_lamps() {
        use predator_sense_protocol::darfon::StripLight;
        let saved = crate::config::MagicRgbLogoState {
            effect: Some(crate::hardware::magic_rgb::LogoEffect::Static),
            brightness: 60,
            speed: 0,
            red: 1,
            green: 2,
            blue: 3,
        };
        let order = |light, saved| {
            let seen = std::cell::RefCell::new(Vec::new());
            then_logo(
                light,
                saved,
                || {
                    seen.borrow_mut().push("bar");
                    Ok(())
                },
                |_| {
                    seen.borrow_mut().push("logo");
                    Ok(())
                },
            )
            .unwrap();
            seen.into_inner()
        };
        assert_eq!(order(StripLight::All, Some(saved)), ["bar", "logo"]);
        assert_eq!(order(StripLight::RearBar, Some(saved)), ["bar", "logo"]);
        assert_eq!(order(StripLight::FrontStrip, Some(saved)), ["bar"]);
        assert_eq!(order(StripLight::All, None), ["bar"]);
    }

    #[test]
    fn the_strip_shows_its_effects_as_named_only() {
        // Accepted-and-echoed is not the same as watched. Only Static and Off
        // have been seen doing anything beyond holding the colour written; the
        // rest of the table is numbered from the official app, and the cycling
        // one earlier pass credited to Snake did not survive the corrected
        // window design (findings §23). So the page still must not run the
        // PH16-71's simulation of an animation nobody has seen here.
        assert!(effects_are_unseen(Some(Transport::UsbStrip)));
        assert!(!effects_are_unseen(None), "no bar, no claim about its effects");
    }

    #[test]
    fn the_strip_sends_the_watched_bytes_for_static_and_off() {
        // Watched on the machine: `0x00` holds one colour and `0x40` goes dark.
        assert_eq!(LightBarMode::Static.strip_effect().wire_id(), 0x00);
        assert_eq!(LightBarMode::Off.strip_effect().wire_id(), 0x40);
        // Corrected ids, from the official app's mode table and confirmed by a
        // frame the vendor itself sent on this class of machine
        // (`08 05 5d 05 64 08 01` - zone 5d, mode 08): Snake is 0x08, and
        // `0x57`/`0x58`/`0x5d` are zone numbers, not effects. Whether any of
        // them moves the light is a separate question, and §23's answer for
        // this chassis is "not seen": against a static control no mode byte
        // changed the luminance scatter, the channel travel or the lit
        // centroid, so `Snake` is `AppModeTable` provenance like the others.
        assert_eq!(LightBarMode::Snake.strip_effect().wire_id(), 0x08);
        assert_eq!(LightBarMode::Wave.strip_effect().wire_id(), 0x04);
        assert_eq!(LightBarMode::Ripple.strip_effect().wire_id(), 0x05);
        assert_eq!(LightBarMode::Breathing.strip_effect().wire_id(), 0x01);
        assert_eq!(LightBarMode::Rainbow.strip_effect().wire_id(), 0x03);
    }

    #[test]
    fn the_config_name_of_a_mode_resolves_to_the_same_strip_effect() {
        // The hotkey service replays from `config.json` by name while the page
        // holds the enum, so the two tables must not drift: whatever name the
        // GUI writes has to resolve to the effect the GUI would have sent.
        for mode in LightBarMode::ALL
            .into_iter()
            .chain(LightBarMode::EXTENDED)
            .collect::<Vec<_>>()
        {
            let name = serde_json::to_value(mode)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(
                predator_sense_protocol::darfon::effect_named(&name),
                Some(mode.strip_effect()),
                "{name} disagrees between the page and the login replay"
            );
        }
    }
}

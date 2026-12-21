use gtk4::prelude::*;
use gtk4::{self as gtk, gio, glib};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::rc::Rc;

use crate::config;
use crate::hardware::{rgb, sensors, setup};
use crate::tray::TrayManager;
use crate::ui::{
    ai_page, background, battery_page, dashboard_page, drivers_page, fan_control_page, fan_page,
    gpu_page, lighting_page, monitor_page, network_page, setup_page, temperatures_page,
    tools_page, usage_page,
};

/// How long a Settings slider rests before its value is saved to config.json.
const SLIDER_SAVE_DEBOUNCE_MS: u32 = 300;

thread_local! {
    /// The Settings sliders' debounced saves, each run at once by [`flush_pending_saves`].
    static PENDING_SAVES: RefCell<Vec<Rc<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

/// Saves a slider value still waiting out its debounce, now: at exit, so the
/// last drag is not lost, and before an import replaces config.json, so the
/// waiting save cannot land on top of the imported file afterwards.
pub fn flush_pending_saves() {
    let pending = PENDING_SAVES.with(|pending| pending.borrow().clone());
    for flush in pending {
        flush();
    }
}

thread_local! {
    static HOLD_GUARD: RefCell<Option<gio::ApplicationHoldGuard>> = const { RefCell::new(None) };
    static TRAY: RefCell<Option<TrayManager>> = const { RefCell::new(None) };
}

/// `GtkWindow:suspended`, GTK 4.12 and up: the compositor's own word for
/// "this window is not being shown", which covers minimized, fully obscured,
/// and on another workspace.
const SUSPENDED_PROPERTY: &str = "suspended";

pub fn build(app: &adw::Application) {
    crate::startup_mark("window build start");
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Predator Sense")
        // The actual mapped window ends up default_width+122 (fixed CSD/chrome
        // overhead) x max(default_height, ~1172 - the sidebar+dashboard
        // content's natural height floor, which default_height alone cannot
        // go below). Values picked so the window opens at a consistent
        // 1482x1172 every time - as close to the requested 1482x1126 as the
        // content's own minimum allows.
        .default_width(1360)
        .default_height(1172)
        .resizable(true)
        .decorated(true)
        .build();
    window.connect_map(|_| crate::startup_mark("window mapped"));
    window.add_css_class("main-window");

    // === TOP BAR (custom header) ===
    let header = gtk::HeaderBar::new();
    header.add_css_class("custom-headerbar");
    header.set_show_title_buttons(false); // We draw our own

    // Left: brand mark + PREDATOR
    let brand_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let brand_mark = gtk::DrawingArea::new();
    brand_mark.set_size_request(24, 24);
    brand_mark.set_draw_func(|_a, cr, w, h| draw_brand_mark(cr, w as f64, h as f64));
    let brand_text = gtk::Label::new(Some("PREDATOR"));
    brand_text.add_css_class("header-brand");
    brand_box.append(&brand_mark);
    brand_box.append(&brand_text);
    header.pack_start(&brand_box);

    // Center: PredatorSense
    let title_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let title_p = gtk::Label::new(Some("Predator"));
    title_p.add_css_class("header-title-label");
    let title_s = gtk::Label::new(Some("Sense"));
    title_s.add_css_class("header-title-sense");
    title_box.append(&title_p);
    title_box.append(&title_s);
    header.set_title_widget(Some(&title_box));

    // Right: icon buttons (settings, minimize, close) drawn as simple labels
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let btn_minimize = gtk::Button::with_label("—");
    btn_minimize.add_css_class("window-ctrl-btn");
    let win_c = window.clone();
    btn_minimize.connect_clicked(move |_| win_c.minimize());

    let btn_close = gtk::Button::with_label("✕");
    btn_close.add_css_class("window-ctrl-btn");
    let win_c2 = window.clone();
    let app_c = app.clone();
    btn_close.connect_clicked(move |_| {
        let cfg = config::load_app_config();
        if cfg.minimize_on_close {
            hide_to_tray(&win_c2, &app_c);
        } else {
            win_c2.close();
        }
    });

    controls.append(&btn_minimize);
    controls.append(&btn_close);
    header.pack_end(&controls);

    window.set_titlebar(Some(&header));

    // Check module status
    let module_status = setup::check_status();
    crate::startup_mark("module status checked");
    if matches!(
        module_status,
        setup::ModuleStatus::Ready | setup::ModuleStatus::AlternativeDriver
    ) {
        build_main_ui(app, &window);
    } else {
        build_with_setup(app, &window, &header);
    }
    crate::startup_mark("window content built");

    // The compositor knows when the window stops being looked at - minimized,
    // fully covered, on another workspace - and nothing else here does: a
    // minimized window stays mapped, and its widgets with it, so every guard
    // written as `is_mapped()` keeps saying yes to a window nobody can see.
    //
    // Reached through the property rather than `is_suspended()`, which needs
    // the crate's `v4_12` feature: raising the compile-time API level surfaces
    // a dozen unrelated deprecations across this crate, and this way a runtime
    // GTK older than 4.12 just keeps the previous behaviour instead of
    // panicking on a property that is not there.
    if window.find_property(SUSPENDED_PROPERTY).is_some() {
        window.connect_notify_local(Some(SUSPENDED_PROPERTY), |window, _| {
            crate::app_state::set_window_suspended(window.property::<bool>(SUSPENDED_PROPERTY));
        });
    }
    sync_window_suspended(&window);

    // Live app-wide recolor by active power profile (Quiet/Balanced/
    // Performance/Turbo, each its own color - see `brand_theme.rs`):
    // applied once immediately, so a mode already active before this
    // launch is reflected right away and not just on the next change, then
    // reconciled every couple seconds after - same poll-and-reconcile shape
    // `fan_page.rs`'s own card highlighting already uses, just for the
    // whole app's theme instead of one page's cards. A dedicated timer here
    // rather than piggybacked on `fan_page.rs`'s own: that one only exists
    // once Mode has been opened at least once, and a profile change from
    // anywhere else (the AI assistant, GameSync, the physical mode key)
    // has to recolor the app even if the user never opens that page.
    {
        let window_c = window.clone();
        // Tracks the real active profile *and* the "keep default color"
        // setting together: either one changing has to re-apply the theme
        // right away, not just a profile switch - flipping the setting in
        // Settings with the mode unchanged must revert (or restore) the
        // color immediately, not silently wait for the next mode change to
        // take effect.
        type ThemeState = (Option<crate::hardware::profile::PowerProfile>, bool);
        let last_state: Rc<Cell<ThemeState>> = Rc::new(Cell::new((None, false)));
        let apply_if_changed = move || {
            let now = crate::hardware::profile::get_current_profile();
            let keep_default = config::load_app_config_cached().keep_default_theme_color;
            let state = (now, keep_default);
            if state != last_state.get() {
                last_state.set(state);
                crate::apply_active_profile_theme(if keep_default { None } else { now });
                // The CSS reload above already recolors every `@cyan`-using
                // widget on its own (GTK re-styles reactively); this is only
                // for the hand-drawn Cairo chrome (sidebar highlight, the
                // Mode cards' own accent, gauges) that reads
                // `brand_theme::accent()` directly and needs an explicit
                // nudge to actually repaint with the new value.
                queue_draw_recursive(window_c.upcast_ref());
            }
        };
        apply_if_changed();
        // Only while the window is on screen: reading the mode is a WMI call
        // and a sweep of every cpufreq policy, and a colour nobody can see
        // can wait. Coming back from the tray maps the window again, and
        // coming back from minimized ends its suspension; both catch up at
        // once instead of on the next tick.
        let apply_if_changed: Rc<dyn Fn()> = Rc::new(apply_if_changed);
        {
            let apply = apply_if_changed.clone();
            window.connect_map(move |_| apply());
        }
        if window.find_property(SUSPENDED_PROPERTY).is_some() {
            let apply = apply_if_changed.clone();
            window.connect_notify_local(Some(SUSPENDED_PROPERTY), move |window, _| {
                if !window.property::<bool>(SUSPENDED_PROPERTY) {
                    apply();
                }
            });
        }
        glib::timeout_add_seconds_local(2, move || {
            // A switch or calibration in progress passes through modes
            // nobody chose; the next tick shows where it ended.
            if crate::app_state::is_window_visible()
                && !crate::hardware::profile::apply_in_flight()
            {
                apply_if_changed();
            }
            glib::ControlFlow::Continue
        });
    }

    // Handle ALL close events (native X button, our custom button, Alt+F4, etc.)
    let app_clone = app.clone();
    window.connect_close_request(move |win| {
        let cfg = config::load_app_config();
        eprintln!("[close] minimize_on_close={}", cfg.minimize_on_close);
        if cfg.minimize_on_close {
            hide_to_tray(win, &app_clone);
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });

    // Opens maximized every time: fixed pixel dimensions (the sidebar and
    // several cards among them - see the width fixes nearby) were sized
    // against Portuguese/English text, and a language with longer words
    // (Russian, German) can need more room than a small window leaves.
    // Maximized gives every language the most space the screen has, rather
    // than papering over the same layouts at one fixed default size.
    window.maximize();
    window.present();
    crate::startup_mark("window present called");
}

/// The power source and "Pause animations on battery", for the lighting
/// renderer: on battery with the setting on, app-drawn looks hold their frame.
/// Reading the supply is a couple of small sysfs reads, as the power policy's
/// own tick makes. The Lighting page's switch calls it too, so the setting
/// applies at once.
pub(crate) fn sync_renderer_battery(cfg: &config::AppConfig) {
    let on_battery = crate::hardware::power_profile::ac_online() == Some(false);
    crate::hardware::lighting_renderer::renderer()
        .set_battery(on_battery, cfg.pause_animations_on_battery);
}

/// `GtkSettings:gtk-interface-reduced-motion`, GTK 4.20 and up: a
/// `GtkReducedMotion`, whose `REDUCE` (nick "reduce", value 1) asks for less
/// motion.
const REDUCED_MOTION_PROPERTY: &str = "gtk-interface-reduced-motion";

/// `GtkSettings:gtk-interface-contrast`, GTK 4.20 and up: a
/// `GtkInterfaceContrast`, whose `MORE` (nick "more", value 2) asks for high
/// contrast; 0 is "unsupported" and 1 "no preference".
const CONTRAST_PROPERTY: &str = "gtk-interface-contrast";

/// The nick of `settings`' enum property `name`, looked up by name, as
/// `suspended` is above, so an older GTK (the build targets 4.10) reads no
/// preference: `None` without the property.
fn setting_nick(settings: &gtk::Settings, name: &str) -> Option<String> {
    settings.find_property(name)?;
    let value = settings.property_value(name);
    glib::EnumValue::from_value(&value).map(|(_, v)| v.nick().to_string())
}

/// Whether the desktop asks for less motion. A missing property is off.
fn reduced_motion(settings: &gtk::Settings) -> bool {
    setting_nick(settings, REDUCED_MOTION_PROPERTY).is_some_and(|nick| nick == "reduce")
}

/// Whether the desktop asks for high contrast. A missing property is off.
fn high_contrast(settings: &gtk::Settings) -> bool {
    setting_nick(settings, CONTRAST_PROPERTY).is_some_and(|nick| nick == "more")
}

thread_local! {
    /// The desktop's reduced-motion preference as last read, for the Lighting page's
    /// preview, which asks it on every frame.
    static REDUCED_MOTION: Cell<bool> = const { Cell::new(false) };
    /// The desktop's high-contrast preference as last read, for the Lighting page's own
    /// drawing.
    static HIGH_CONTRAST: Cell<bool> = const { Cell::new(false) };
}

/// Whether the desktop asks for less motion, as last read (`follow_motion_and_contrast`):
/// the Lighting page's preview and theme cards then hold still, and the lights run at half
/// speed with their busiest looks swapped.
pub fn reduced_motion_now() -> bool {
    REDUCED_MOTION.with(Cell::get)
}

/// Whether the desktop asks for high contrast, as last read: the Lighting page's drawing
/// (key outlines and legends, colour dots) keeps its contrast.
pub fn high_contrast_now() -> bool {
    HIGH_CONTRAST.with(Cell::get)
}

/// Hands the desktop's reduced-motion and contrast preferences to the lighting and the
/// Lighting page, now and whenever they change.
fn follow_motion_and_contrast() {
    let Some(settings) = gtk::Settings::default() else {
        return;
    };
    let motion = |settings: &gtk::Settings, changed: bool| {
        let reduced = reduced_motion(settings);
        REDUCED_MOTION.with(|cell| cell.set(reduced));
        crate::hardware::lighting::set_reduced_motion(reduced);
        if changed {
            crate::ui::lighting_page::motion_preference_changed();
        }
    };
    motion(&settings, false);
    if settings.find_property(REDUCED_MOTION_PROPERTY).is_some() {
        settings.connect_notify_local(Some(REDUCED_MOTION_PROPERTY), move |settings, _| {
            motion(settings, true)
        });
    }
    HIGH_CONTRAST.with(|cell| cell.set(high_contrast(&settings)));
    if settings.find_property(CONTRAST_PROPERTY).is_some() {
        settings.connect_notify_local(Some(CONTRAST_PROPERTY), |settings, _| {
            HIGH_CONTRAST.with(|cell| cell.set(high_contrast(settings)));
            crate::ui::lighting_page::contrast_preference_changed();
        });
    }
}

/// Reads the compositor's current answer into the shared flag.
///
/// Called again after presenting the window, because presenting is a request
/// and not a guarantee: on Wayland the compositor can decline to restore a
/// minimized window, and then the property never changes, so no notification
/// arrives to correct anything. Assuming the window came back would start every
/// animation up again behind a window that is still minimized, which is the
/// exact cost the guards exist to avoid.
pub fn sync_window_suspended(window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    if window.find_property(SUSPENDED_PROPERTY).is_some() {
        crate::app_state::set_window_suspended(window.property::<bool>(SUSPENDED_PROPERTY));
    }
}

/// Esconde a janela e garante que o tray helper está rodando.
/// Unifica o comportamento do botão ✕ custom e do close request do WM.
/// Starts the app with no window on screen: the timers that do the real work
/// run either way, and the window is built only so activating later is
/// instant. Same path the tray uses, so there is one definition of "running
/// without a window".
pub fn start_in_background(app: &adw::Application) {
    if let Some(window) = app.active_window() {
        hide_to_tray(&window, app);
    }
}

/// Logs a switch that failed, once it ends, for a caller that does not wait
/// for it.
fn log_switch_failure(
    what: &'static str,
    switching: std::sync::mpsc::Receiver<Result<(), String>>,
) {
    background::run(
        move || crate::hardware::profile::wait_for(switching),
        move |result| {
            if let Err(e) = result {
                crate::hardware::applog::error(&format!("{what}: profile switch failed: {e}"));
            }
        },
    );
}

fn hide_to_tray<W: IsA<gtk::Widget>>(win: &W, app: &adw::Application) {
    crate::app_state::set_window_visible(false);
    win.set_visible(false);
    // Mantém app viva enquanto estiver no tray
    HOLD_GUARD.with(|g| {
        if g.borrow().is_none() {
            *g.borrow_mut() = Some(app.hold());
        }
    });
    // Garante tray rodando (reinicia se morreu)
    TRAY.with(|t| {
        let mut tray = t.borrow_mut();
        let need_start = match tray.as_ref() {
            Some(tm) => !tm.started,
            None => true,
        };
        if need_start {
            let mut tm = TrayManager::new();
            tm.start();
            *tray = Some(tm);
        } else if let Some(tm) = tray.as_mut() {
            // Revalida: o processo pode ter morrido; start() é idempotente e re-spawna se preciso.
            tm.start();
        }
    });
    eprintln!("[close] janela escondida, tray iniciado");
}

fn build_with_setup(
    app: &adw::Application,
    window: &gtk::ApplicationWindow,
    _header: &gtk::HeaderBar,
) {
    let main_stack = gtk::Stack::new();
    main_stack.set_transition_type(gtk::StackTransitionType::SlideLeft);
    let app_c = app.clone();
    let window_c = window.clone();
    let main_stack_c = main_stack.clone();
    let on_complete: Rc<dyn Fn()> = Rc::new(move || {
        let main_ui = build_main_content(&app_c, &window_c);
        main_stack_c.add_named(&main_ui, Some("main"));
        main_stack_c.set_visible_child_name("main");
    });
    let setup = setup_page::build(on_complete);
    main_stack.add_named(&setup, Some("setup"));
    window.set_child(Some(&crate::ui::toasts::host(&main_stack)));
}

fn build_main_ui(app: &adw::Application, window: &gtk::ApplicationWindow) {
    let main_content = build_main_content(app, window);

    // Background watcher: critical-temperature alerts + auto power profile.
    // Runs every 5s regardless of window visibility (works in the tray too).
    {
        let cfg = config::load_app_config();
        // First, before anything below can log: this is what opens the log at
        // all, so every startup line emitted ahead of it was written into a
        // switched-off logger and lost - including the one that says which
        // mode-key cycles the power policy came up with.
        crate::hardware::applog::set_enabled(cfg.debug_logging);
        // Whether the keyboard animations are drawn by the app, and why not when they are
        // not (issue #76): the id and DMI it read are in the line.
        crate::hardware::magic_rgb::log_software_animation_status();
        crate::hardware::alerts::set_enabled(cfg.temp_alerts);
        crate::hardware::alerts::set_threshold_c(cfg.temp_alert_c);
        crate::hardware::power_profile::set_action(cfg.power_source_action());
        crate::hardware::power_profile::set_target_profiles(cfg.profile_ac, cfg.profile_battery);
        crate::hardware::power_profile::set_auto_eco(cfg.auto_eco_enabled, cfg.auto_eco_threshold);
        // The same lists the mode key uses are what a power-source change
        // moves between, so the policy needs them too, not just the driver.
        crate::hardware::power_profile::set_cycles(&cfg.mode_cycle_ac, &cfg.mode_cycle_battery);
        // The lighting renderer's inputs that come from the desktop and the
        // power supply: before anything is shown, and kept up to date below.
        sync_renderer_battery(&cfg);
        follow_motion_and_contrast();

        // The cycles live in the kernel module, which forgets them on every
        // reload and every boot, so they are pushed back on each start.
        {
            let ac = cfg.mode_cycle_ac.clone();
            let battery = cfg.mode_cycle_battery.clone();
            background::run(
                move || crate::hardware::profile::push_mode_cycles(&ac, &battery),
                |result| {
                    if let Err(error) = result {
                        crate::hardware::applog::error(&format!(
                            "startup: mode-key cycle not installed: {error}"
                        ));
                    }
                },
            );
        }

        // Startup mode. Applied once, off-thread: the firmware picks its own
        // index on every power cycle, so without this the machine comes back
        // wherever the EC left it rather than where the user actually wants to
        // start. Chosen the way arriving on the current power source would
        // choose it when that rule is on, so starting unplugged lands where an
        // unplug would, and the battery rules agree with it before the first
        // tick asks them (power_profile::startup_mode, which reads the settings
        // pushed just above). Applied through the startup variant, which does
        // not rewrite a firmware mode that is already there: the EC flashes the
        // light bar for every write of it, so an unchanged write is a flash
        // after every login.
        {
            let default_mode = cfg
                .mode_default
                .as_deref()
                .and_then(crate::hardware::profile::PowerProfile::from_id);
            background::run(
                move || match crate::hardware::power_profile::startup_mode(default_mode) {
                    Some(mode) => crate::hardware::profile::set_profile_at_startup(mode),
                    None => Ok(()),
                },
                |result| {
                    if let Err(error) = result {
                        crate::hardware::applog::error(&format!(
                            "startup: startup mode not applied: {error}"
                        ));
                    }
                },
            );
        }
        crate::hardware::profile::set_manage_cpu_power(cfg.manage_cpu_power);
        crate::hardware::game_sync::set_enabled(cfg.game_sync_enabled);

        // Fan Control page (ui::fan_control_page): CoolBoost used to only
        // ever be written straight to the EC with nothing remembering the
        // choice, so closing Predator Sense (or a reboot resetting the EC)
        // silently dropped it - reapply it here on every start. Off the GTK
        // thread since each helper write costs roughly 150ms and can trigger
        // a polkit prompt.
        //
        // This used to also reapply `cfg.fan_mode` straight to the EC here,
        // which raced the reconciler tick below: instrumentation on
        // 2026-09-15 caught exactly that disagreeing inside one startup
        // sequence, `set_fan_mode(Auto)` handing the fans to the firmware and
        // the curve taking them back a few seconds later. The reconciler
        // already applies whichever plan is bound to the active mode on its
        // first tick, so there is nothing left for startup to do here.
        let coolboost_enabled = cfg.coolboost_enabled;
        // This supersedes the narrower guard merged upstream as #73, which
        // skipped the preset only while `fan_auto_curve_enabled` was set. The
        // reconciler owns the fans under every plan, not just the curve, so
        // there is no case left where startup should write them.
        // Gated on `coolboost`, not `ec`: on a model without the WMI attribute
        // whose EC is not known to keep CoolBoost at 0x10, a saved `true`
        // would rewrite an unknown EC byte on every start (issue #103). A failure is logged, since a
        // silently dropped re-apply left nothing to go on.
        if crate::hardware::capabilities::get().coolboost && coolboost_enabled {
            background::run(
                move || {
                    if let Err(e) = crate::hardware::fan::set_coolboost(true) {
                        crate::hardware::applog::error(&format!(
                            "startup: CoolBoost not reapplied: {e}"
                        ));
                    }
                },
                |()| {},
            );
        }

        // The lighting's one-time migration, then its restore, at once: neither waits for
        // the firmware's backlight timeout read below.
        //
        // Lighting has the same "forgot on power cycle" gap: neither the Chicony USB
        // keyboard nor the WMI channel (the chassis light bar on the PH16-71 generation)
        // remembers anything across a reboot, and the hotkey service only replays the
        // ENEK5130 HID path. Restored after the migration, since what it applies is the
        // active mode's lighting. The Chicony write goes through its hidraw node, or the
        // same privileged helper session the fan-mode reapply above already opened.
        // `wake: true` - after a power cycle the light bar's firmware needs one Breathing
        // frame before any other mode becomes visible. What it wrote is recorded back
        // here, on this thread, where every save of config.json happens. An unreadable
        // config.json runs on defaults and is neither migrated nor saved over.
        crate::hardware::lighting::migrate_at_startup();
        background::run(
            || crate::hardware::lighting::restore_saved(true, "startup"),
            |()| crate::hardware::lighting::record_written(),
        );

        // Idle-off covers the keyboard and the light bar as one feature, and
        // it has to start with the app even when the user never opens the
        // Lighting page - pages here are built lazily, and doing this only in
        // the page meant a machine with the firmware timeout already on never
        // blanked its bar. The firmware timeout is read for the idle settings'
        // one-time migration (`AppConfig::migrate_idle_once`).
        background::run(
            || crate::hardware::extras::get_backlight_timeout(),
            |firmware_enabled| {
                // Only take this feature over on a machine whose lighting this
                // app can actually blank. The two writes below are otherwise a
                // one-way trade: the firmware timeout goes off, and the timer
                // meant to replace it declines to blank anything, leaving the
                // backlight lit for good on a chassis that was working fine.
                let can_blank_keyboard = crate::hardware::capabilities::get().keyboard_rgb;
                let can_blank_bar = crate::hardware::capabilities::get().light_bar;
                // The PT14-51's 766D keyboard is blanked by the app too, with a dark per-key
                // frame (issue #76). It has no firmware timeout to take over, so this only
                // lets the idle watcher start for it.
                let can_blank_sunrex = crate::hardware::magic_rgb::software_animation_keyboard();
                if !can_blank_keyboard && !can_blank_bar && !can_blank_sunrex {
                    return;
                }
                // Inheriting the old single light-bar flag, or the firmware timeout,
                // the first time this runs, and only then. On this thread, after the
                // lighting's migration above was saved, so neither loses the other's
                // marker.
                let cfg = crate::config::migrate_idle_at_startup(firmware_enabled);
                if cfg.idle_enabled {
                    // The WMI backlight timeout. Written only where the app
                    // blanks the keyboard itself (the 24-bit Chicony path),
                    // and there it does not govern the keyboard: it
                    // round-trips, and the backlight still blanked at ~30 s
                    // with it read back as off. Left as it
                    // was. The timer that does govern this keyboard is the
                    // Chicony controller's own, which the startup restore
                    // switches off (`keyboard_rgb::apply_keyboard_idle`).
                    if firmware_enabled && cfg.idle_keyboard_enabled && can_blank_keyboard {
                        let _ = crate::hardware::extras::set_backlight_timeout(false);
                    }
                    crate::hardware::idle::start();
                    crate::hardware::idle::mark_active();
                }
            },
        );

        // Reacting to the power mode changing, from any source: this app, the
        // mode key handled inside the kernel, the desktop's power menu, the
        // battery rules.
        //
        // Driven by the driver rather than by a timer. `facer` calls
        // `sysfs_notify` on the thermal profile attribute whenever the index
        // moves, so this waits on the file and acts as it happens. The five
        // second tick below still calls the same closure as a backstop, which
        // is what keeps this working on an older module that does not notify,
        // and what covers a change no notification arrives for.
        //
        // Polling was not merely slower, it lost changes: a mode held for less
        // than one interval was never applied at all, so cycling the key
        // quickly left intermediate modes displayed but never configured.
        let last_mode: Rc<std::cell::RefCell<Option<crate::hardware::profile::PowerProfile>>> =
            Rc::new(std::cell::RefCell::new(crate::hardware::profile::get_current_profile()));
        let notify_app = app.clone();
        let notify_app_for_alerts = app.clone();
        let react_to_mode: Rc<dyn Fn()> = Rc::new({
            let last_mode = last_mode.clone();
            move || {
                // Nothing in here may act while a switch is part-way through. A
                // profile is applied off-thread in several steps, and with the
                // desktop-indicator sync on one of those steps deliberately
                // puts the firmware on a different index for a few milliseconds
                // before this app writes its own (see hardware::ppd). Acting on
                // that would mean remembering the wrong mode, applying its
                // lighting and announcing it. Leaving `last_mode` alone means
                // the next call sees the settled mode and acts once.
                if crate::hardware::profile::apply_in_flight() {
                    return;
                }
                let Some(now) = crate::hardware::profile::get_current_profile() else {
                    return;
                };
                let previous = *last_mode.borrow();
                if previous.map(|previous| previous == now).unwrap_or(false) {
                    return;
                }
                *last_mode.borrow_mut() = Some(now);

                // The mode key moves the firmware index and nothing else - see
                // profile::completion_target. Applying the rest of the mode
                // here is what stops the power policy from reading a half-moved
                // machine as "in no mode at all" and overwriting the user's
                // choice, and what makes a keyed Eco actually save power rather
                // than only relabelling itself. A no-op for a change this app
                // made itself.
                if let Some(target) = crate::hardware::profile::completion_target(
                    now,
                    crate::hardware::profile::coherent_profile(),
                ) {
                    crate::hardware::applog::info(&format!(
                        "mode changed outside the app to {}; applying the rest of that mode",
                        target.to_id()
                    ));
                    if let Err(error) = crate::hardware::profile::set_profile(target) {
                        crate::hardware::applog::error(&format!(
                            "mode {} not completed: {error}",
                            target.to_id()
                        ));
                    }
                }

                // Every source lands here, so one call covers them all.
                crate::hardware::notify::mode_changed(
                    &notify_app,
                    previous.map(|p| p.label().to_string()).as_deref(),
                    now.label(),
                    config::load_app_config().notify_mode_changes,
                );
                crate::ui::lighting_page::apply_lighting_for_mode(now);
            }
        });

        // Two event sources, because neither sees every change. Measured with
        // the app stopped so nothing else could react:
        //
        //   writing the acer-wmi attribute  -> notifies it, NOT platform_profile
        //   writing platform_profile        -> notifies it, NOT the acer attribute
        //
        // The first is this app's own writes and the mode key, which the
        // driver handles in-kernel. The second is anything going through the
        // standard interface, which is how the desktop's power menu changes the
        // mode. Watching only one of them leaves the other on the one minute
        // backstop, so both are watched and the closure is idempotent anyway.
        //
        // `platform_profile` is also the portable half: it exists on any
        // machine with a platform profile driver, including one running a
        // module without the `sysfs_notify` this fork adds.
        //
        // Both also keep the remembered firmware index current (see
        // thermal_profile::current), which is what lets the timers below ask
        // for the mode without a WMI read each time.
        // A switch made by this app ends while the watcher sits it out: the
        // check runs again the moment the last one ends.
        crate::hardware::profile::on_switch_settled(react_to_mode.clone());
        let mut watched = Vec::new();
        let index_path = crate::hardware::thermal_profile::index_path();
        for path in [
            index_path.clone(),
            std::path::PathBuf::from("/sys/firmware/acpi/platform_profile"),
        ] {
            let is_index = path == index_path;
            match std::fs::File::open(&path) {
                Ok(file) => {
                    use std::io::{Read, Seek};
                    use std::os::unix::io::AsRawFd;
                    let fd = file.as_raw_fd();
                    let react = react_to_mode.clone();
                    let mut file = file;
                    glib::unix_fd_add_local(fd, glib::IOCondition::PRI, move |_, _| {
                        // A sysfs attribute re-arms its notification only once
                        // the new value has been read, so this read is required
                        // rather than informational: without it the source would
                        // fire continuously. `file` is owned by this closure,
                        // which is also what keeps the descriptor alive.
                        let mut value = String::new();
                        let _ = file.rewind();
                        let _ = file.read_to_string(&mut value);
                        // The index attribute's own value is the new index, so
                        // it is recorded as read. platform_profile names a
                        // profile, not an index, so the index is read once by
                        // whoever asks next.
                        if is_index {
                            crate::hardware::thermal_profile::observed(&value);
                        } else {
                            crate::hardware::thermal_profile::forget();
                        }
                        react();
                        glib::ControlFlow::Continue
                    });
                    watched.push(path.display().to_string());
                }
                Err(error) => {
                    crate::hardware::applog::info(&format!(
                        "not watching {} ({error}); changes made through it wait for the one minute backstop",
                        path.display()
                    ));
                }
            }
        }
        if watched.is_empty() {
            crate::hardware::applog::info(
                "no mode attribute to wait on; mode changes are seen within a minute",
            );
        } else {
            crate::hardware::applog::info(&format!(
                "mode changes are event-driven on {}; the firmware index is re-read every minute as a backstop",
                watched.join(" and ")
            ));
        }

        // Reinstalling the mode-key cycles the driver forgot.
        //
        // Startup pushes them once, but the cycles live only in the kernel
        // module and it creates both attributes empty. Every module reload
        // after that - `--reload-module`, and the DKMS rebuild that follows a
        // kernel upgrade - wipes them with nothing watching, so the mode key
        // quietly reverts to the driver's own ladder until the app restarts.
        //
        // Reading the two attributes is a pair of small sysfs reads, cheap
        // enough for this tick. The *push* is a privileged helper call, so it
        // is rate-limited by the same rule the fan reconciler uses: retry
        // freely at first, then back off, because an unreachable helper spawns
        // a fresh pkexec per attempt and that is an authentication dialog the
        // user never asked for.
        // Shared with the completion callback, which is what moves the
        // counter: only a push that actually succeeded clears it, and anything
        // else must raise it, or the back-off never engages.
        let cycle_failures = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let cycle_ticks = std::cell::Cell::new(u32::MAX / 2);
        let cycle_pending = std::rc::Rc::new(std::cell::Cell::new(false));
        glib::timeout_add_seconds_local(5, move || {
            // Off, the alerts read nothing: the GPU temperature is a driver
            // call, not worth making for a check that will not look at it.
            if crate::hardware::alerts::is_enabled() {
                let (cpu, gpu) = sensors::read_critical_temps();
                crate::hardware::alerts::check(&notify_app_for_alerts, cpu, gpu);
            }

            react_to_mode();
            crate::hardware::power_profile::check();
            sync_renderer_battery(&crate::config::load_app_config_cached());
            crate::ui::lighting_page::check_bar_lost();

            cycle_ticks.set(cycle_ticks.get().saturating_add(1));
            if !cycle_pending.get() {
                // Cached: this runs every five seconds and only needs the two
                // cycle lists, which change when the user edits them.
                let cfg = crate::config::load_app_config_cached();
                if let Some((kernel_ac, kernel_battery)) =
                    crate::hardware::profile::read_mode_cycles()
                {
                    if crate::hardware::profile::mode_cycles_lost(
                        &kernel_ac,
                        &kernel_battery,
                        &cfg.mode_cycle_ac,
                        &cfg.mode_cycle_battery,
                    ) && crate::hardware::fan::may_attempt_write(
                        cycle_failures.get(),
                        cycle_ticks.get(),
                    ) {
                        cycle_ticks.set(0);
                        cycle_pending.set(true);
                        let ac = cfg.mode_cycle_ac.clone();
                        let battery = cfg.mode_cycle_battery.clone();
                        let done = cycle_pending.clone();
                        let failures = cycle_failures.clone();
                        background::run(
                            move || crate::hardware::profile::push_mode_cycles(&ac, &battery),
                            move |result: Result<(), String>| {
                                done.set(false);
                                match result {
                                    Ok(()) => {
                                        failures.set(0);
                                        crate::hardware::applog::info(
                                            "mode-key cycles reinstalled after a module reload",
                                        );
                                    }
                                    Err(error) => {
                                        failures.set(failures.get().saturating_add(1));
                                        crate::hardware::applog::error(&format!(
                                            "mode-key cycles not reinstalled: {error}"
                                        ));
                                    }
                                }
                            },
                        );
                    }
                }
            }

            glib::ControlFlow::Continue
        });

        // Idle blanking for both devices while the app's idle is on.
        //
        // The keyboard's controller has a timer of its own, but it only
        // watches presses on its own keys - it cannot see the mouse - and it
        // runs on its own clock, so with both timers running the two devices
        // went dark apart and mouse movement woke only the bar. That timer is
        // kept off while the app runs, so this tick is the only
        // thing that blanks the keyboard, when
        // `keyboard_rgb::keyboard_idle_mode` says App. With idle off, or the
        // keyboard's own switch off, nothing does. The bar is always this
        // tick's.
        //
        // Once a second, by a seconds timer GLib wakes together with the
        // app's other ones: it ran every 250 ms, four wakeups a second for as
        // long as the app ran. Idle is measured in whole seconds, so a blank
        // comes at most a second later than before; a blanked light comes
        // back at once, because the idle watcher runs this at the first input
        // (`idle::on_input_while_blanked`), and a resume is acted on at once
        // where logind announces the wake (`resume::on_wake`).
        {
            let tick: Rc<dyn Fn()> = Rc::new(|| {
                // Resume from suspend, checked before anything else in here:
                // the early return below fires whenever idle tracking is off,
                // and lighting still has to come back on those machines.
                //
                // The controllers do not necessarily hold their state across a
                // suspend cycle, and nothing else would notice - the hotkey
                // daemon replays only the ENEK5130 HID path on resume, which
                // is not the hardware this chassis has.
                if crate::hardware::resume::resumed() {
                    crate::hardware::applog::info(
                        "resume from suspend: restoring keyboard and light bar",
                    );
                    // The firmware does not always keep its mode across a
                    // suspend, and the remembered index cannot know.
                    crate::hardware::thermal_profile::forget();
                    // The fan curve's readings and held step are from
                    // before the machine cooled in suspend.
                    crate::hardware::fan::forget_curve_history();
                    // Waking the machine is activity. Without this the idle
                    // watcher still holds whatever it measured before the
                    // suspend and would blank again immediately; it also lets
                    // the blanking logic below undo a blank that was in place
                    // when the lid closed.
                    crate::hardware::idle::mark_active();
                    // "Show on my laptop" ends with a suspend: the restore below puts the
                    // active mode's lighting back.
                    crate::ui::lighting_page::machine_resumed();
                    // The lighting renderer writes nothing while the restore
                    // runs, and sends every light whole after it: the
                    // controllers may have lost what it last drew. The bracket
                    // closes on the worker when the restore ends, also if it
                    // panics, and a second resume meanwhile keeps it open.
                    let bracket = crate::hardware::lighting_renderer::renderer().resume_bracket();
                    // `wake: false` - the light bar's controller stayed
                    // powered, so it does not need the Breathing priming frame
                    // a cold boot does, and skipping it avoids a visible
                    // flicker and 300 ms of sleeping.
                    background::run(
                        move || {
                            let _bracket = bracket;
                            crate::hardware::lighting::restore_saved(false, "resume")
                        },
                        |()| crate::hardware::lighting::record_written(),
                    );
                }
                // Also before the early return: with idle off this is what
                // keeps the keyboard's own timer off after a write failed.
                if crate::hardware::capabilities::get().keyboard_rgb {
                    crate::hardware::keyboard_rgb::retry_timer_off_if_due();
                }

                // Cached, not re-parsed: this runs every second and the
                // settings it reads change only when the user edits them, which
                // bumps the generation this cache checks. See
                // `config::load_app_config_cached`.
                let cfg = config::load_app_config_cached();
                let idle = crate::hardware::idle::idle_seconds(cfg.idle_mouse_wakes);
                let Some(idle) = idle else {
                    return;
                };

                let keyboard_limit = cfg.idle_keyboard_secs as u64;
                let bar_limit = if cfg.idle_synced {
                    keyboard_limit
                } else {
                    cfg.idle_bar_secs as u64
                };

                // With the mode Never the keyboard is left alone entirely: not
                // blanked, and not unblanked either. `apply_keyboard_idle`,
                // run on every idle setting change, relights a keyboard the
                // app had blanked when idle is switched off.
                let app_blanks_keyboard = crate::hardware::keyboard_rgb::keyboard_idle_mode(&cfg)
                    == crate::hardware::keyboard_rgb::KeyboardIdleMode::App
                    && crate::hardware::capabilities::get().keyboard_rgb;
                let want_keyboard_off = app_blanks_keyboard && idle >= keyboard_limit;
                let want_bar_off = cfg.idle_enabled
                    && cfg.idle_bar_enabled
                    && crate::hardware::capabilities::get().light_bar
                    && idle >= bar_limit;

                // The PT14-51's 766D keyboard, on the same rule as the keyboard above.
                if crate::hardware::keyboard_rgb::keyboard_idle_mode(&cfg)
                    == crate::hardware::keyboard_rgb::KeyboardIdleMode::App
                    && crate::hardware::magic_rgb::software_animation_keyboard()
                {
                    let want_off = idle >= keyboard_limit;
                    if want_off != crate::hardware::magic_rgb::idle_is_blanked() {
                        let saved = cfg.magic_rgb_keyboard;
                        let result = if want_off {
                            crate::hardware::magic_rgb::idle_blank(saved.as_ref())
                        } else {
                            crate::hardware::magic_rgb::idle_unblank(saved.as_ref())
                        };
                        if let Err(e) = result {
                            crate::hardware::applog::error(&format!("keyboard idle: {e}"));
                        }
                    }
                }
                if app_blanks_keyboard
                    && want_keyboard_off != crate::hardware::keyboard_rgb::is_blanked()
                {
                    if want_keyboard_off {
                        let _ = crate::hardware::keyboard_rgb::blank();
                    } else {
                        crate::hardware::keyboard_rgb::unblank();
                    }
                }
                if want_bar_off != crate::hardware::light_bar::is_blanked() {
                    if want_bar_off {
                        let _ = crate::hardware::light_bar::blank();
                    } else {
                        crate::hardware::light_bar::unblank();
                    }
                }
            });
            crate::hardware::resume::on_wake(tick.clone());
            crate::hardware::idle::on_input_while_blanked(tick.clone());
            glib::timeout_add_seconds_local(1, move || {
                tick();
                glib::ControlFlow::Continue
            });
        }


        glib::timeout_add_seconds_local(5, move || {
            // Re-reads the game list from config every tick, same reasoning
            // as re-reading `ai_check_interval_min` below - editing the list
            // in the UI takes effect on the next tick, no restart needed. The
            // cached copy, which every save of the config invalidates, so the
            // file is parsed only after a change instead of every five
            // seconds.
            crate::hardware::game_sync::check(&config::load_app_config_cached().game_profiles);
            glib::ControlFlow::Continue
        });

        // The fan reconciler: the one owner of the fan hardware, applying the
        // active power mode's `FanPlan` from config. It runs globally rather
        // than only while the Fan Control page is open, since pages here are
        // built lazily on first navigation - a page-local timer would never
        // reapply a plan after a fresh launch until the user visited Fan
        // Control again. Re-reads the config every tick, same as the game
        // list above: a plan written by the page, by the AI assistant or by a
        // settings change takes effect on the next tick, no restart needed.
        // The write goes through the persistent privileged helper (see
        // hardware::helper), which holds a mutex shared with every other
        // privileged caller in the app - calling it straight from this
        // timer would block the main thread (and every other feature's
        // privileged call) for the length of a pkexec auth prompt or a
        // full session respawn, so it runs on a worker thread instead.
        // `applying` skips a tick instead of queuing a second write if
        // the previous one is still in flight.
        let applying = Rc::new(Cell::new(false));
        // What the curve last managed to apply. Both a memory, so a tick
        // that would change nothing writes nothing, and the answer to
        // "does the firmware hold the fans", which decides whether a
        // temperature near the boundary is left alone or taken back. It
        // only advances on a write that actually succeeded.
        let fan_state = Rc::new(Cell::new(crate::hardware::fan::FanState::Unknown));
        // The curve step behind `fan_state`, so a temperature wobbling at a
        // band border does not flip the fans between two speeds. See
        // `fan::CURVE_HYSTERESIS_C`.
        let curve_memory = Rc::new(Cell::new(None::<crate::hardware::fan::CurveMemory>));
        // The curve's recent inputs, whose mean decides a step down.
        let curve_readings =
            Rc::new(RefCell::new(crate::hardware::fan::CurveReadings::default()));
        // Consecutive failed writes, and how many ticks have passed since the
        // last attempt. See `fan::may_attempt_write`: without this a write
        // that can never succeed costs a privileged call, and on an
        // unreachable helper a polkit dialog, every three seconds forever.
        let failures = Rc::new(Cell::new(0u32));
        let ticks_since_attempt = Rc::new(Cell::new(0u32));
        // Whether the "could not save the migrated plans" line has been
        // logged, so a config that can never be written says so once instead
        // of on every tick.
        let migration_warned = Rc::new(Cell::new(false));
        // Whether `fan_state` has been read back from the hardware yet. The
        // read goes out through the unprivileged read helper, which is still a
        // process spawn and a round trip, so it belongs on the worker thread
        // like any other helper call. That is why it is a tick of its own
        // rather than a value fetched before the timer starts.
        let seeded = Rc::new(Cell::new(false));
        glib::timeout_add_seconds_local(crate::hardware::fan::RECONCILE_TICK_S, move || {
            use crate::hardware::fan::{CurveAction, FanState};

            // An unparseable config.json hands back the same defaults a fresh
            // install does, empty `fan_plans` included, which is exactly the
            // migration trigger below. Persisting that would replace every
            // lighting scheme, game profile, macro and setting still in the
            // file, unasked, within three seconds of launch. So the tick runs
            // on the defaults but is not allowed to write them back.
            // Cached and shared: parsed again only after a save, and copied
            // only for the one-time migration below.
            let (shared, may_persist) = config::load_app_config_cached_checked();
            let mut migrated: Option<config::AppConfig> = None;
            // Migrate on first sight, then use plans only. An empty list
            // means either a fresh install or a config from before this
            // feature, and both want the pre-existing global settings
            // carried forward unchanged rather than reset to Automatic.
            if shared.fan_plans.is_empty() {
                let mut cfg = (*shared).clone();
                cfg.fan_plans = crate::hardware::fan::migrate_plans(&cfg);
                if may_persist {
                    match config::save_app_config(&cfg) {
                        Ok(()) => crate::hardware::applog::info(
                            "fan: migrated the global fan settings to per-mode plans",
                        ),
                        // Fan control must not depend on a successful config
                        // write. A config dir left owned by root, a full disk
                        // or an immutable home would otherwise make Max,
                        // Fixed and Curve permanently inert on every later
                        // tick too. Logged once, since the tick would
                        // otherwise repeat it every three seconds.
                        Err(error) => {
                            if !migration_warned.replace(true) {
                                crate::hardware::applog::error(&format!(
                                    "fan: per-mode plans could not be saved, applying them \
                                     from memory instead: {error}"
                                ));
                            }
                        }
                    }
                }
                // Fall through with the migrated plans in hand: this tick
                // applies them either way.
                migrated = Some(cfg);
            }
            let cfg: &config::AppConfig = migrated.as_ref().unwrap_or(&shared);

            if applying.get() {
                return glib::ControlFlow::Continue;
            }
            // Sits out a switch queued or running, as the mode watcher and the
            // power policy do: part-way through, the firmware can be on the
            // desktop daemon's index (hardware::ppd) and the tick would write
            // the plan of a mode the user did not pick.
            if crate::hardware::profile::apply_in_flight() {
                return glib::ControlFlow::Continue;
            }

            // Observe before asserting anything. FanState::Unknown reads as a
            // disagreement with every plan, so the first tick used to write on
            // every machine at every launch, including one whose plan is
            // Automatic and whose fans the firmware already has.
            if !seeded.get() {
                seeded.set(true);
                applying.set(true);
                let applying_done = applying.clone();
                let state = fan_state.clone();
                let pwm = crate::hardware::capabilities::get().fan_pwm;
                background::run(
                    move || crate::hardware::fan::observe_fan_state(pwm),
                    move |observed| {
                        applying_done.set(false);
                        state.set(observed);
                    },
                );
                return glib::ControlFlow::Continue;
            }

            let active = crate::hardware::profile::get_current_profile();
            let plan = crate::hardware::fan::plan_for_hardware(
                crate::hardware::fan::plan_for(active, &cfg.fan_plans),
                crate::hardware::capabilities::get().fan_pwm,
            );
            // Whichever die is hotter. The GPU reading used to be dropped
            // here, so a GPU-bound load with an idle CPU got no fan
            // response at all. See fan::curve_input_temp for why this
            // stays one speed for both fans. Only a curve asks the GPU: the
            // other plans ignore the temperature, which then serves the log
            // line below alone, and the CPU's is a free hwmon read.
            let gpu = if crate::hardware::fan::plan_reads_temperature(plan) {
                crate::hardware::gpu::temperature()
            } else {
                None
            };
            let temp = crate::hardware::fan::curve_input_temp(sensors::read_cpu_temp(), gpu);
            let applied = fan_state.get();
            if crate::hardware::fan::take_curve_history_stale() {
                curve_readings.borrow_mut().clear();
                curve_memory.set(None);
            }
            let now_s = glib::monotonic_time() as f64 / 1e6;
            let hold = match (plan, temp) {
                (config::FanPlan::Curve { steps }, Some(t)) => {
                    let mean_c = curve_readings.borrow_mut().push(active, &steps, t);
                    crate::hardware::fan::remembered_band(
                        curve_memory.get(),
                        active,
                        &steps,
                        applied,
                    )
                    .zip(curve_memory.get())
                    .map(|(band, memory)| crate::hardware::fan::CurveHold {
                        band,
                        applied_at_s: memory.applied_at_s,
                        now_s,
                        mean_c,
                    })
                }
                _ => {
                    curve_readings.borrow_mut().clear();
                    None
                }
            };
            let pwm_now = crate::hardware::capabilities::get().fan_pwm;
            // Without per-fan PWM a curve is Automatic or Max per band: the
            // PWM smoothing and hold below do not apply to it.
            let target = if pwm_now {
                crate::hardware::fan::plan_target_held(
                    plan,
                    temp,
                    applied == FanState::Firmware,
                    hold,
                )
            } else {
                crate::hardware::fan::target_for_hardware(
                    plan,
                    temp,
                    applied == FanState::Firmware,
                    false,
                )
            };
            if !crate::hardware::fan::needs_write(target, applied) {
                return glib::ControlFlow::Continue;
            }

            let pwm = crate::hardware::capabilities::get().fan_pwm;
            let Some(write) = crate::hardware::fan::write_for(target, pwm) else {
                return glib::ControlFlow::Continue;
            };
            if !crate::hardware::fan::may_attempt_write(
                failures.get(),
                ticks_since_attempt.get(),
            ) {
                ticks_since_attempt.set(ticks_since_attempt.get().saturating_add(1));
                return glib::ControlFlow::Continue;
            }
            ticks_since_attempt.set(0);
            // The decision, not the write, and only for a write about to be
            // dispatched: the reason a fan speed changed was exactly what went
            // missing when an unexplained manual write at 48 C could not be
            // attributed afterwards. fan.rs logs the write itself, so this
            // deliberately carries what that line cannot (the mode, the plan
            // and the temperature the decision came from) and deliberately
            // does not repeat its wording.
            crate::hardware::applog::info(&format!(
                "fan decision: mode={} plan={:?} temp={} target={:?} (was {:?})",
                active.map_or_else(|| "unknown".to_string(), |p| p.to_id().to_string()),
                plan,
                temp.map_or_else(|| "none".to_string(), |t| format!("{t:.1}C")),
                target,
                applied
            ));
            applying.set(true);
            let applying_done = applying.clone();
            let state = fan_state.clone();
            let failed = failures.clone();
            let intended = target;
            let remember = match (plan, temp, target) {
                (config::FanPlan::Curve { steps }, Some(t), CurveAction::Manual(_)) if pwm_now => {
                    Some(crate::hardware::fan::CurveMemory {
                        mode: active,
                        steps,
                        band: crate::hardware::fan::curve_band_target(t, &steps, hold),
                        applied_at_s: now_s,
                    })
                }
                _ => None,
            };
            let memory = curve_memory.clone();
            let readings = curve_readings.clone();
            background::run(
                move || match write {
                    crate::hardware::fan::FanWrite::PwmAuto => {
                        crate::hardware::fan::set_pwm_auto()
                    }
                    crate::hardware::fan::FanWrite::PwmPercent(percent) => {
                        crate::hardware::fan::set_pwm_percent(percent, percent)
                    }
                    // Without the EC dynamic-curve wake: from here it would
                    // bounce the same firmware profile index this tick reads
                    // to pick a plan, so a fan write would move the user's
                    // visible power mode. See fan::set_fan_mode.
                    crate::hardware::fan::FanWrite::PresetAuto => {
                        crate::hardware::fan::set_fan_mode(
                            crate::hardware::fan::FanMode::Auto,
                        )
                    }
                    crate::hardware::fan::FanWrite::PresetMax => {
                        crate::hardware::fan::set_fan_mode(
                            crate::hardware::fan::FanMode::Max,
                        )
                    }
                },
                move |result| {
                    applying_done.set(false);
                    match result {
                        // FanState tracks the target, not the call: a
                        // preset Auto and a pwm_enable=2 are both "the
                        // firmware has them" as far as needs_write cares.
                        Ok(()) => {
                            failed.set(0);
                            // The hold runs from the write, not the decision.
                            memory.set(remember.map(|m| crate::hardware::fan::CurveMemory {
                                applied_at_s: glib::monotonic_time() as f64 / 1e6,
                                ..m
                            }));
                            // Taking the curve back after a hand-off starts
                            // from fresh readings.
                            if intended == CurveAction::Firmware {
                                readings.borrow_mut().clear();
                            }
                            state.set(match intended {
                                CurveAction::Firmware => FanState::Firmware,
                                CurveAction::Manual(percent) => FanState::Manual(percent),
                                CurveAction::Hold => FanState::Unknown,
                            });
                        }
                        Err(error) => {
                            failed.set(failed.get().saturating_add(1));
                            state.set(FanState::Unknown);
                            memory.set(None);
                            crate::hardware::applog::error(&format!(
                                "fan: {write:?} not applied: {error}"
                            ));
                        }
                    }
                },
            );
            glib::ControlFlow::Continue
        });
    }

    // AI assistant background monitor (opt-in, off unless ai_assistant_enabled).
    // Snapshots hardware state every minute; once `ai_check_interval_min`
    // minutes' worth of snapshots have accumulated, asks Ollama for a
    // verdict (same confirm-or-auto-apply gate as the manual/chat triggers
    // on the AI page). Re-reads the interval from config on every tick, so
    // changing it in Settings takes effect on the next tick - no restart.
    {
        let window_c = window.clone();
        let minutes_since_check: Rc<std::cell::Cell<u32>> = Rc::new(std::cell::Cell::new(0));
        glib::timeout_add_seconds_local(60, move || {
            let cfg = config::load_app_config_cached();
            if !cfg.ai_assistant_enabled {
                minutes_since_check.set(0);
                return glib::ControlFlow::Continue;
            }
            crate::hardware::ai_snapshot::append_snapshot();
            let elapsed = minutes_since_check.get() + 1;
            if elapsed >= cfg.ai_check_interval_min.max(1) {
                minutes_since_check.set(0);
                ai_page::run_periodic_check(&window_c);
            } else {
                minutes_since_check.set(elapsed);
            }
            glib::ControlFlow::Continue
        });
    }

    // Physical Predator/Turbo keyboard key reaction (see profile.rs's
    // TURBO_BUTTON_SYSFS doc comment and kernel/facer.c's turbo_state sysfs
    // patch). The key itself only ever toggles fan mode/OC/LED at the WMI
    // level - it never touches cpufreq governor/EPP/min_perf, so on its own
    // it can never make the "Modo" page show Turbo. Polling this attribute
    // and calling our own set_profile() on a transition is
    // what makes the key match "press it, everything becomes consistently
    // Turbo" - both pages then update on their own via the live-refresh
    // polling already in fan_page.rs/fan_control_page.rs, no direct
    // knowledge of this timer needed there.
    {
        use crate::hardware::profile;
        let last_state: Rc<std::cell::Cell<Option<bool>>> = Rc::new(std::cell::Cell::new(None));
        // What to go back to on release - whatever was actually active right
        // before the key forced Turbo, not a hardcoded guess. Fixes a real
        // bug: releasing the key used to always force Balanced, silently
        // discarding Quiet/Performance/anything else the user had picked
        // before pressing it (and, since Balanced's EPP differs from
        // Quiet's, could leave the machine warmer than the user actually
        // asked for with no visible sign anything overrode their choice).
        let before_turbo: Rc<std::cell::Cell<Option<profile::PowerProfile>>> =
            Rc::new(std::cell::Cell::new(None));
        glib::timeout_add_seconds_local(2, move || {
            let Some(now) = profile::get_turbo_button_state() else {
                return glib::ControlFlow::Continue; // no such attribute on this hardware/kernel module
            };
            if last_state.get() == Some(now) {
                return glib::ControlFlow::Continue;
            }
            let first_read = last_state.get().is_none();
            last_state.set(Some(now));
            if first_read {
                // Don't act on whatever the state happened to be at app
                // startup - only react to an actual transition from here on.
                return glib::ControlFlow::Continue;
            }
            // set_profile() no longer touches the fan directly; the reconciler
            // tick above reads the plan bound to whichever profile this leaves
            // active (Max for Turbo by default, unless the user rebinds it)
            // and applies it, so this only needs to pick the profile.
            if now {
                // Any clear of ours the watcher never saw as 1->0 must not
                // swallow the release that follows.
                profile::forget_app_left_key_turbo();
            } else {
                // Likewise for a raise of ours never seen as 0->1.
                profile::forget_app_entered_key_turbo();
            }
            let app_entered = if now {
                profile::take_app_entered_key_turbo()
            } else {
                None
            };
            if let Some(left) = app_entered {
                // Not the key: the app raised the flag because the user
                // picked Turbo there. Turbo is already being applied; only
                // remember the mode it left, for the key to go back to.
                before_turbo.set(left);
                crate::hardware::applog::info(
                    "Turbo key: flag raised by a mode switch to Turbo in the app, nothing forced",
                );
            } else if now {
                // Snapshot whichever profile is coherently active right now,
                // before overwriting it - None (no single coherent profile
                // to snapshot) is handled the same way GameSync already
                // handles it: the key still gets its Turbo, restoring on
                // release just falls back to Balanced since there is
                // nothing truthful to go back to.
                // The mode it is in or on its way to: a switch still queued
                // when the key goes down is the one to come back to.
                before_turbo.set(profile::intended_profile());
                // Not waited for: the switch runs on its own thread, after
                // any switch asked for before it.
                log_switch_failure(
                    "Turbo key: Turbo",
                    profile::request_profile(profile::PowerProfile::Turbo),
                );
                // Only the profile is claimed here. What the fans do is
                // whatever plan Turbo is bound to, and the reconciler logs
                // that decision itself when it acts on it.
                crate::hardware::applog::info(
                    "Turbo key: pressed, forced profile=Turbo, fan follows that mode's plan",
                );
            } else if profile::take_app_left_key_turbo() {
                // Not the key: the app cleared the flag because the user
                // picked another mode. That mode is the one to keep, so
                // nothing is restored over it.
                before_turbo.set(None);
                crate::hardware::applog::info(
                    "Turbo key: flag cleared by a mode switch in the app, nothing restored",
                );
            } else {
                let restore = before_turbo
                    .get()
                    .unwrap_or(profile::PowerProfile::Balanced);
                log_switch_failure("Turbo key: restore", profile::request_profile(restore));
                crate::hardware::applog::info(&format!(
                    "Turbo key: released, restored profile={}, fan follows that mode's plan",
                    restore.to_id()
                ));
            }
            glib::ControlFlow::Continue
        });
    }

    // Wrap in overlay with neon edge bars drawn on top
    let root_overlay = gtk::Overlay::new();
    root_overlay.set_child(Some(&main_content));

    // Two slim edge-hugging DrawingAreas instead of one full-window overlay:
    // the pulse timer below re-rasterizes whatever surface it invalidates,
    // and at full-window size that meant a window-sized cairo software pass
    // 5x/second forever — one of the issue #13 idle-CPU culprits. 32 px
    // covers the 4 px core bar plus the widest glow layer (10 px outward,
    // clipped by the window edge exactly like before, and 14 px inward), so
    // the result is pixel-identical to the old full-window draw. Kept as pixels, one set
    // per phase of the pulse (`StillDrawing`): as a Cairo node each tick drew it again on
    // the CPU.
    let mut neon_bars = Vec::new();
    for left in [true, false] {
        let bar = crate::ui::still_drawing::StillDrawing::frames(
            move |cr, w, h, step| draw_neon_bar(cr, w, h, pulse_phase(step), left),
            Some(|| crate::ui::brand_theme::accent().bright),
        );
        bar.set_size_request(32, -1);
        bar.set_vexpand(true);
        bar.set_halign(if left {
            gtk::Align::Start
        } else {
            gtk::Align::End
        });
        bar.set_can_target(false);
        root_overlay.add_overlay(&bar);
        neon_bars.push(bar);
    }

    // Animate at ~5fps. The neon edge is a slow background pulse — full 60fps
    // here was visually identical but burned ~30% CPU drawing layered Cairo
    // strokes on every redraw cycle of the entire window.
    let step = std::cell::Cell::new(0);
    // No timer at all while the window sits in the tray, which unmaps it.
    crate::ui::ticks::while_mapped(&neon_bars[0].clone(), 200, move || {
        if !crate::app_state::is_window_visible() {
            return glib::ControlFlow::Continue;
        }
        step.set(next_pulse_step(step.get()));
        // While the Lighting page's preview animates, the pulse is drawn in its next frame
        // rather than in five frames a second of its own.
        for bar in &neon_bars {
            bar.set_frame(step.get());
            crate::ui::ticks::queue_draw_carried(bar);
        }
        glib::ControlFlow::Continue
    });

    // The toasts sit over everything, at window level (Undo through
    // toasts).
    window.set_child(Some(&crate::ui::toasts::host(&root_overlay)));
}

type PageBuilder = Box<dyn FnOnce() -> gtk::Widget>;
type PendingPages = Rc<RefCell<HashMap<String, PageBuilder>>>;

fn ensure_page_built(stack: &gtk::Stack, pending: &PendingPages, name: &str) {
    if stack.child_by_name(name).is_some() {
        return;
    }
    // Remove first so the RefCell borrow is released before the builder runs;
    // page constructors can register callbacks that immediately touch GTK.
    let builder = pending.borrow_mut().remove(name);
    if let Some(builder) = builder {
        let page = builder();
        stack.add_named(&page, Some(name));
        crate::startup_mark(&format!("lazy page: {name}"));
    }
}

/// Where the keyboard focus is, for the window's Up and Down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArrowFocus {
    /// No widget has the focus.
    Nowhere,
    /// The focus is in the sidebar.
    Sidebar,
    /// A widget on a page has the focus.
    Elsewhere,
}

/// Whether Up and Down move the sidebar: with the focus in the sidebar or nowhere. A focused
/// widget on a page keeps its arrows (the Fan Control curve chart and its mode bar, the
/// Lighting page's key cursor, effect tiles, sliders, lists and its mode selector all use them).
fn sidebar_takes_arrows(focus: ArrowFocus) -> bool {
    focus != ArrowFocus::Elsewhere
}

/// Build main area matching nova-ui.html: main-area with padding, sidebar + content-panel
fn build_main_content(app: &adw::Application, window: &gtk::ApplicationWindow) -> gtk::Overlay {
    // Main area overlay (for the diagonal stripe background)
    let main_overlay = gtk::Overlay::new();
    main_overlay.set_hexpand(true);
    main_overlay.set_vexpand(true);

    // Background recovered from the visual-redesign POC (2026-09-07,
    // our own design - discarded overall, but the user
    // liked this specific background and asked to bring it into the real
    // app): a near-black vertical gradient, a soft cyan glow anchored just
    // above the top-left corner, and a faint 34px technical grid on top.
    // This replaces the previous diagonal-stripe Cairo background - not a
    // CSS rule, because this drawing (not `.content-panel`, which turned
    // out to be dead CSS no widget ever applied) is what actually paints
    // behind the whole sidebar+content layout.
    // Kept as pixels (`StillDrawing`): as a Cairo node it was drawn again on the CPU, for
    // the part behind it, in every frame of anything animating over it.
    let stripe_bg = crate::ui::still_drawing::StillDrawing::new(draw_window_background, None);
    stripe_bg.set_hexpand(true);
    stripe_bg.set_vexpand(true);
    main_overlay.set_child(Some(&stripe_bg));

    // Layout box with padding 30px 40px and gap 20px (matching .main-area)
    let layout = gtk::Box::new(gtk::Orientation::Horizontal, 20);
    layout.set_margin_top(30);
    layout.set_margin_bottom(30);
    layout.set_margin_start(40);
    layout.set_margin_end(40);

    // === SIDEBAR (width set below, once the labels for the active
    // language are known; gap 10px) ===
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 10);
    sidebar.set_hexpand(false);
    sidebar.set_valign(gtk::Align::Start);

    // Pages stack
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    // Homogeneous sizing (the GTK default) makes the window's minimum size
    // track whichever page has ever been built, however heavy - once
    // Temperaturas is opened once, later app starts would inherit its larger
    // gauges before the user ever sees that page. Size to whatever page is
    // actually showing instead.
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);

    let dashboard = dashboard_page::build();
    crate::startup_mark("dashboard page");
    stack.add_named(&dashboard, Some("home"));

    // GTK widgets must be created on the main thread, but invisible pages do
    // not need to exist before the first frame. Build each page once, on its
    // first navigation, so its widgets, timers and hardware reads cannot hold
    // up application startup.
    let pending: PendingPages = Rc::new(RefCell::new(HashMap::new()));
    {
        let mut pages = pending.borrow_mut();
        pages.insert(
            "temperatures".into(),
            Box::new(|| {
                let readings = sensors::read_all_sensors();
                temperatures_page::build(&readings).upcast()
            }),
        );
        pages.insert(
            "network".into(),
            Box::new(|| network_page::build().upcast()),
        );
        pages.insert("usage".into(), Box::new(|| usage_page::build().upcast()));
        pages.insert("lighting".into(), Box::new(lighting_page::build));
        pages.insert("fan".into(), Box::new(|| fan_page::build().upcast()));
        pages.insert(
            "fan_ctrl".into(),
            Box::new(|| fan_control_page::build().upcast()),
        );
        pages.insert(
            "battery".into(),
            Box::new(|| battery_page::build().upcast()),
        );
        pages.insert("gpu".into(), Box::new(|| gpu_page::build().upcast()));
        pages.insert(
            "monitor".into(),
            Box::new(|| monitor_page::build().upcast()),
        );
        pages.insert(
            "drivers".into(),
            Box::new(|| drivers_page::build().upcast()),
        );
        // GameSync, Macros and the AI assistant used to be their own
        // top-level entries here, each reachable as a separate named page.
        // They moved under one "Tools" hub (`tools_page.rs`, tab bar over a
        // `gtk::Stack`, same pattern as `usage_page.rs`) once the sidebar
        // started growing without an obvious ceiling - each tool's build()
        // call lives inside that page now, still lazy (only runs the first
        // time "tools" itself is visited), just no longer three separate
        // entries here.
        let window_weak = window.downgrade();
        pages.insert(
            "tools".into(),
            Box::new(move || {
                let window = window_weak
                    .upgrade()
                    .expect("lazy Tools page is built only while its window exists");
                tools_page::build(&window).upcast()
            }),
        );
        let app_weak = app.downgrade();
        pages.insert(
            "settings".into(),
            Box::new(move || {
                let app = app_weak
                    .upgrade()
                    .expect("lazy settings page is built only while its app exists");
                build_settings_page(&app).upcast()
            }),
        );
    }

    // Menu items
    let nav_items = vec![
        (crate::i18n::t("home_page"), "home"),
        (crate::i18n::t("temperatures"), "temperatures"),
        (crate::i18n::t("usage"), "usage"),
        (crate::i18n::t("network"), "network"),
        (crate::i18n::t("lighting"), "lighting"),
        (crate::i18n::t("perf_mode"), "fan"),
        (crate::i18n::t("fan_control"), "fan_ctrl"),
        (crate::i18n::t("battery"), "battery"),
        (crate::i18n::t("gpu_menu"), "gpu"),
        (crate::i18n::t("monitoring"), "monitor"),
        // GameSync, Macros and the AI assistant used to be their own
        // sidebar rows - moved under this one "Tools" hub (a card grid,
        // `tools_page.rs`) once the sidebar started growing without an
        // obvious ceiling. Their `pending` page-builder entries above are
        // unchanged, still built lazily on first visit - only how you get
        // to them changed.
        (crate::i18n::t("tools_nav"), "tools"),
        (crate::i18n::t("drivers_and_manuals"), "drivers"),
        (crate::i18n::t("settings"), "settings"),
    ];

    // 200px was sized against Portuguese/English labels; a language with
    // longer words (Russian "Управление вентиляторами" for Fan Control,
    // nearly twice as wide as any Portuguese label here) overflowed past
    // it. Measured for real instead of guessed at a wider fixed number,
    // against the bold weight (the active-row state, always at least as
    // wide as the regular one) so every label - present and any future
    // translation - gets exactly the room its own text needs, not a number
    // picked for today's nine languages.
    let sidebar_width = nav_sidebar_width(&sidebar, nav_items.iter().map(|(label, _)| *label));
    sidebar.set_size_request(sidebar_width, -1);

    let active_idx: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
    let nav_widgets: Rc<RefCell<Vec<(gtk::DrawingArea, gtk::Label)>>> =
        Rc::new(RefCell::new(Vec::new()));

    // Shared by every item's click handler AND the Up/Down key navigation
    // added below - both just need to land on the same index. nav_widgets
    // is read lazily (through the Rc<RefCell<..>>) so this can be built
    // before the loop below has populated it.
    let page_names: Rc<Vec<String>> =
        Rc::new(nav_items.iter().map(|(_, name)| name.to_string()).collect());
    let navigate_to: Rc<dyn Fn(usize)> = {
        let stack_c = stack.clone();
        let pending_c = pending.clone();
        let active_c = active_idx.clone();
        let widgets_c = nav_widgets.clone();
        let page_names_c = page_names.clone();
        Rc::new(move |idx: usize| {
            let Some(page) = page_names_c.get(idx) else {
                return;
            };
            *active_c.borrow_mut() = idx;
            ensure_page_built(&stack_c, &pending_c, page);
            stack_c.set_visible_child_name(page);
            for (j, (bg_da, lbl_w)) in widgets_c.borrow().iter().enumerate() {
                bg_da.queue_draw();
                lbl_w.remove_css_class("nav-label-active");
                lbl_w.remove_css_class("nav-label");
                lbl_w.add_css_class(if j == idx {
                    "nav-label-active"
                } else {
                    "nav-label"
                });
            }
        })
    };

    for (i, (label, page_name)) in nav_items.iter().enumerate() {
        let item_overlay = gtk::Overlay::new();

        // Cairo-drawn background with clip-path
        let bg = gtk::DrawingArea::new();
        bg.set_size_request(sidebar_width, 40);
        let active_idx_c = active_idx.clone();
        let idx = i;
        bg.set_draw_func(move |_a, cr, w, h| {
            draw_menu_item(cr, w as f64, h as f64, *active_idx_c.borrow() == idx);
        });
        item_overlay.set_child(Some(&bg));

        // Label overlay
        let lbl = gtk::Label::new(Some(label));
        lbl.set_halign(gtk::Align::Start);
        lbl.set_margin_start(NAV_LABEL_START_MARGIN);
        // Belt-and-suspenders: the sidebar is sized to fit every label's
        // real measured width above, so this should never actually trigger
        // - kept anyway so a future translation this was not measured
        // against degrades to "…" instead of visibly overflowing past the
        // item's own background.
        lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        if i == 0 {
            lbl.add_css_class("nav-label-active");
        } else {
            lbl.add_css_class("nav-label");
        }
        item_overlay.add_overlay(&lbl);
        if *page_name == "lighting" {
            item_overlay.add_overlay(&lighting_paused_mark());
        }

        // Click
        let gesture = gtk::GestureClick::new();
        let navigate_to_c = navigate_to.clone();
        gesture.connect_released(move |_, _, _, _| {
            navigate_to_c(idx);
        });
        item_overlay.add_controller(gesture);

        nav_widgets.borrow_mut().push((bg.clone(), lbl.clone()));
        sidebar.append(&item_overlay);
    }

    // Up/Down move the sidebar selection by one, same as clicking the item
    // above/below the current one - lets screenshot-automation (and anyone
    // else) drive the whole sidebar from the keyboard instead of needing
    // exact per-item pixel coordinates, which drift with window
    // size/placement in a way mouse clicks can't route around. Capture phase
    // so it fires before any focused child widget would otherwise eat the
    // key - but only while the keyboard focus is in the sidebar or nowhere:
    // a focused widget on a page (a slider, a list, a radio group, the Fan
    // Control curve chart, its mode bar, the Lighting preview's key cursor)
    // keeps its own Up and Down
    // (`sidebar_takes_arrows`).
    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let active_for_key = active_idx.clone();
        let navigate_to_key = navigate_to.clone();
        let count = page_names.len();
        let sidebar_for_key = sidebar.downgrade();
        key_controller.connect_key_pressed(move |controller, keyval, _, _| {
            let down = match keyval {
                gtk::gdk::Key::Down => true,
                gtk::gdk::Key::Up => false,
                _ => return glib::Propagation::Proceed,
            };
            let focus = controller
                .widget()
                .and_downcast::<gtk::Window>()
                .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
            let at = match (focus, sidebar_for_key.upgrade()) {
                (None, _) => ArrowFocus::Nowhere,
                (Some(widget), Some(sidebar))
                    if widget == *sidebar.upcast_ref::<gtk::Widget>()
                        || widget.is_ancestor(&sidebar) =>
                {
                    ArrowFocus::Sidebar
                }
                (Some(_), _) => ArrowFocus::Elsewhere,
            };
            if !sidebar_takes_arrows(at) {
                return glib::Propagation::Proceed;
            }
            let cur = *active_for_key.borrow();
            navigate_to_key(if down {
                (cur + 1).min(count - 1)
            } else {
                cur.saturating_sub(1)
            });
            glib::Propagation::Stop
        });
    }
    window.add_controller(key_controller);

    // Spacer to push info to bottom
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    sidebar.append(&spacer);

    // Bottom: laptop image + model info + status
    let info_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info_box.set_halign(gtk::Align::Center);

    let model_name = std::fs::read_to_string("/sys/class/dmi/id/product_name")
        .unwrap_or_else(|_| "Predator".into());

    // Laptop thumbnail
    let laptop_path = find_model_photo(model_name.trim())
        .or_else(|| find_resource("models/notebook-404.png"))
        .or_else(|| find_resource("laptop-thumb.png"));
    if let Some(path) = laptop_path {
        let pic = gtk::Picture::for_filename(path);
        pic.set_size_request(100, 66);
        pic.set_can_shrink(true);
        pic.set_halign(gtk::Align::Center);
        pic.set_valign(gtk::Align::Center);
        info_box.append(&pic);
    }
    let model = gtk::Label::new(Some(model_name.trim()));
    model.add_css_class("info-text");
    model.set_halign(gtk::Align::Center);
    info_box.append(&model);

    let ver = gtk::Label::new(Some(&format!("v{} • Linux", env!("CARGO_PKG_VERSION"))));
    ver.add_css_class("info-text-dim");
    ver.set_halign(gtk::Align::Center);
    info_box.append(&ver);

    // Status dot (pulsing green)
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    status_row.set_halign(gtk::Align::Center);
    status_row.set_margin_top(4);
    let dot = gtk::Label::new(Some("●"));
    dot.add_css_class(if rgb::is_module_loaded() {
        "status-dot-pulse"
    } else {
        "status-dot-off"
    });

    // Discrete 5 fps timer pulses the status dot's opacity in place of a CSS
    // `animation: infinite`: an infinite CSS animation on an always-mapped
    // widget pins the GTK frame clock at panel refresh rate, re-rasterizing
    // the window's cairo nodes in software nonstop - measured at ~84% of a
    // core with the app idle on a 165 Hz panel (issue #13). A discrete 5 fps
    // sine is visually equivalent for a pulse this slow and lets the frame
    // clock go fully idle between ticks. Used to also pulse the sidebar's
    // AI "BETA" badge the same way, back when AI had its own sidebar row -
    // that badge lives on its Tools-hub card now (`tools_page.rs`), static,
    // no shared timer needed for just the one spot.
    {
        let dot_pulses = rgb::is_module_loaded();
        let dot_c = dot.clone();
        let phase: Rc<RefCell<f64>> = Rc::new(RefCell::new(0.0));
        crate::ui::ticks::while_mapped(&dot, 200, move || {
            if !crate::app_state::is_window_visible() {
                return glib::ControlFlow::Continue;
            }
            let mut p = phase.borrow_mut();
            *p += 0.1;
            if *p > 1.0 {
                *p -= 1.0;
            }
            let wave = ((*p * 2.0 * PI).sin() + 1.0) / 2.0;
            drop(p);
            if dot_pulses {
                // Same 2 s bright↔dim cycle the CSS keyframes had.
                dot_c.set_opacity(0.45 + 0.55 * wave);
            }
            glib::ControlFlow::Continue
        });
    }
    let st = gtk::Label::new(Some(crate::i18n::t(if rgb::is_module_loaded() {
        "module_active"
    } else {
        "module_inactive"
    })));
    st.add_css_class("info-text-dim");
    status_row.append(&dot);
    status_row.append(&st);
    info_box.append(&status_row);

    sidebar.append(&info_box);

    layout.append(&sidebar);

    // === CONTENT PANEL WRAPPER (polygon border + inner) ===
    let panel_wrapper = gtk::Overlay::new();
    panel_wrapper.set_hexpand(true);
    panel_wrapper.set_vexpand(true);

    // Gradient polygon border background
    // Kept as pixels, as the window's background is (`StillDrawing`), drawn again when the
    // accent its gradient takes changes.
    let border_bg = crate::ui::still_drawing::StillDrawing::new(
        draw_panel_border,
        Some(|| crate::ui::brand_theme::accent().bright),
    );
    border_bg.set_hexpand(true);
    border_bg.set_vexpand(true);
    panel_wrapper.set_child(Some(&border_bg));

    // Content directly in the panel (no scrollbar on home)
    let content_wrapper = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content_wrapper.set_margin_top(2);
    content_wrapper.set_margin_bottom(2);
    content_wrapper.set_margin_start(2);
    content_wrapper.set_margin_end(2);
    content_wrapper.set_hexpand(true);
    content_wrapper.set_vexpand(true);

    stack.set_hexpand(true);
    stack.set_vexpand(true);
    content_wrapper.append(&stack);

    panel_wrapper.add_overlay(&content_wrapper);
    layout.append(&panel_wrapper);

    main_overlay.add_overlay(&layout);

    // Keeps the Temperatures page current while it is the page shown, in place
    // (`temperatures_page::update`); nothing is read while the window is not on screen.
    let stack_c = stack.clone();
    let reading = Rc::new(Cell::new(false));
    glib::timeout_add_seconds_local(2, move || {
        if !crate::app_state::is_window_visible() {
            return glib::ControlFlow::Continue;
        }
        if stack_c.visible_child_name().as_deref() == Some("temperatures") && !reading.get() {
            // The full read takes about 15 ms (the NVMe drives): on a worker.
            reading.set(true);
            let stack_c = stack_c.clone();
            let reading = reading.clone();
            crate::ui::background::run_quick(sensors::read_all_sensors, move |s| {
                reading.set(false);
                // The page may have been left while the sensors were read.
                if stack_c.visible_child_name().as_deref() != Some("temperatures") {
                    return;
                }
                // In place, unless the sensors it shows changed.
                if temperatures_page::update(&s) {
                    return;
                }
                let new_temps = temperatures_page::build(&s);
                if let Some(old) = stack_c.child_by_name("temperatures") {
                    stack_c.remove(&old);
                }
                stack_c.add_named(&new_temps, Some("temperatures"));
                stack_c.set_visible_child_name("temperatures");
            });
        }
        glib::ControlFlow::Continue
    });

    main_overlay
}

fn find_model_photo(product_name: &str) -> Option<String> {
    let dir = find_resource_path("models")?;
    let entries = std::fs::read_dir(&dir).ok()?;
    let product_lower = product_name.to_lowercase();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let Some(code) = name.rsplit_once('.').map(|(base, _)| base) else {
            continue;
        };
        if product_lower.contains(&code.to_lowercase()) {
            return Some(entry.path().to_string_lossy().to_string());
        }
    }
    None
}

pub(crate) fn find_resource(name: &str) -> Option<String> {
    find_resource_path(name).map(|p| p.to_string_lossy().to_string())
}

fn find_resource_path(name: &str) -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let dir = exe.parent()?;
        let p = dir.join("../../resources").join(name);
        if p.exists() {
            return Some(p);
        }
        let p = dir.join(name);
        if p.exists() {
            return Some(p);
        }
    }
    let dev = std::path::PathBuf::from(format!("/opt/predator-sense/resources/{}", name));
    if dev.exists() {
        return Some(dev);
    }
    None
}

/// The neon edge's pulse has this many phases: it steps 0.12 of a cycle a tick, which comes
/// back to the start after 25 ticks (3 cycles).
const PULSE_STEPS: usize = 25;

/// The pulse's step after `step`: 0.12 of a cycle on, as 3 of [`PULSE_STEPS`]. Counted in
/// whole steps so the phases stay exactly 25 and their kept pixels are reused.
fn next_pulse_step(step: usize) -> usize {
    (step + 3) % PULSE_STEPS
}

/// The pulse's phase (0.0 to 1.0) at `step`.
fn pulse_phase(step: usize) -> f64 {
    step as f64 / PULSE_STEPS as f64
}

/// Draw pulsing cyan neon glow bars on left and right edges
/// phase: 0.0 to 1.0, controls the pulse intensity
/// Draw one neon edge bar (left or right) inside its own slim DrawingArea.
/// Geometry matches the old full-window draw_neon_edges() exactly, just
/// expressed in the slim area's local coordinates.
pub(crate) fn draw_neon_bar(cr: &gtk4::cairo::Context, w: f64, h: f64, phase: f64, left: bool) {
    // Smooth sine pulse: oscillates between 0.4 and 1.0
    let pulse = 0.4 + 0.6 * ((phase * 2.0 * PI).sin() * 0.5 + 0.5);
    let (r, g, b) = crate::ui::brand_theme::accent().bright;

    let bar_width = 4.0;
    let top = h * 0.10;
    let bottom = h * 0.90;
    let bar_h = bottom - top;
    let radius = 5.0;
    let x0 = if left { 0.0 } else { w - bar_width };

    // Glow layers (pulsing)
    for i in 0..5 {
        let spread = (i as f64 + 1.0) * 4.0;
        let alpha = (0.15 / (i as f64 + 1.0)) * pulse;
        cr.set_source_rgba(r, g, b, alpha);
        rounded_rect(
            cr,
            x0 - spread / 2.0,
            top - spread / 2.0,
            bar_width + spread,
            bar_h + spread,
            radius + spread / 2.0,
        );
        let _ = cr.fill();
    }
    // Core bar
    cr.set_source_rgba(r, g, b, 0.5 + 0.4 * pulse);
    rounded_rect(cr, x0, top, bar_width, bar_h, radius);
    let _ = cr.fill();

    // Subtle edge border (also pulses slightly)
    let ex = if left { 1.0 } else { w - 1.0 };
    cr.set_source_rgba(r, g, b, 0.15 + 0.2 * pulse);
    cr.set_line_width(2.0);
    cr.move_to(ex, 0.0);
    cr.line_to(ex, h);
    let _ = cr.stroke();
}

/// Helper: draw a rounded rectangle path
fn rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

thread_local! {
    /// The Lighting item's paused mark ([`show_lighting_paused`]).
    static LIGHTING_PAUSED_MARK: RefCell<Option<gtk::Image>> = const { RefCell::new(None) };
}

/// The small pause symbol at the end of the sidebar's Lighting item, shown while the
/// Lighting page's Pause holds the lights' animations, so someone who paused them and went
/// to another page knows why the lights are still. It sits in the item's
/// spare room on the right, which the widest label leaves too.
fn lighting_paused_mark() -> gtk::Image {
    let words = crate::i18n::t("lighting_paused");
    let mark = gtk::Image::from_icon_name("media-playback-pause-symbolic");
    mark.set_pixel_size(12);
    mark.add_css_class("nav-paused-mark");
    mark.set_halign(gtk::Align::End);
    mark.set_valign(gtk::Align::Center);
    mark.set_margin_end(8);
    mark.set_tooltip_text(Some(words));
    mark.update_property(&[gtk::accessible::Property::Label(words)]);
    mark.set_visible(false);
    LIGHTING_PAUSED_MARK.with(|slot| *slot.borrow_mut() = Some(mark.clone()));
    mark
}

/// The Lighting page's Pause holds the lights' animations, or no longer: the sidebar's
/// Lighting item shows it.
pub(crate) fn show_lighting_paused(paused: bool) {
    LIGHTING_PAUSED_MARK.with(|slot| {
        if let Some(mark) = slot.borrow().as_ref() {
            mark.set_visible(paused);
        }
    });
}

/// Left margin the nav label overlay already uses (`lbl.set_margin_start`),
/// plus breathing room on the right so the widest label's text never
/// touches the item's own right edge.
const NAV_LABEL_START_MARGIN: i32 = 15;
const NAV_LABEL_END_PADDING: i32 = 20;
/// Never narrower than this, even for a hypothetical language whose longest
/// label came out unexpectedly short - keeps the sidebar from looking
/// cramped relative to the rest of the chrome.
const NAV_SIDEBAR_MIN_WIDTH: i32 = 170;

/// Real measured width of the widest label in `labels`, at the "Predator"
/// font's bold weight (the active-row state - always at least as wide as
/// the same text at the regular 400 weight `.nav-label` uses), plus this
/// sidebar's own left/right padding. `widget` only lends its display to
/// resolve the font; it does not need to be realized or on screen yet -
/// `Widget::pango_context()` falls back to the default display otherwise.
fn nav_sidebar_width<'a>(
    widget: &impl IsA<gtk::Widget>,
    labels: impl Iterator<Item = &'a str>,
) -> i32 {
    let context = widget.pango_context();
    let mut font = gtk4::pango::FontDescription::new();
    font.set_family("Predator");
    font.set_size(13 * gtk4::pango::SCALE);
    font.set_weight(gtk4::pango::Weight::Bold);
    let widest = labels
        .map(|label| {
            let layout = gtk4::pango::Layout::new(&context);
            layout.set_font_description(Some(&font));
            layout.set_text(label);
            layout.pixel_size().0
        })
        .max()
        .unwrap_or(0);
    (widest + NAV_LABEL_START_MARGIN + NAV_LABEL_END_PADDING).max(NAV_SIDEBAR_MIN_WIDTH)
}

/// Marks `widget` and every descendant (children, grandchildren, ...) as
/// needing to redraw. `Widget::queue_draw` alone only invalidates the one
/// widget it is called on - GTK4 caches each widget's own render node and
/// reuses a child's unless something specifically told that child it
/// changed, so recoloring the live theme needs this walk to actually reach
/// every hand-drawn `DrawingArea` (sidebar highlight, gauges, the Mode
/// cards) rather than just the window's own top-level surface. The Lighting page
/// redraws itself with it when the desktop's contrast preference changes.
pub(crate) fn queue_draw_recursive(widget: &gtk::Widget) {
    widget.queue_draw();
    let mut child = widget.first_child();
    while let Some(w) = child {
        queue_draw_recursive(&w);
        child = w.next_sibling();
    }
}

/// Draw menu item with clip-path: polygon(10px 0, 100% 0, 100% 100%, 0 100%, 0 10px)
fn draw_menu_item(cr: &gtk4::cairo::Context, w: f64, h: f64, is_active: bool) {
    let cut = 10.0;

    cr.move_to(cut, 0.0);
    cr.line_to(w, 0.0);
    cr.line_to(w, h);
    cr.line_to(0.0, h);
    cr.line_to(0.0, cut);
    cr.close_path();

    let accent = crate::ui::brand_theme::accent();
    if is_active {
        // Gradient bright accent -> dark accent + glow
        let (br, bg, bb) = accent.bright;
        let (dr, dg, db) = accent.dark;
        let grad = gtk4::cairo::LinearGradient::new(0.0, 0.0, w, 0.0);
        grad.add_color_stop_rgb(0.0, br, bg, bb);
        grad.add_color_stop_rgb(1.0, dr, dg, db);
        cr.set_source(&grad).unwrap();
        let _ = cr.fill();
    } else {
        // Fill rgba(20,20,20,0.8)
        cr.set_source_rgba(0.078, 0.078, 0.078, 0.8);
        let _ = cr.fill_preserve();

        // Border 1px #222
        cr.set_source_rgb(0.133, 0.133, 0.133);
        cr.set_line_width(1.0);
        let _ = cr.stroke();

        // Left border 2px, dark accent
        let (dr, dg, db) = accent.dark;
        cr.set_source_rgb(dr, dg, db);
        cr.set_line_width(2.0);
        cr.move_to(1.0, cut);
        cr.line_to(1.0, h);
        let _ = cr.stroke();
    }
}

/// The window's background, behind the sidebar and the content panel: a near-black
/// vertical gradient, a soft cyan glow just above the top-left corner and a faint 34 px
/// grid, `wf` by `hf`.
pub(crate) fn draw_window_background(cr: &gtk4::cairo::Context, wf: f64, hf: f64) {
    // Base vertical gradient: #060a0e at top to #05070a at bottom.
    let base = gtk4::cairo::LinearGradient::new(0.0, 0.0, 0.0, hf);
    base.add_color_stop_rgb(0.0, 6.0 / 255.0, 10.0 / 255.0, 14.0 / 255.0);
    base.add_color_stop_rgb(1.0, 5.0 / 255.0, 7.0 / 255.0, 10.0 / 255.0);
    let _ = cr.set_source(&base);
    cr.rectangle(0.0, 0.0, wf, hf);
    let _ = cr.fill();

    // Soft cyan glow centered just above the top-left corner (18%, -8%
    // of the panel), fading out by 60% of its own radius.
    let cx = wf * 0.18;
    let cy = hf * -0.08;
    let radius = wf.max(hf) * 0.85;
    let glow = gtk4::cairo::RadialGradient::new(cx, cy, 0.0, cx, cy, radius);
    glow.add_color_stop_rgba(0.0, 0.0, 0.831, 0.941, 0.07);
    glow.add_color_stop_rgba(0.6, 0.0, 0.831, 0.941, 0.0);
    glow.add_color_stop_rgba(1.0, 0.0, 0.831, 0.941, 0.0);
    let _ = cr.set_source(&glow);
    cr.rectangle(0.0, 0.0, wf, hf);
    let _ = cr.fill();

    // Fine 34px grid, discreet on purpose - same alpha as the POC.
    cr.set_source_rgba(148.0 / 255.0, 177.0 / 255.0, 184.0 / 255.0, 0.05);
    cr.set_line_width(1.0);
    let mut x = 0.5;
    while x < wf {
        cr.move_to(x, 0.0);
        cr.line_to(x, hf);
        let _ = cr.stroke();
        x += 34.0;
    }
    let mut y = 0.5;
    while y < hf {
        cr.move_to(0.0, y);
        cr.line_to(wf, y);
        let _ = cr.stroke();
        y += 34.0;
    }
}

/// Draw content panel polygon gradient border
pub(crate) fn draw_panel_border(cr: &gtk4::cairo::Context, w: f64, h: f64) {
    let cut = 15.0;

    // Outer polygon
    cr.move_to(cut, 0.0);
    cr.line_to(w, 0.0);
    cr.line_to(w, h - cut);
    cr.line_to(w - cut, h);
    cr.line_to(0.0, h);
    cr.line_to(0.0, cut);
    cr.close_path();

    let (r, g, b) = crate::ui::brand_theme::accent().bright;
    let grad = gtk4::cairo::LinearGradient::new(0.0, 0.0, w, h);
    grad.add_color_stop_rgba(0.0, r, g, b, 0.5);
    grad.add_color_stop_rgba(0.5, r, g, b, 0.1);
    grad.add_color_stop_rgba(1.0, 0.067, 0.067, 0.067, 1.0);
    cr.set_source(&grad).unwrap();
    let _ = cr.fill();

    // Inner polygon (1px inset = border width)
    let i = 1.0;
    cr.move_to(cut + i, i);
    cr.line_to(w - i, i);
    cr.line_to(w - i, h - cut - i);
    cr.line_to(w - cut - i, h - i);
    cr.line_to(i, h - i);
    cr.line_to(i, cut + i);
    cr.close_path();
    cr.set_source_rgb(0.067, 0.067, 0.067);
    let _ = cr.fill();
}

/// Draw brand mark
fn draw_brand_mark(cr: &gtk4::cairo::Context, w: f64, h: f64) {
    let pts: [(f64, f64); 10] = [
        (0.12 * w, 0.0),
        (0.37 * w, 0.25 * h),
        (0.50 * w, 0.0),
        (0.63 * w, 0.24 * h),
        (0.88 * w, 0.0),
        (0.88 * w, 0.56 * h),
        (0.63 * w, h),
        (0.50 * w, 0.74 * h),
        (0.37 * w, h),
        (0.12 * w, 0.56 * h),
    ];
    cr.move_to(pts[0].0, pts[0].1);
    for &(x, y) in &pts[1..] {
        cr.line_to(x, y);
    }
    cr.close_path();
    let grad = gtk4::cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
    grad.add_color_stop_rgb(0.0, 0.68, 0.70, 0.75);
    grad.add_color_stop_rgb(1.0, 0.36, 0.40, 0.45);
    cr.set_source(&grad).unwrap();
    let _ = cr.fill();
}

fn build_settings_page(app: &adw::Application) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);

    let page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    page.set_margin_top(24);
    page.set_margin_bottom(24);
    page.set_margin_start(24);
    page.set_margin_end(24);

    use crate::i18n::t;
    let title = gtk::Label::new(Some(t("settings_title")));
    title.add_css_class("section-title");
    page.append(&title);

    let cfg = config::load_app_config();

    // === Supported features (auto-detected for this model) ===
    let feat_title = gtk::Label::new(Some(t("dashboard_features")));
    feat_title.add_css_class("settings-section-title");
    feat_title.set_halign(gtk::Align::Start);
    feat_title.set_margin_top(8);
    page.append(&feat_title);
    page.append(&dashboard_page::build_features_flow());

    // === Language (issue #17: no way to override the LANG/LANGUAGE-based
    // auto-detect from the UI, so a Portuguese locale always got PT-BR text
    // regardless of what the user actually reads) ===
    let lang_title = gtk::Label::new(Some(t("language")));
    lang_title.add_css_class("settings-section-title");
    lang_title.set_halign(gtk::Align::Start);
    lang_title.set_margin_top(16);
    page.append(&lang_title);

    let lang_choices: [(&str, &str); 9] = [
        ("pt", "language_pt"),
        ("en", "language_en"),
        ("es", "language_es"),
        ("zh", "language_zh"),
        ("ja", "language_ja"),
        ("ru", "language_ru"),
        ("de", "language_de"),
        ("it", "language_it"),
        ("tr", "language_tr"),
    ];
    let lang_labels: Vec<&str> = lang_choices.iter().map(|(_, k)| t(k)).collect();
    let current_lang_code = cfg.language.clone().unwrap_or_else(|| {
        match crate::i18n::lang() {
            crate::i18n::Lang::Pt => "pt",
            crate::i18n::Lang::En => "en",
            crate::i18n::Lang::Es => "es",
            crate::i18n::Lang::Zh => "zh",
            crate::i18n::Lang::Ja => "ja",
            crate::i18n::Lang::Ru => "ru",
            crate::i18n::Lang::De => "de",
            crate::i18n::Lang::It => "it",
            crate::i18n::Lang::Tr => "tr",
        }
        .to_string()
    });
    let lang_selected = lang_choices
        .iter()
        .position(|(code, _)| *code == current_lang_code)
        .unwrap_or(0) as u32;

    let lang_row = create_setting_row(t("language"), t("language_desc"));
    let lang_dd = gtk::DropDown::from_strings(&lang_labels);
    lang_dd.set_selected(lang_selected);
    lang_dd.set_valign(gtk::Align::Center);
    let current_lang_code_c = current_lang_code.clone();
    lang_dd.connect_selected_notify(move |dd| {
        let sel = dd.selected() as usize;
        if sel >= lang_choices.len() {
            return; // GTK_INVALID_LIST_POSITION or other transient state, not a real user pick
        }
        let new_lang = lang_choices[sel].0.to_string();
        if new_lang == current_lang_code_c {
            return; // re-selecting the language already active, nothing to do
        }
        let mut c = config::load_app_config();
        c.language = Some(new_lang);
        let _ = config::save_app_config(&c);

        // i18n::LANG is a OnceLock seeded once at startup, and every page is
        // built exactly once - there's no live re-render path to flip the
        // language in place. Relaunch immediately instead of leaving the user
        // staring at a dropdown that visibly did nothing: closing the window
        // alone doesn't restart the process when "minimize on close" is on
        // (confirmed this is what happened when this shipped - closing to
        // tray kept the old process, and old process kept the old language,
        // with no obvious way for the user to tell the two apart).
        //
        // The app is a single-instance GApplication (default flags, no
        // NON_UNIQUE) registered on the session D-Bus - spawning the
        // replacement before this process actually exits would just have it
        // hand off to the dying primary instance and quit immediately,
        // leaving no window at all. The replacement's typed internal argument
        // delays GTK initialization long enough for the D-Bus name to be freed.
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg(predator_sense_protocol::internal::DELAYED_APPLICATION_START_ARGUMENT)
                .spawn();
        }
        std::process::exit(0);
    });
    lang_row.append(&lang_dd);
    page.append(&lang_row);

    let beh_title = gtk::Label::new(Some(t("behavior")));
    beh_title.add_css_class("settings-section-title");
    beh_title.set_halign(gtk::Align::Start);
    beh_title.set_margin_top(16);
    page.append(&beh_title);

    let tray_row = create_setting_row(t("minimize_close"), t("minimize_desc"));
    let tray_switch = gtk::Switch::new();
    tray_switch.set_active(cfg.minimize_on_close);
    tray_switch.set_valign(gtk::Align::Center);
    tray_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.minimize_on_close = active;
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });
    tray_row.append(&tray_switch);
    page.append(&tray_row);

    // Auto apply
    let auto_row = create_setting_row(t("auto_apply"), t("auto_apply_desc"));
    let auto_switch = gtk::Switch::new();
    auto_switch.set_active(cfg.auto_apply_on_start);
    auto_switch.set_valign(gtk::Align::Center);
    auto_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.auto_apply_on_start = active;
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });
    auto_row.append(&auto_switch);
    page.append(&auto_row);

    // Custom icons (Dashboard + Temperaturas)
    let icons_row = create_setting_row(t("custom_icons"), t("custom_icons_desc"));
    let icons_switch = gtk::Switch::new();
    icons_switch.set_active(cfg.custom_icons_enabled);
    icons_switch.set_valign(gtk::Align::Center);
    icons_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.custom_icons_enabled = active;
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });
    icons_row.append(&icons_switch);
    page.append(&icons_row);

    // Opt-out for the live per-mode recolor (see `ui::window::build`'s
    // profile watcher) - no helper/hardware write of its own, so a plain
    // `connect_state_set` is enough, same as `custom_icons_enabled` above.
    let theme_row = create_setting_row(t("keep_default_theme_color"), t("keep_default_theme_color_desc"));
    let theme_switch = gtk::Switch::new();
    theme_switch.set_active(cfg.keep_default_theme_color);
    theme_switch.set_valign(gtk::Align::Center);
    theme_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.keep_default_theme_color = active;
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });
    theme_row.append(&theme_switch);
    page.append(&theme_row);

    // Eco Mode - caps volume/brightness at 40%, restores previous values on
    // off. Touches the privileged helper for the brightness half (see
    // `hardware::eco_mode` docs), so this runs off-thread like every other
    // helper-backed switch, not inline in `connect_state_set`. Only the
    // privileged work runs there: config.json is loaded, changed and saved
    // back here on the UI thread, where every save of it happens, so a
    // setting saved by another page while the polkit prompt waits is not
    // written over with the copy loaded before it.
    let eco_row = create_setting_row(t("eco_mode"), t("eco_mode_desc"));
    let eco_switch = gtk::Switch::new();
    eco_switch.set_active(cfg.eco_mode_enabled);
    eco_switch.set_valign(gtk::Align::Center);
    eco_switch.connect_state_set(move |switch, active| {
        switch.set_sensitive(false);
        let switch = switch.clone();
        background::run(
            move || {
                if active {
                    crate::hardware::eco_mode::enable().map(Some)
                } else {
                    let c = config::load_app_config();
                    crate::hardware::eco_mode::disable(
                        c.eco_mode_saved_volume_pct,
                        c.eco_mode_saved_brightness_pct,
                    )
                    .map(|()| None)
                }
            },
            move |result| {
                let mut c = config::load_app_config();
                match &result {
                    Ok(Some((volume, brightness))) => {
                        c.eco_mode_saved_volume_pct = *volume;
                        c.eco_mode_saved_brightness_pct = *brightness;
                    }
                    Ok(None) | Err(_) if !active => {
                        c.eco_mode_saved_volume_pct = None;
                        c.eco_mode_saved_brightness_pct = None;
                    }
                    _ => {}
                }
                if result.is_ok() {
                    c.eco_mode_enabled = active;
                }
                let _ = config::save_app_config(&c);
                switch.set_sensitive(true);
                // A failure (most likely: the polkit prompt for the
                // brightness half was dismissed) puts the switch back to
                // what it actually is now, not what the click asked for -
                // `set_state` rather than `set_active` so this does not
                // re-enter `connect_state_set` and retry.
                if result.is_err() {
                    switch.set_state(!active);
                }
            },
        );
        glib::Propagation::Proceed
    });
    eco_row.append(&eco_switch);
    page.append(&eco_row);

    // Start on boot
    let boot_row = create_setting_row(t("start_on_boot"), t("start_on_boot_desc"));
    let boot_switch = gtk::Switch::new();
    boot_switch.set_active(cfg.start_on_boot);
    boot_switch.set_valign(gtk::Align::Center);
    boot_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.start_on_boot = active;
        let _ = config::save_app_config(&c);
        config::set_autostart(active);
        glib::Propagation::Proceed
    });
    boot_row.append(&boot_switch);
    page.append(&boot_row);

    // Critical temperature alerts
    let alert_row = create_setting_row(t("temp_alert_setting"), t("temp_alert_desc"));
    let alert_switch = gtk::Switch::new();
    alert_switch.set_active(cfg.temp_alerts);
    alert_switch.set_valign(gtk::Align::Center);

    // The temperature that switch fires at. Built before the switch's handler
    // so the handler can grey it out: a threshold with alerts off is a control
    // that does nothing, and showing that is cheaper than a user wondering why
    // theirs never fires.
    let threshold_row =
        create_setting_row(t("temp_alert_threshold"), t("temp_alert_threshold_desc"));
    let threshold_label = gtk::Label::new(Some(&format!("{} \u{b0}C", cfg.temp_alert_c)));
    threshold_label.add_css_class("settings-row-desc");
    let threshold_scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        f64::from(crate::hardware::alerts::MIN_THRESHOLD_C),
        f64::from(crate::hardware::alerts::MAX_THRESHOLD_C),
        1.0,
    );
    threshold_scale.set_value(f64::from(cfg.temp_alert_c));
    threshold_scale.set_size_request(160, -1);
    threshold_scale.set_valign(gtk::Align::Center);
    threshold_scale.add_css_class("accent-scale");
    threshold_row.set_sensitive(cfg.temp_alerts);
    // A `GtkRange` handles the scroll wheel itself, so without this a wheel
    // tick while scrolling the page past it silently changes the temperature
    // the machine warns at.
    crate::ui::scroll_guard::redirect_scroll_to_page(&threshold_scale);
    {
        let lbl = threshold_label.clone();
        // The save waits for the drag to rest: each one parses, writes and
        // fsyncs config.json, and a drag sends a value per step.
        let (save, flush) = crate::ui::color_picker::debouncer(SLIDER_SAVE_DEBOUNCE_MS, {
            let scale = threshold_scale.downgrade();
            Rc::new(move || {
                if let Some(scale) = scale.upgrade() {
                    let mut c = config::load_app_config();
                    c.temp_alert_c = scale.value().round() as u8;
                    let _ = config::save_app_config(&c);
                }
            })
        });
        PENDING_SAVES.with(|pending| pending.borrow_mut().push(flush));
        threshold_scale.connect_value_changed(move |sc| {
            let celsius = sc.value().round() as u8;
            lbl.set_text(&format!("{} \u{b0}C", celsius));
            // In force immediately, before the save: the alert tick reads this
            // in-memory value, so the next reading is already judged against
            // the new threshold.
            crate::hardware::alerts::set_threshold_c(celsius);
            save();
        });
    }

    {
        let threshold_row = threshold_row.clone();
        alert_switch.connect_state_set(move |_, active| {
            let mut c = config::load_app_config();
            c.temp_alerts = active;
            let _ = config::save_app_config(&c);
            crate::hardware::alerts::set_enabled(active);
            threshold_row.set_sensitive(active);
            glib::Propagation::Proceed
        });
    }
    alert_row.append(&alert_switch);
    page.append(&alert_row);
    threshold_row.append(&threshold_label);
    threshold_row.append(&threshold_scale);
    page.append(&threshold_row);

    // The auto-profile switch and its two fall-back targets moved to the Mode
    // page, next to the mode-key cycles the rule actually reads. They were a
    // feature split across two pages with nothing saying so.

    // Persistent debug log (issue #7) - off by default, only meant for
    // remote debugging sessions like the one that motivated it.
    let log_row = create_setting_row(t("debug_logging"), t("debug_logging_desc"));
    let log_switch = gtk::Switch::new();
    log_switch.set_active(cfg.debug_logging);
    log_switch.set_valign(gtk::Align::Center);
    log_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.debug_logging = active;
        let _ = config::save_app_config(&c);
        crate::hardware::applog::set_enabled(active);
        // Best-effort: the hotkey daemon is a separate process and reads
        // this same config.json only at its own startup, so restart it to
        // pick the toggle up immediately. Harmless no-op if the service
        // isn't installed (e.g. running without the module).
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "restart", "predator-sense-hotkey.service"])
            .output();
        glib::Propagation::Proceed
    });
    log_row.append(&log_switch);
    page.append(&log_row);

    // Keep fan on Auto in Performance/Turbo (issue #41, TongkyakHermit) - off
    // by default, matching what the physical Predator/Turbo key does to the
    // firmware. Fan behaviour is a property of each mode's plan now, so the
    // switch rebinds the two modes it speaks for rather than being consulted
    // at profile-switch time; the reconciler picks the new plan up on its next
    // tick, so no daemon restart is needed here (unlike debug_logging above).
    let fan_auto_row = create_setting_row(
        t("keep_fan_auto_in_performance"),
        t("keep_fan_auto_in_performance_desc"),
    );
    let fan_auto_switch = gtk::Switch::new();
    fan_auto_switch.set_active(cfg.keep_fan_auto_in_performance);
    fan_auto_switch.set_valign(gtk::Align::Center);
    fan_auto_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.keep_fan_auto_in_performance = active;
        c.fan_plans = crate::hardware::fan::plans_with_keep_fan_auto(&c);
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });
    fan_auto_row.append(&fan_auto_switch);
    page.append(&fan_auto_row);

    // CPU power management opt-out (issue #57, dathide) - some users run a
    // separate CPU tuning tool (e.g. `tuned` with a custom profile) that
    // writes the same governor/EPP/turbo/min_perf sysfs files a profile
    // switch does here, so the two fight over the same knobs. Same
    // no-daemon-restart-needed reasoning as fan_auto_row above: set_profile()
    // reads this in-memory flag directly, so it takes effect on the very
    // next profile switch.
    let cpu_power_row = create_setting_row(t("manage_cpu_power"), t("manage_cpu_power_desc"));
    let cpu_power_switch = gtk::Switch::new();
    cpu_power_switch.set_active(cfg.manage_cpu_power);
    cpu_power_switch.set_valign(gtk::Align::Center);
    cpu_power_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.manage_cpu_power = active;
        let _ = config::save_app_config(&c);
        crate::hardware::profile::set_manage_cpu_power(active);
        glib::Propagation::Proceed
    });
    cpu_power_row.append(&cpu_power_switch);
    page.append(&cpu_power_row);

    // === Accessibility Section ===
    let acc_title = gtk::Label::new(Some(t("accessibility")));
    acc_title.add_css_class("settings-section-title");
    acc_title.set_halign(gtk::Align::Start);
    acc_title.set_margin_top(20);
    page.append(&acc_title);

    let font_row = create_setting_row(t("font_scale"), t("font_scale_desc"));
    let font_scale_label = gtk::Label::new(Some(&format!(
        "{}%",
        (cfg.font_scale * 100.0).round() as i32
    )));
    font_scale_label.add_css_class("settings-row-desc");
    let font_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 100.0, 150.0, 5.0);
    font_scale.set_value(cfg.font_scale * 100.0);
    font_scale.set_size_request(160, -1);
    font_scale.set_valign(gtk::Align::Center);
    font_scale.add_css_class("accent-scale");
    // Same reason as the threshold slider above: a wheel tick over an
    // unguarded `GtkRange` on a scrolling page rescales the whole app.
    crate::ui::scroll_guard::redirect_scroll_to_page(&font_scale);
    {
        let lbl = font_scale_label.clone();
        // Applied at once, saved once the drag rests (as the threshold above).
        let (save, flush) = crate::ui::color_picker::debouncer(SLIDER_SAVE_DEBOUNCE_MS, {
            let font_scale = font_scale.downgrade();
            Rc::new(move || {
                if let Some(font_scale) = font_scale.upgrade() {
                    let mut c = config::load_app_config();
                    c.font_scale = font_scale.value() / 100.0;
                    let _ = config::save_app_config(&c);
                }
            })
        });
        PENDING_SAVES.with(|pending| pending.borrow_mut().push(flush));
        font_scale.connect_value_changed(move |sc| {
            let pct = sc.value();
            let scale = pct / 100.0;
            lbl.set_text(&format!("{}%", pct.round() as i32));
            crate::apply_font_scale(scale);
            save();
        });
    }
    font_row.append(&font_scale_label);
    font_row.append(&font_scale);
    page.append(&font_row);

    // === AI Assistant Section (opt-in) ===
    // Enable/permission toggles live here (Settings), matching every other
    // opt-in feature's pattern; the actual chat/model-manager UI lives on
    // its own page (see ui/ai_page.rs) since it needs a lot more room.
    let ai_title = gtk::Label::new(Some(t("ai_assistant_title")));
    ai_title.add_css_class("settings-section-title");
    ai_title.set_halign(gtk::Align::Start);
    ai_title.set_margin_top(20);
    page.append(&ai_title);

    let ai_desc = gtk::Label::new(Some(t("ai_assistant_desc")));
    ai_desc.add_css_class("info-note");
    ai_desc.set_halign(gtk::Align::Start);
    ai_desc.set_wrap(true);
    page.append(&ai_desc);

    let ai_enable_row = create_setting_row(t("ai_assistant_enable"), t("ai_assistant_enable_desc"));
    let ai_enable_switch = gtk::Switch::new();
    ai_enable_switch.set_active(cfg.ai_assistant_enabled);
    ai_enable_switch.set_valign(gtk::Align::Center);
    ai_enable_row.append(&ai_enable_switch);
    page.append(&ai_enable_row);

    let ai_auto_row = create_setting_row(t("ai_auto_apply"), t("ai_auto_apply_desc"));
    let ai_auto_switch = gtk::Switch::new();
    ai_auto_switch.set_active(cfg.ai_auto_apply);
    ai_auto_switch.set_valign(gtk::Align::Center);
    ai_auto_switch.set_sensitive(cfg.ai_assistant_enabled);
    ai_auto_row.append(&ai_auto_switch);
    page.append(&ai_auto_row);
    ai_auto_switch.connect_state_set(move |_, active| {
        let mut c = config::load_app_config();
        c.ai_auto_apply = active;
        let _ = config::save_app_config(&c);
        glib::Propagation::Proceed
    });

    let ai_interval_row = create_setting_row(t("ai_check_interval"), t("ai_check_interval_desc"));
    let ai_interval_spin = gtk::SpinButton::with_range(1.0, 180.0, 1.0);
    ai_interval_spin.set_value(cfg.ai_check_interval_min as f64);
    ai_interval_spin.set_valign(gtk::Align::Center);
    ai_interval_spin.set_sensitive(cfg.ai_assistant_enabled);
    ai_interval_row.append(&ai_interval_spin);
    page.append(&ai_interval_row);
    ai_interval_spin.connect_value_changed(move |sp| {
        let mut c = config::load_app_config();
        c.ai_check_interval_min = sp.value() as u32;
        let _ = config::save_app_config(&c);
    });

    {
        let ai_auto_switch = ai_auto_switch.clone();
        let ai_interval_spin = ai_interval_spin.clone();
        ai_enable_switch.connect_state_set(move |_, active| {
            let mut c = config::load_app_config();
            c.ai_assistant_enabled = active;
            let _ = config::save_app_config(&c);
            ai_auto_switch.set_sensitive(active);
            ai_interval_spin.set_sensitive(active);
            glib::Propagation::Proceed
        });
    }

    // Module status
    // === Hardware Settings Section ===
    let hw_title = gtk::Label::new(Some(t("hw_settings")));
    hw_title.add_css_class("settings-section-title");
    hw_title.set_halign(gtk::Align::Start);
    hw_title.set_margin_top(20);
    page.append(&hw_title);

    // Hardware extras are capability-gated: shown only when the machine
    // actually exposes them. Battery limit needs sysfs threshold support;
    // LCD overdrive / boot animation / USB charging need EC access (/dev/ec).
    let caps = crate::hardware::capabilities::get();
    let mut hw_any = false;

    // Battery limiter
    if caps.battery_limit {
        hw_any = true;
        let bat_row = create_setting_row(t("bat_limiter"), t("bat_limiter_desc"));
        let bat_switch = gtk::Switch::new();
        bat_switch.set_active(crate::hardware::extras::get_battery_limiter());
        bat_switch.set_valign(gtk::Align::Center);
        bat_switch.connect_state_set(|_, active| {
            let _ = crate::hardware::extras::set_battery_limiter(active);
            // Persist so it can be re-applied on boot (issue #11) - the EC
            // resets charge_control_end_threshold on a full power cycle.
            let mut cfg = config::load_app_config();
            cfg.battery_limiter = active;
            let _ = config::save_app_config(&cfg);
            glib::Propagation::Proceed
        });
        bat_row.append(&bat_switch);
        page.append(&bat_row);
    }

    if caps.ec {
        hw_any = true;
        // LCD Overdrive
        let lcd_row = create_setting_row(t("lcd_overdrive"), t("lcd_overdrive_desc"));
        let lcd_switch = gtk::Switch::new();
        lcd_switch.set_valign(gtk::Align::Center);
        lcd_switch.set_sensitive(false);
        lcd_row.append(&lcd_switch);
        page.append(&lcd_row);

        // Boot animation
        let boot_row = create_setting_row(t("boot_anim"), t("boot_anim_desc"));
        let boot_switch = gtk::Switch::new();
        boot_switch.set_valign(gtk::Align::Center);
        boot_switch.set_sensitive(false);
        boot_row.append(&boot_switch);
        page.append(&boot_row);

        // USB charging
        let usb_row = create_setting_row(t("usb_charge"), t("usb_charge_desc"));
        let usb_switch = gtk::Switch::new();
        usb_switch.set_valign(gtk::Align::Center);
        usb_switch.set_sensitive(false);
        usb_row.append(&usb_switch);
        page.append(&usb_row);

        // The keyboard backlight auto-off switch moved to the Lighting page,
        // next to the light bar's equivalent, on the chassis that page serves
        // (ui::lighting_page). Every other machine still needs it here: that
        // page is not built for them, and without this row the firmware
        // timeout would have no control anywhere in the app.
        if !crate::hardware::capabilities::get().keyboard_rgb {
            let backlight_timeout_row =
                create_setting_row(t("backlight_timeout"), t("backlight_timeout_desc"));
            let backlight_timeout_switch = gtk::Switch::new();
            backlight_timeout_switch.set_valign(gtk::Align::Center);
            backlight_timeout_switch.set_sensitive(false);
            backlight_timeout_row.append(&backlight_timeout_switch);
            page.append(&backlight_timeout_row);
            background::run(
                || crate::hardware::extras::get_backlight_timeout(),
                move |enabled| {
                    backlight_timeout_switch.set_active(enabled);
                    backlight_timeout_switch.connect_state_set(|_, active| {
                        let _ = crate::hardware::extras::set_backlight_timeout(active);
                        glib::Propagation::Proceed
                    });
                    backlight_timeout_switch.set_sensitive(true);
                },
            );
        }

        // These reads each launch the EC helper and can take ~150 ms. Keep
        // the switches disabled until all states arrive off-thread, then
        // attach write handlers only after setting their initial values.
        background::run(
            || {
                (
                    crate::hardware::extras::get_lcd_overdrive(),
                    crate::hardware::extras::get_boot_animation(),
                    crate::hardware::extras::get_usb_charging(),
                )
            },
            move |(lcd_enabled, boot_enabled, usb_enabled)| {
                lcd_switch.set_active(lcd_enabled);
                lcd_switch.connect_state_set(|_, active| {
                    let _ = crate::hardware::extras::set_lcd_overdrive(active);
                    glib::Propagation::Proceed
                });
                lcd_switch.set_sensitive(true);

                boot_switch.set_active(boot_enabled);
                boot_switch.connect_state_set(|_, active| {
                    let _ = crate::hardware::extras::set_boot_animation(active);
                    glib::Propagation::Proceed
                });
                boot_switch.set_sensitive(true);

                usb_switch.set_active(usb_enabled);
                usb_switch.connect_state_set(|_, active| {
                    let _ = crate::hardware::extras::set_usb_charging(active);
                    glib::Propagation::Proceed
                });
                usb_switch.set_sensitive(true);
            },
        );
    }

    // Discrete GPU mode (MUX switch), decoded from the real Windows app
    // rather than mainline - gated by the sysfs attribute's own existence,
    // which `facer.c` only creates after successfully probing the WMI call
    // at module bind (see discrete_gpu.rs). Most Predator laptops have no
    // physical MUX switch at all, so this is expected to stay hidden on
    // most machines - it is not a sign of anything broken.
    if crate::hardware::discrete_gpu::is_available() {
        hw_any = true;
        let gpu_mode_row = create_setting_row(t("discrete_gpu_mode"), t("discrete_gpu_mode_desc"));
        let gpu_mode_switch = gtk::Switch::new();
        gpu_mode_switch.set_valign(gtk::Align::Center);
        gpu_mode_switch.set_active(
            crate::hardware::discrete_gpu::get()
                == Some(crate::hardware::discrete_gpu::GpuMode::DiscreteOnly),
        );
        gpu_mode_switch.connect_state_set(|_, active| {
            let mode = if active {
                crate::hardware::discrete_gpu::GpuMode::DiscreteOnly
            } else {
                crate::hardware::discrete_gpu::GpuMode::Hybrid
            };
            let _ = crate::hardware::discrete_gpu::set(mode);
            glib::Propagation::Proceed
        });
        gpu_mode_row.append(&gpu_mode_switch);
        page.append(&gpu_mode_row);
    }

    if !hw_any {
        let note = gtk::Label::new(Some(t("hw_extras_none")));
        note.add_css_class("info-note");
        note.set_halign(gtk::Align::Start);
        note.set_wrap(true);
        page.append(&note);
    }

    // === Module Section ===
    let mod_title = gtk::Label::new(Some(t("module_kernel")));
    mod_title.add_css_class("settings-section-title");
    mod_title.set_halign(gtk::Align::Start);
    mod_title.set_margin_top(24);
    page.append(&mod_title);

    let status = setup::check_status();
    let st_text = match &status {
        setup::ModuleStatus::Ready => t("module_status_ready"),
        setup::ModuleStatus::AlternativeDriver => t("module_status_alt_driver"),
        setup::ModuleStatus::NeedsFacerInstall => t("module_status_needs_install"),
        setup::ModuleStatus::NeedsFacerLoad => t("module_status_needs_load"),
        setup::ModuleStatus::MissingDependencies(_) => t("module_status_missing_deps"),
    };
    let mod_row = create_setting_row(t("status"), st_text);
    let dot = gtk::Label::new(Some("●"));
    dot.set_valign(gtk::Align::Center);
    let dot_ok = matches!(
        status,
        setup::ModuleStatus::Ready | setup::ModuleStatus::AlternativeDriver
    );
    dot.add_css_class(if dot_ok {
        "status-dot-ok"
    } else {
        "status-dot-off"
    });
    mod_row.append(&dot);
    page.append(&mod_row);

    if let Some(serial) = crate::hardware::extras::get_serial_number() {
        let serial_row = create_setting_row(t("serial_number"), &serial);
        let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
        copy_btn.set_tooltip_text(Some(t("copy")));
        copy_btn.add_css_class("flat");
        copy_btn.connect_clicked(move |_btn| {
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&serial);
            }
        });
        serial_row.append(&copy_btn);
        page.append(&serial_row);
    }

    if status != setup::ModuleStatus::Ready {
        let sl = gtk::Label::new(None);
        sl.add_css_class("status-label");
        let btn = gtk::Button::with_label(t("install_module"));
        btn.add_css_class("accent-button");
        btn.set_halign(gtk::Align::Start);
        btn.set_margin_top(8);
        let sl_c = sl.clone();
        btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            b.set_label(crate::i18n::t("installing"));
            let results = setup::full_setup();
            if let Some(r) = results.last() {
                sl_c.set_text(&r.message);
                sl_c.add_css_class(if r.success {
                    "status-success"
                } else {
                    "status-error"
                });
                if r.success {
                    b.set_label(crate::i18n::t("installed"));
                } else {
                    b.set_sensitive(true);
                    b.set_label(crate::i18n::t("try_again"));
                }
            }
        });
        page.append(&btn);
        page.append(&sl);
    }

    // === Settings backup ===
    //
    // Everything every page of this app writes lives in one config.json, and
    // the only copy of it is in the user's home. A reinstall, a distro hop or
    // a hand-edit that does not parse takes all of it at once: lighting
    // schemes, per-mode fan plans, mode-key cycles, saved colours. These two
    // rows are the smallest thing that makes that recoverable, which is also
    // why the import validates the file *before* it replaces anything rather
    // than after.
    let backup_title = gtk::Label::new(Some(t("settings_backup")));
    backup_title.add_css_class("settings-section-title");
    backup_title.set_halign(gtk::Align::Start);
    backup_title.set_margin_top(20);
    page.append(&backup_title);

    let backup_desc = gtk::Label::new(Some(t("settings_backup_desc")));
    backup_desc.add_css_class("settings-row-desc");
    backup_desc.set_halign(gtk::Align::Start);
    backup_desc.set_wrap(true);
    page.append(&backup_desc);

    // An empty `.status-label` still reserves its own padding and GTK has no
    // `:empty`, so this starts hidden and appears only once it has something
    // to say.
    let backup_status = gtk::Label::new(None);
    backup_status.add_css_class("status-label");
    backup_status.set_halign(gtk::Align::Start);
    backup_status.set_wrap(true);
    backup_status.set_visible(false);

    let export_row = create_setting_row(t("settings_export"), t("settings_export_desc"));
    let export_btn = gtk::Button::with_label(t("settings_export_button"));
    export_btn.set_valign(gtk::Align::Center);
    {
        let app = app.clone();
        let status = backup_status.clone();
        export_btn.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::new();
            dialog.set_title(crate::i18n::t("settings_export"));
            dialog.set_modal(true);
            dialog.set_initial_name(Some(config::suggested_export_filename().as_str()));
            dialog.set_filters(Some(&settings_file_filters()));
            let status = status.clone();
            dialog.save(
                app.active_window().as_ref(),
                gio::Cancellable::NONE,
                move |result| {
                    // `Err` here is the ordinary "closed the picker without
                    // choosing anything" case, not a failure worth reporting.
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    match config::export_app_config_to(&path) {
                        Ok(()) => set_backup_status(
                            &status,
                            &crate::i18n::tf(
                                "settings_export_done",
                                &[&path.display().to_string()],
                            ),
                            true,
                        ),
                        Err(error) => set_backup_status(
                            &status,
                            &crate::i18n::tf("settings_export_failed", &[&error]),
                            false,
                        ),
                    }
                },
            );
        });
    }
    export_row.append(&export_btn);
    page.append(&export_row);

    let import_row = create_setting_row(t("settings_import"), t("settings_import_desc"));
    let import_btn = gtk::Button::with_label(t("settings_import_button"));
    import_btn.set_valign(gtk::Align::Center);
    {
        let app = app.clone();
        let status = backup_status.clone();
        import_btn.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::new();
            dialog.set_title(crate::i18n::t("settings_import"));
            dialog.set_modal(true);
            dialog.set_filters(Some(&settings_file_filters()));
            let status = status.clone();
            let app = app.clone();
            dialog.open(
                app.active_window().as_ref(),
                gio::Cancellable::NONE,
                move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    flush_pending_saves();
                    // Checked while the user's own settings are still on disk.
                    // A file that would send the app to defaults must never
                    // get as far as replacing them.
                    let imported = match config::import_app_config_from(&path) {
                        Ok(imported) => imported,
                        Err(error) => {
                            set_backup_status(
                                &status,
                                &crate::i18n::tf("settings_import_failed", &[&error]),
                                false,
                            );
                            return;
                        }
                    };
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    confirm_and_replace_settings(&app, imported, &name, &status);
                },
            );
        });
    }
    import_row.append(&import_btn);
    page.append(&import_row);
    page.append(&backup_status);

    let about = gtk::Label::new(Some(t("about")));
    about.add_css_class("settings-section-title");
    about.set_halign(gtk::Align::Start);
    about.set_margin_top(24);
    page.append(&about);
    let about_t = gtk::Label::new(Some(&crate::i18n::tf(
        "about_text",
        &[env!("CARGO_PKG_VERSION")],
    )));
    about_t.add_css_class("about-text");
    about_t.set_halign(gtk::Align::Start);
    page.append(&about_t);

    scroll.set_child(Some(&page));
    scroll
}

pub(crate) fn create_setting_row(title: &str, desc: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("settings-row");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let t = gtk::Label::new(Some(title));
    t.add_css_class("settings-row-title");
    t.set_halign(gtk::Align::Start);
    let d = gtk::Label::new(Some(desc));
    d.add_css_class("settings-row-desc");
    d.set_halign(gtk::Align::Start);
    // Every other long-text label in the app wraps (dashboard_page.rs's spec
    // cards, ai_desc/note a few lines below, gpu/fan/rgb page hints...) -
    // this one never did. ~15 setting rows use this, some with genuinely
    // long descriptions (ai_auto_apply_desc, keep_fan_auto_in_performance_desc),
    // so without wrap the row's natural width is the full unwrapped line,
    // which is wider than the window can give it once the control on the
    // right (switch/dropdown) is accounted for - the text just overflows/
    // gets clipped instead of reflowing, the "less responsive than
    // Dashboard" symptom reported.
    d.set_wrap(true);
    text.append(&t);
    text.append(&d);
    row.append(&text);
    row
}

/// The `*.json` filter both settings pickers offer.
fn settings_file_filters() -> gio::ListStore {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(crate::i18n::t("settings_backup")));
    filter.add_suffix("json");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    filters
}

/// One line of feedback under the backup rows, in the success or error colour.
fn set_backup_status(label: &gtk::Label, text: &str, ok: bool) {
    label.set_text(text);
    label.remove_css_class("status-success");
    label.remove_css_class("status-error");
    label.add_css_class(if ok { "status-success" } else { "status-error" });
    label.set_visible(true);
}

/// Ask before replacing every setting at once, then do it and restart.
///
/// The confirmation is not ceremony: this is the only action in the app that
/// overwrites all of a user's settings in one go, and the file it overwrites
/// may be their only copy. The backup taken here is the safety net for the
/// case where the imported file turns out not to be the one they meant.
fn confirm_and_replace_settings(
    app: &adw::Application,
    imported: config::AppConfig,
    file_name: &str,
    status: &gtk::Label,
) {
    use libadwaita::prelude::*;

    let Some(parent) = app.active_window() else {
        return;
    };
    let dialog = adw::AlertDialog::new(
        Some(crate::i18n::t("settings_import_confirm_title")),
        Some(&crate::i18n::tf("settings_import_confirm_body", &[file_name])),
    );
    dialog.add_responses(&[
        ("cancel", crate::i18n::t("settings_import_cancel")),
        ("replace", crate::i18n::t("settings_import_replace")),
    ]);
    dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let status = status.clone();
    dialog.choose(&parent, gio::Cancellable::NONE, move |response| {
        if response != "replace" {
            return;
        }
        if let Err(error) = config::backup_app_config() {
            set_backup_status(
                &status,
                &crate::i18n::tf("settings_import_failed", &[&error]),
                false,
            );
            return;
        }
        if let Err(error) = config::save_app_config(&imported) {
            set_backup_status(
                &status,
                &crate::i18n::tf("settings_import_failed", &[&error]),
                false,
            );
            return;
        }
        // The same relaunch the language dropdown does, for the same reason.
        // Every page is built once from the config it was handed, and a good
        // half of these settings are pushed to hardware at startup, so
        // nothing short of a restart can honestly claim to have applied them.
        // The typed internal argument delays GTK initialization long enough
        // for this process to free the single-instance D-Bus name.
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg(predator_sense_protocol::internal::DELAYED_APPLICATION_START_ARGUMENT)
                .spawn();
        }
        std::process::exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::{next_pulse_step, pulse_phase, sidebar_takes_arrows, ArrowFocus, PULSE_STEPS};

    /// The pulse in whole steps goes through the phases the old `+= 0.12, -1.0 past 1.0`
    /// float did, to float noise, and comes back to the start after 25 ticks.
    #[test]
    fn the_neon_pulse_steps_through_the_old_phases() {
        let pulse = |p: f64| (p * 2.0 * std::f64::consts::PI).sin();
        let (mut old, mut step) = (0.0f64, 0);
        let mut seen = std::collections::BTreeSet::new();
        for tick in 1..=200 {
            old += 0.12;
            if old > 1.0 {
                old -= 1.0;
            }
            step = next_pulse_step(step);
            seen.insert(step);
            assert!(step < PULSE_STEPS);
            assert!(
                (pulse(old) - pulse(pulse_phase(step))).abs() < 1e-9,
                "tick {tick}: {old} against step {step}"
            );
        }
        assert_eq!(seen.len(), PULSE_STEPS);
        assert_eq!((0..PULSE_STEPS).fold(0, |s, _| next_pulse_step(s)), 0);
    }

    #[test]
    fn up_and_down_move_the_sidebar_only_without_a_focused_page_widget() {
        assert!(sidebar_takes_arrows(ArrowFocus::Nowhere));
        assert!(sidebar_takes_arrows(ArrowFocus::Sidebar));
        assert!(
            !sidebar_takes_arrows(ArrowFocus::Elsewhere),
            "a focused slider, list, curve chart, mode bar or key cursor keeps its arrows"
        );
    }
}

//! Stable names and protocol values shared by the installer and its service modes.
//!
//! Keeping these values here makes changes to the on-disk contract reviewable and prevents the
//! installer, GUI integration and systemd units from silently drifting apart.

pub(crate) mod app {
    pub use predator_sense_protocol::application::{
        DBUS_ACTIVATE_ACTION_METHOD, DBUS_ACTIVATE_METHOD, DBUS_ID, DBUS_OBJECT_PATH,
        KEYBOARD_BRIGHTNESS_DOWN, KEYBOARD_BRIGHTNESS_KEY_ACTION, KEYBOARD_BRIGHTNESS_UP,
    };

    pub const VERSION: &str = env!("CARGO_PKG_VERSION");
    pub const DISPLAY_NAME: &str = "Predator Sense";
    pub const DEFAULT_DISPLAY: &str = ":0";
    pub const ICON_NAME: &str = "predator-sense";
}

pub(crate) mod binary {
    pub use predator_sense_protocol::binary::*;
}

pub(crate) mod path {
    pub use predator_sense_protocol::path::*;

    /// Named after the application id, not the binary. GNotification resolves
    /// a notification's name and icon by looking for `<app id>.desktop`, so a
    /// mismatch here means a notification with no icon, or on some backends no
    /// notification at all.
    pub const DESKTOP_ENTRY: &str = "/usr/share/applications/com.predator.sense.desktop";
    /// What the entry was called before that. Removed on install and uninstall
    /// so an upgrade does not leave the app listed twice.
    pub const LEGACY_DESKTOP_ENTRY: &str = "/usr/share/applications/predator-sense.desktop";
    pub const ICON: &str = "/usr/share/icons/hicolor/128x128/apps/predator-sense.png";
    pub const ICON_THEME: &str = "/usr/share/icons/hicolor";
    pub const POLKIT_POLICY: &str = "/usr/share/polkit-1/actions/com.predator.sense.policy";
    pub const POLKIT_RULE: &str = "/etc/polkit-1/rules.d/49-predator-sense.rules";
    pub const HID_UDEV_RULE: &str = "/etc/udev/rules.d/99-predator-hid-rgb.rules";
    pub const EC_UDEV_RULE: &str = "/etc/udev/rules.d/99-predator-ec.rules";
    /// Rules that give the active local session's user access to a node
    /// (`TAG+="uaccess"`). Numbered below systemd's `73-seat-late.rules`,
    /// which applies that tag: a uaccess tag set after it does nothing.
    pub const SEAT_UDEV_RULE: &str = "/etc/udev/rules.d/70-predator-sense-uaccess.rules";
    /// Fn+F9/F10 keyboard-illumination fix for the PH315-54 only (issue
    /// #64) - see `install::keyboard_hwdb_fix_for`.
    pub const KEYBOARD_HWDB_FIX: &str = "/etc/udev/hwdb.d/70-predator-sense-keyboard.hwdb";
    pub const MODULES_LOAD: &str = "/etc/modules-load.d/facer.conf";
    pub const MODPROBE_CONFIG: &str = "/etc/modprobe.d/predator-sense.conf";
    pub const HOTKEY_UNIT: &str = "predator-sense-hotkey.service";
    pub const BOOT_UNIT: &str = "/etc/systemd/system/predator-sense-boot-apply.service";
    pub const BOOT_UNIT_NAME: &str = "predator-sense-boot-apply.service";
    pub const OS_RELEASE: &str = "/etc/os-release";
    pub const PRODUCT_NAME: &str = "/sys/class/dmi/id/product_name";
    pub const PROC_DIR: &str = "/proc";
    pub const PROC_SELF_EXE: &str = "/proc/self/exe";
    pub const PROC_MODULES: &str = "/proc/modules";
    pub const APPLICATIONS_DIR: &str = "/usr/share/applications";
    pub const RUNTIME_USER_DIR: &str = "/run/user";
    pub const KERNEL_MODULES_DIR: &str = "/lib/modules";
    pub const DKMS_SOURCE_DIR: &str = "/usr/src";
    pub const REAL_SYSFS: &str = "/sys";
    pub const EC_DEVICE: &str = "/dev/ec";
    pub const KEYBOARD_DEVICE: &str = "/dev/acer-gkbbl-0";
    pub const STATIC_KEYBOARD_DEVICE: &str = "/dev/acer-gkbbl-static-0";
    pub const INPUT_DEVICES: &str = "/proc/bus/input/devices";
    pub const INPUT_DEVICE_DIR: &str = "/dev/input";
    pub const HIDRAW_CLASS: &str = "/sys/class/hidraw";
    pub const DEVICE_DIR: &str = "/dev";

    /// GRUB's own config source, edited (never `grub.cfg` itself, which is
    /// generated) to point `GRUB_BACKGROUND` at a custom splash image. World-
    /// readable (0644) on every distro this was checked against, so the GUI
    /// reads it directly; only the write needs root.
    pub const GRUB_DEFAULTS: &str = "etc/default/grub";
    /// One-time snapshot of `GRUB_DEFAULTS`, taken before this app's first
    /// edit and never overwritten again - manual recovery net if a user ever
    /// needs the exact pre-app file back, independent of `grub-splash-reset`
    /// (which only undoes what this app itself added).
    pub const GRUB_DEFAULTS_BACKUP: &str = "etc/default/grub.predator-sense-bak";
    /// Where `grub.cfg` actually lives, checked in this order: Debian/Arch,
    /// then Fedora/RHEL/openSUSE's `grub2` naming. Whichever exists first is
    /// also where the staged splash image is written, so it always sits next
    /// to the config that references it.
    pub const GRUB_CFG_CANDIDATES: [&str; 2] = ["boot/grub/grub.cfg", "boot/grub2/grub.cfg"];
}

pub(crate) mod service {
    pub const HOTKEY_DESCRIPTION: &str = "Predator Sense Hotkey Listener";
    pub const BOOT_DESCRIPTION: &str =
        "Predator Sense - Reapply persisted battery settings at boot";
    pub const TRAY_ID: &str = "com.predator.sense.tray";
}

pub(crate) mod mode {
    pub const EXECUTABLE: u32 = 0o755;
    pub const REGULAR_FILE: u32 = 0o644;
}

pub(crate) mod command {
    pub const APT_GET: &str = "apt-get";
    pub const CARGO: &str = "cargo";
    pub const CLANG: &str = "clang";
    pub const CHOWN: &str = "chown";
    pub const CURL: &str = "curl";
    pub const DEPMOD: &str = "depmod";
    pub const DKMS: &str = "dkms";
    pub const DNF: &str = "dnf";
    pub const ENV: &str = "env";
    pub const GDBUS: &str = "gdbus";
    pub const GTK_UPDATE_ICON_CACHE: &str = "gtk-update-icon-cache";
    /// Debian/Ubuntu convenience wrapper around `grub-mkconfig`, checked
    /// first when present since it already knows its own output path.
    pub const UPDATE_GRUB: &str = "update-grub";
    /// Arch/Debian's generator, invoked with an explicit `-o` when
    /// `update-grub` is not present.
    pub const GRUB_MKCONFIG: &str = "grub-mkconfig";
    /// Fedora/RHEL/openSUSE's identically-behaved generator, under its own
    /// `grub2`-prefixed name.
    pub const GRUB2_MKCONFIG: &str = "grub2-mkconfig";
    pub const LLD: &str = "ld.lld";
    pub const MODPROBE: &str = "modprobe";
    pub const NVIDIA_SMI: &str = "nvidia-smi";
    pub const PACMAN: &str = "pacman";
    pub const PKG_CONFIG: &str = "pkg-config";
    pub const RMMOD: &str = "rmmod";
    pub const SUDO: &str = "sudo";
    pub const SYSTEMCTL: &str = "systemctl";
    pub const SYSTEMD_HWDB: &str = "systemd-hwdb";
    pub const TAR: &str = "tar";
    pub const UDEVADM: &str = "udevadm";
    pub const UNAME: &str = "uname";
    pub const UPDATE_DESKTOP_DATABASE: &str = "update-desktop-database";
    pub const USERMOD: &str = "usermod";
    pub const ZYPPER: &str = "zypper";
}

pub(crate) mod hardware {
    pub const PREDATOR_KEY_CODE: u16 = 425;
    pub const PHN16_72_PREDATOR_KEY_CODE: u16 = 148;
    pub const INPUT_EVENT_KEY: u16 = 1;
    pub const INPUT_VALUE_PRESS: i32 = 1;
    pub const INPUT_DEVICE_NAMES: [&str; 2] = ["Acer WMI hotkeys", "AT Translated Set 2 keyboard"];

    pub const RGB_ZONE_COUNT: usize = 4;
    pub const RGB_ZONE_MASKS: [u8; RGB_ZONE_COUNT] = [0x01, 0x02, 0x04, 0x08];
    pub const RGB_MIN_BRIGHTNESS: i64 = 0;
    pub const RGB_MAX_BRIGHTNESS: i64 = 100;
    pub const RGB_MIN_CHANNEL: i64 = 0;
    pub const RGB_MAX_CHANNEL: i64 = 255;
    pub const RGB_DEFAULT_SPEED: u8 = 4;
    pub const RGB_MAX_SPEED: u8 = 9;
    pub const HID_NAME_MATCH: &str = "ENEK5130";
    pub const HID_VENDOR: &str = "00000CF2";
    pub const HID_PRODUCT: &str = "00005130";

    /// Embedded controller exposed as an I2C-HID device, separate from the
    /// ENEK5130 RGB controller above. The Windows service talks to it as
    /// `acer::KYD100::EcHID`.
    ///
    /// The vendor is Acer's and is stable; the product is what was measured on
    /// a Predator PHN16-73 and is expected to vary across models, so both -
    /// and the report below - can be overridden per machine through
    /// `~/.config/predator-sense/mode_key.json` (see `hotkey::ModeKey`).
    pub const EC_HID_VENDOR: &str = "00001025";
    pub const EC_HID_PRODUCT: &str = "0000174B";

    /// Input report the EC sends when the physical mode-switch key is pressed.
    ///
    /// Captured on a Predator PHN16-73: report id 0x04, payload 0x85 0xff, one
    /// report per press with no separate release. The key produces **no**
    /// input-subsystem event at all - `hid-generic` has nothing to map it to -
    /// which is exactly why it appears dead on Linux while the PredatorSense
    /// key (a WMI hotkey, already handled) works.
    pub const EC_HID_MODE_KEY_REPORT: [u8; 3] = [0x04, 0x85, 0xff];

    /// Below this the firmware silently refuses to switch modes, per the
    /// model's manual. Reported so the key does not just look broken.
    pub const MODE_KEY_MIN_BATTERY_PERCENT: u32 = 40;
    pub const HID_REPORT_TARGET_LIST: u8 = 0xa1;
    pub const HID_REPORT_TARGET_SELECT: u8 = 0xa2;
    pub const HID_REPORT_TARGET_CAPABILITIES: u8 = 0xa3;
    pub const HID_REPORT_LIGHTING: u8 = 0xa4;
    pub const HID_TARGET_KEYBOARD: u8 = 0x21;
    pub const HID_TARGET_COVER_LOGO: u8 = 0x83;
    pub const HID_MODE_STATIC: u8 = 0x02;
    pub const HID_MODE_BREATH: u8 = 0x04;
    pub const HID_MODE_NEON: u8 = 0x05;
    pub const ENEK5130_MODE_WAVE: u8 = 0x07;
    pub const ENEK5130_MODE_ZOOM: u8 = 0x09;
    pub const ENEK5130_MODE_METEOR: u8 = 0x0a;
    pub const HID_COVER_LOGO_STATIC_FLAG: u8 = 0x01;
    pub const HID_COVER_LOGO_EFFECT_FLAG: u8 = 0x02;
    pub const HID_GENERIC_KEYBOARD_EFFECT_FLAG: u8 = 0x02;
    pub const ENEK5130_KEYBOARD_NEUTRAL_DIRECTION: u8 = 0x00;
    pub const ENEK5130_DIRECTION_LEFT_TO_RIGHT: u8 = 0x01;
    pub const ENEK5130_DIRECTION_RIGHT_TO_LEFT: u8 = 0x02;
    pub const HID_TARGET_LIST_REPORT_LEN: usize = 11;
    pub const HID_TARGET_CAPABILITIES_REPORT_LEN: usize = 9;
    pub const HID_TARGET_CAPABILITIES_MIN_LEN: usize = 6;
    pub const HID_TARGET_MAX_ZONES: u8 = 16;
    pub const HID_FEATURE_REPORT_LEN: usize = 11;
    pub const HID_FEATURE_RESERVED: u8 = 0x00;
    pub const HID_IOCTL_READ_WRITE: libc::c_ulong = 0xc000_0000;
    pub const HID_IOCTL_LENGTH_SHIFT: u32 = 16;
    pub const HID_IOCTL_TYPE: libc::c_ulong = (b'H' as libc::c_ulong) << 8;
    pub const HID_IOCTL_SET_FEATURE: libc::c_ulong = 0x06;
    pub const HID_IOCTL_GET_FEATURE: libc::c_ulong = 0x07;

    pub const CPU_PERCENT_MIN: u16 = 0;
    pub const CPU_PERCENT_MAX: u16 = predator_sense_protocol::helper::PERCENT_MAX;
    pub const GPU_POWER_MIN_WATTS: u16 = 1;
    pub const GPU_POWER_MAX_WATTS: u16 = 1000;
    pub const PWM_MIN: u16 = 0;
    pub const PWM_MAX: u16 = predator_sense_protocol::helper::PWM_VALUE_MAX;
    pub const PWM_ENABLE_MIN: u16 = 0;
    pub const PWM_ENABLE_MAX: u16 = 2;
    pub const BATTERY_LIMIT_ENABLED: &str = "80";
    pub const BATTERY_LIMIT_DISABLED: &str = "100";
    pub const BATTERY_LIMIT_ENABLED_PERCENT: u16 =
        predator_sense_protocol::helper::BATTERY_LIMIT_ENABLED_PERCENT;
    pub const BATTERY_LIMIT_DISABLED_PERCENT: u16 =
        predator_sense_protocol::helper::BATTERY_LIMIT_DISABLED_PERCENT;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u64)]
    pub enum EcRegister {
        CoolBoost = 0x10,
        BootAnimation = 0x1a,
        UsbCharging = 0x1b,
        CpuFanMode = 0x21,
        GpuFanMode = 0x22,
        LcdOverdrive = 0x29,
    }

    impl EcRegister {
        pub const fn offset(self) -> u64 {
            self as u64
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum FanPreset {
        Automatic,
        Maximum,
    }

    impl FanPreset {
        pub const fn ec_values(self) -> [(EcRegister, u8); 2] {
            match self {
                Self::Automatic => [
                    (EcRegister::CpuFanMode, 0x50),
                    (EcRegister::GpuFanMode, 0x54),
                ],
                Self::Maximum => [
                    (EcRegister::CpuFanMode, 0x60),
                    (EcRegister::GpuFanMode, 0x58),
                ],
            }
        }

        pub const fn from_cpu_register(value: u8) -> Option<Self> {
            match value {
                0x50 => Some(Self::Automatic),
                0x60 => Some(Self::Maximum),
                _ => None,
            }
        }

        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Automatic => "auto",
                Self::Maximum => "max",
            }
        }
    }
}

pub(crate) mod timing {
    pub const HOTKEY_DEBOUNCE_SECS: u64 = 1;
    pub const HOTKEY_INITIAL_DEBOUNCE_SECS: u64 = 2;
    pub const HOTKEY_POLL_MS: i32 = 5_000;
    pub const RESUME_THRESHOLD_SECS: f64 = 0.5;
    pub const LIGHTING_RESTORE_RETRY_DELAYS_SECS: [u64; 3] = [0, 1, 2];
    pub const SERVICE_RESTART_SECS: u64 = 5;
    /// Give up after this many failed starts inside the interval, so a session
    /// that predates the `input` group change is not restarted forever (#81).
    pub const SERVICE_START_LIMIT_BURST: u32 = 5;
    pub const SERVICE_START_LIMIT_INTERVAL_SECS: u64 = 300;
    pub const PROCESS_SHUTDOWN_GRACE_SECS: u64 = 1;
    /// How long an upgrade waits in all, the grace above included, for the
    /// services it stopped to exit before it says it could not stop them.
    /// The helper takes longer than the others: on SIGTERM it waits up to
    /// `helper::IN_FLIGHT_WAIT` (3 s) for a command in flight, then hands back
    /// the keyboard's idle timer if it switched that off itself, before it
    /// exits.
    pub const PROCESS_STOP_WAIT_SECS: u64 = 5;
    /// How often that wait looks again.
    pub const PROCESS_STOP_POLL_MS: u64 = 100;
}

pub(crate) mod installer {
    pub const DEFAULT_DESKTOP_USER_UID: u32 = 1000;
    pub const COMPLETE_PERCENT: usize = 100;
    pub const APT_CONFIG_OPTION: &str = "-o";
    pub const APT_LOCK_TIMEOUT_KEY: &str = "DPkg::Lock::Timeout";
    pub const APT_LOCK_TIMEOUT_SECS: u64 = 120;
}

pub(crate) mod logging {
    pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
    pub const BACKUP_COUNT: u8 = 3;
}

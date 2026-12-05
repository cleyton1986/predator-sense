//! Dedicated WMI rear cover logo supported by facer.

use std::path::Path;

use predator_sense_protocol::{
    cover_logo::{State, SYSFS_ATTR},
    helper::Action,
};

use crate::config::{AppConfig, CoverLogoSettings};
use crate::hardware::lighting_model::SetupKind;
use crate::hardware::rgb::RgbConfig;
use crate::hardware::rgb::RgbMode;

pub fn is_available() -> bool {
    Path::new("/sys").join(SYSFS_ATTR).is_file()
}

pub fn read() -> Option<State> {
    State::read(Path::new("/sys"))
}

/// Seed the newly supported logo from the actual firmware state, without
/// replacing existing lighting setups or modifying the hardware.
pub fn import_initial_state(cfg: &mut AppConfig, state: State) -> bool {
    if cfg.cover_logo.is_some() {
        return false;
    }

    let [red, green, blue] = state.rgb;

    let recorded = CoverLogoSettings {
        enabled: state.enabled,
        config: RgbConfig {
            mode: RgbMode::Static,
            brightness: state.brightness,
            red,
            green,
            blue,
            ..RgbConfig::default()
        },
    };

    // An initially dark logo must stay dark. Give its unsaved manual
    // setups a usable brightness for the next explicit switch-on.
    let mut initial = recorded.clone();

    if initial.config.brightness == 0 {
        initial.enabled = false;
        initial.config.brightness = 100;
    }

    cfg.cover_logo = Some(recorded);

    for lighting in cfg.lighting_modes.values_mut() {
        if lighting.preset.is_some() {
            continue;
        }

        if let SetupKind::Manual(manual) = &mut lighting.setup.kind {
            if manual.cover_logo.is_none() {
                lighting.setup.brightness.logo = initial.config.brightness;
                manual.cover_logo = Some(initial.clone());
            }
        }
    }

    true
}

fn requested_state(settings: &CoverLogoSettings) -> Result<State, String> {
    let config = &settings.config;

    if config.mode != RgbMode::Static {
        return Err("WMI cover logo supports only static lighting".into());
    }

    let enabled = settings.enabled && config.brightness > 0;

    Ok(State {
        rgb: [config.red, config.green, config.blue],
        brightness: if enabled {
            config.brightness.min(100)
        } else {
            0
        },
        enabled,
    })
}

pub fn apply(settings: &CoverLogoSettings) -> Result<(), String> {
    let requested = requested_state(settings)?;

    if !is_available() {
        return Err("WMI cover logo not detected".into());
    }

    // Avoid unnecessary firmware writes when the requested state is
    // already present, without relying on the saved configuration.
    if read() == Some(requested) {
        return Ok(());
    }

    let value = requested.wire_value();

    super::helper::execute(Action::CoverLogo, &[&value])?;

    match read() {
        Some(actual) if actual == requested => Ok(()),
        Some(actual) => Err(format!(
            "WMI cover logo readback mismatch: requested {}, received {}",
            value,
            actual.wire_value()
        )),
        None => Err("WMI cover logo readback failed".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::rgb::RgbConfig;

    fn settings(brightness: u8, enabled: bool) -> CoverLogoSettings {
        CoverLogoSettings {
            enabled,
            config: RgbConfig {
                mode: RgbMode::Static,
                red: 36,
                green: 0,
                blue: 255,
                brightness,
                ..RgbConfig::default()
            },
        }
    }

    #[test]
    fn converts_static_colour_and_brightness() {
        assert_eq!(
            requested_state(&settings(50, true)).unwrap().wire_value(),
            "2400ff,50,1"
        );
    }

    #[test]
    fn disabled_logo_preserves_colour() {
        assert_eq!(
            requested_state(&settings(100, false)).unwrap().wire_value(),
            "2400ff,0,0"
        );
    }

    #[test]
    fn zero_brightness_switches_logo_off() {
        assert_eq!(
            requested_state(&settings(0, true)).unwrap().wire_value(),
            "2400ff,0,0"
        );
    }

    #[test]
    fn brightness_is_bounded() {
        assert_eq!(
            requested_state(&settings(200, true)).unwrap().wire_value(),
            "2400ff,100,1"
        );
    }

    #[test]
    fn unsupported_effects_are_rejected() {
        let mut config = settings(100, true);

        for mode in [RgbMode::Breath, RgbMode::Neon] {
            config.config.mode = mode;
            assert!(requested_state(&config).is_err());
        }
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use crate::hardware::lighting_model::{
        LightingPreset, LightingSetup, ManualSetup,
    };
    use crate::hardware::profile::PowerProfile;

    #[test]
    fn imports_existing_firmware_colour_into_unconfigured_modes() {
        let mut cfg = AppConfig::default();
        let state = State::parse("2400ff,50,1").unwrap();

        assert!(import_initial_state(&mut cfg, state));

        let record = cfg.cover_logo.as_ref().unwrap();

        assert_eq!(requested_state(record).unwrap(), state);

        for lighting in cfg.lighting_modes.values() {
            let SetupKind::Manual(manual) = &lighting.setup.kind else {
                panic!("expected manual setup");
            };

            assert_eq!(lighting.setup.brightness.logo, 50);
            assert_eq!(
                requested_state(manual.cover_logo.as_ref().unwrap()).unwrap(),
                state
            );
        }
    }

    #[test]
    fn initially_disabled_logo_stays_off() {
        let mut cfg = AppConfig::default();
        let state = State::parse("2400ff,0,0").unwrap();

        assert!(import_initial_state(&mut cfg, state));

        let record = cfg.cover_logo.as_ref().unwrap();

        assert!(!record.enabled);
        assert_eq!(record.config.brightness, 0);

        for lighting in cfg.lighting_modes.values() {
            let SetupKind::Manual(manual) = &lighting.setup.kind else {
                panic!("expected manual setup");
            };

            let logo = manual.cover_logo.as_ref().unwrap();

            assert!(!logo.enabled);
            assert_eq!(lighting.setup.brightness.logo, 100);
            assert_eq!(requested_state(logo).unwrap(), state);
        }
    }

    #[test]
    fn existing_modes_and_presets_are_preserved() {
        let mut cfg = AppConfig::default();

        let existing = CoverLogoSettings {
            enabled: false,
            config: RgbConfig {
                red: 255,
                green: 0,
                blue: 0,
                ..RgbConfig::default()
            },
        };

        cfg.lighting_modes
            .get_mut(&PowerProfile::Quiet)
            .unwrap()
            .setup = LightingSetup::from_manual(ManualSetup {
                cover_logo: Some(existing),
                ..ManualSetup::default()
            });

        let preset = LightingPreset {
            name: "Existing preset".into(),
            setup: LightingSetup::default(),
        };

        cfg.lighting_presets.push(preset.clone());

        let balanced = cfg.lighting_modes
            .get_mut(&PowerProfile::Balanced)
            .unwrap();

        balanced.preset = Some(preset.name.clone());
        balanced.setup = preset.setup.clone();

        let quiet_before = cfg.lighting_modes[&PowerProfile::Quiet].clone();
        let balanced_before = cfg.lighting_modes[&PowerProfile::Balanced].clone();
        let presets_before = cfg.lighting_presets.clone();

        assert!(import_initial_state(
            &mut cfg,
            State::parse("2400ff,100,1").unwrap()
        ));

        assert_eq!(cfg.lighting_modes[&PowerProfile::Quiet], quiet_before);
        assert_eq!(
            cfg.lighting_modes[&PowerProfile::Balanced],
            balanced_before
        );
        assert_eq!(cfg.lighting_presets, presets_before);
    }

    #[test]
    fn initial_import_does_not_replace_a_saved_record() {
        let mut cfg = AppConfig::default();

        assert!(import_initial_state(
            &mut cfg,
            State::parse("2400ff,100,1").unwrap()
        ));

        let original = cfg.cover_logo.clone();
        let modes = cfg.lighting_modes.clone();

        assert!(!import_initial_state(
            &mut cfg,
            State::parse("ff0000,50,1").unwrap()
        ));

        assert_eq!(cfg.cover_logo, original);
        assert_eq!(cfg.lighting_modes, modes);
    }
}

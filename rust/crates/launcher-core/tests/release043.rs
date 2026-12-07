use launcher_core::settings::{
    AccelerationMode, RayReconstructionMode, Settings, SrTierMode, SuperResolutionMode,
    valid_toggle_key,
};

#[test]
fn old_preferences_keep_values_and_receive_safe_defaults() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    for key in [
        "dlssg_mode",
        "xessfg_mode",
        "ray_reconstruction",
        "sr_tiers",
        "debug_hud",
        "toggle_official_key",
        "marker_x",
        "marker_y",
        "marker_scale",
        "frame_timing",
    ] {
        value.as_object_mut().unwrap().remove(key);
    }
    value["super_resolution"] = serde_json::json!("MInt8");
    value["level"] = serde_json::json!(3);
    let settings: Settings = serde_json::from_value(value).unwrap();
    assert_eq!(settings.super_resolution, SuperResolutionMode::MInt8);
    assert_eq!(settings.level, 3);
    assert_eq!(settings.dlssg_mode, AccelerationMode::Quality);
    assert_eq!(settings.ray_reconstruction, RayReconstructionMode::Off);
    assert!(!settings.debug_hud);
    assert_eq!(settings.marker_scale, 3);
    assert_eq!(
        serde_json::from_str::<Settings>(&serde_json::to_string(&settings).unwrap()).unwrap(),
        settings
    );
}

#[test]
fn every_sr_mode_and_tier_roundtrips() {
    for mode in SuperResolutionMode::ALL {
        let settings = Settings {
            super_resolution: mode,
            enabled: false,
            ray_reconstruction: RayReconstructionMode::Performance,
            dlssg_mode: AccelerationMode::Performance,
            xessfg_mode: AccelerationMode::Quality,
            debug_hud: true,
            toggle_official_key: "F9".into(),
            marker_x: 65535,
            marker_y: 0,
            marker_scale: 8,
            frame_timing: true,
            ..Settings::default()
        };
        let imported = Settings::from_effective_ini(&settings.render("id").unwrap()).unwrap();
        assert_eq!(imported, settings);
        for tier in SrTierMode::ALL {
            let settings = Settings {
                sr_tiers: [*tier; 6],
                ..settings.clone()
            };
            let imported = Settings::from_effective_ini(&settings.render("id").unwrap()).unwrap();
            assert_eq!(imported, settings);
        }
    }
}

#[test]
fn mixed_families_and_invalid_diagnostics_are_rejected() {
    let mut settings = Settings {
        super_resolution: SuperResolutionMode::AutoPerf,
        ..Settings::default()
    };
    settings.sr_tiers[1] = SrTierMode::MInt8;
    assert!(settings.validate().is_err());
    settings.sr_tiers[1] = SrTierMode::MFp16;
    settings.validate().unwrap();
    settings.marker_scale = 0;
    assert!(settings.validate().is_err());
    for key in [
        "",
        "0",
        "F1",
        "F24",
        "Insert",
        "PageDown",
        "ScrollLock",
        "A",
        "9",
        "0x78",
        "120",
    ] {
        assert!(valid_toggle_key(key), "{key}");
    }
    for key in ["F25", "999", "Ctrl+F9", "a\nMode=On", "0x100"] {
        assert!(!valid_toggle_key(key), "{key}");
    }
}

#[test]
fn effective_custom_ini_controls_resources_independently_of_fg() {
    let mut settings = Settings { custom_ini: Some("[General]\nEnabled=0\n[SuperResolution]\nMode=Auto-PERF\n[RayReconstruction]\nMode=Mixed\n".into()), ..Settings::default() };
    assert!(settings.requires_super_resolution_resources());
    assert!(settings.requires_ray_reconstruction_resources());
    let text = settings.render("id").unwrap();
    assert!(text.ends_with(settings.custom_ini.as_ref().unwrap()));
    settings.custom_ini =
        Some("[SuperResolution]\nMode=Off\n[RayReconstruction]\nMode=Off\n".into());
    assert!(!settings.requires_super_resolution_resources());
    assert!(!settings.requires_ray_reconstruction_resources());
}

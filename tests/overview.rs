use motionwm::config::{AppearanceSection, MotionConfig, OverviewSection};
use motionwm::layout::{MonitorSpec, Rect};
use motionwm::model::WorkspaceModel;

fn monitor(id: &str, x: i32, width: i32, height: i32) -> MonitorSpec {
    MonitorSpec {
        id: id.into(),
        monitor_rect: Rect::new(x, 0, width, height),
        work_rect: Rect::new(x, 0, width, height),
        dpi: 96,
        inner_gap_logical_px: 10,
        outer_gap_logical_px: 10,
        initial_workspace: 1,
    }
}

#[test]
fn overview_defaults_and_toml_round_trip() {
    let expected = OverviewSection {
        focused_border_width: None,
        workspace_padding: 6,
        workspace_border_width: 1,
        workspace_border_hex: "#ffffff".into(),
        workspace_border_opacity: 28,
        background_blur: true,
        background_blur_radius: 20,
        show_workspace_names: true,
    };
    assert_eq!(OverviewSection::default(), expected);

    // Omitting [overview] produces exact defaults.
    let omitted = MotionConfig::from_toml_str("").expect("empty config parses");
    assert_eq!(omitted.overview, expected);

    // Setting partial keys preserves all other defaults.
    let partial = MotionConfig::from_toml_str(
        r#"
        [overview]
        workspace_padding = 24
        background_blur = false
        "#,
    )
    .expect("partial overview config parses");
    assert_eq!(
        partial.overview,
        OverviewSection {
            workspace_padding: 24,
            background_blur: false,
            ..expected.clone()
        }
    );

    // `focused_border_width = None` stays omitted when serialized and round-trips cleanly.
    let serialized_default =
        toml::to_string(&omitted.overview).expect("default overview serializes");
    assert!(
        !serialized_default.contains("focused_border_width"),
        "None focused_border_width must be omitted on serialize, got:\n{serialized_default}"
    );
    let reparsed_default: OverviewSection =
        toml::from_str(&serialized_default).expect("serialized default overview reparses");
    assert_eq!(reparsed_default, expected);

    let full_toml = toml::to_string(&MotionConfig::default()).expect("default config serializes");
    assert!(
        !full_toml.contains("focused_border_width"),
        "None focused_border_width must be omitted in full config serialize"
    );

    // Non-default values (including Some(focused_border_width)) round-trip losslessly.
    let custom = MotionConfig::from_toml_str(
        r##"
        [overview]
        focused_border_width = 4
        workspace_padding = 18
        workspace_border_width = 2
        workspace_border_hex = "#38bdf8"
        workspace_border_opacity = 65
        background_blur = false
        background_blur_radius = 32
        show_workspace_names = false
        "##,
    )
    .expect("custom overview config parses");
    let serialized_custom = toml::to_string(&custom.overview).expect("custom overview serializes");
    assert!(serialized_custom.contains("focused_border_width = 4"));
    let reparsed_custom: OverviewSection =
        toml::from_str(&serialized_custom).expect("serialized custom overview reparses");
    assert_eq!(reparsed_custom, custom.overview);
}

#[test]
fn effective_focused_border_width_matrix() {
    for border_width in [0u8, 1, 2, 6] {
        let appearance = AppearanceSection {
            border_width,
            ..AppearanceSection::default()
        };
        for (override_width, expected) in [
            (None, if border_width == 0 { 1 } else { border_width }),
            (Some(0), 0),
            (Some(4), 4),
        ] {
            let overview = OverviewSection {
                focused_border_width: override_width,
                ..OverviewSection::default()
            };
            assert_eq!(
                overview.effective_focused_border_width_logical_px(&appearance),
                expected,
                "appearance.border_width={border_width}, overview.focused_border_width={override_width:?}"
            );
        }
    }
}

#[test]
fn effective_workspace_border_hex_matrix() {
    for (hex, width, opacity, expected) in [
        ("#ffffff", 1u8, 28u8, Some("#ffffff")),
        ("#38bdf8", 1, 28, Some("#38bdf8")),
        ("none", 1, 28, None),
        ("", 1, 28, None),
        ("NONE", 1, 28, None),
        ("#38bdf8", 0, 28, None),
        ("#38bdf8", 1, 0, None),
        ("#ffffff", 0, 0, None),
    ] {
        let overview = OverviewSection {
            workspace_border_hex: hex.into(),
            workspace_border_width: width,
            workspace_border_opacity: opacity,
            ..OverviewSection::default()
        };
        assert_eq!(
            overview.effective_workspace_border_hex(),
            expected,
            "hex={hex:?}, width={width}, opacity={opacity}"
        );
    }
}

#[test]
fn overview_validation_boundaries_and_unknown_fields() {
    let valid_cases = [
        "[overview]\nfocused_border_width = 0",
        "[overview]\nfocused_border_width = 12",
        "[overview]\nworkspace_padding = 0",
        "[overview]\nworkspace_padding = 48",
        "[overview]\nworkspace_border_width = 0",
        "[overview]\nworkspace_border_width = 8",
        "[overview]\nworkspace_border_opacity = 0",
        "[overview]\nworkspace_border_opacity = 100",
        r##"[overview]
workspace_border_hex = "#ffffff""##,
        r##"[overview]
workspace_border_hex = "#38BDF8""##,
        r#"[overview]
workspace_border_hex = "none""#,
        r#"[overview]
workspace_border_hex = "NONE""#,
        r#"[overview]
workspace_border_hex = """#,
        "[overview]\nbackground_blur = false",
        "[overview]\nbackground_blur = true",
        "[overview]\nbackground_blur_radius = 0",
        "[overview]\nbackground_blur_radius = 64",
        "[overview]\nshow_workspace_names = false",
        "[overview]\nshow_workspace_names = true",
    ];
    for toml in valid_cases {
        assert!(
            MotionConfig::from_toml_str(toml).is_ok(),
            "expected valid overview config:\n{toml}"
        );
    }

    let invalid_cases = [
        "[overview]\nfocused_border_width = 13",
        "[overview]\nworkspace_padding = 49",
        "[overview]\nworkspace_border_width = 9",
        "[overview]\nworkspace_border_opacity = 101",
        r##"[overview]
workspace_border_hex = "#123""##,
        r##"[overview]
workspace_border_hex = "#gggggg""##,
        r#"[overview]
workspace_border_hex = "white""#,
        r##"[overview]
workspace_border_hex = "#1234567""##,
        r#"[overview]
workspace_border_hex = "38bdf8""#,
        "[overview]\nbackground_blur_radius = 65",
        "[overview]\nunknown_option = true",
    ];
    for toml in invalid_cases {
        assert!(
            MotionConfig::from_toml_str(toml).is_err(),
            "expected invalid overview config to fail:\n{toml}"
        );
    }
}

#[test]
fn workspace_name_returns_configured_name_or_none_in_standard_and_tags_modes() {
    let standard_cfg = MotionConfig::from_toml_str(
        r#"
        [[workspaces]]
        name = "Web"
        workspace = 1

        [[workspaces]]
        name = "Mail"
        monitor = 1
        workspace = 2
        "#,
    )
    .expect("valid workspace profiles config");
    let mut standard = WorkspaceModel::new(
        vec![
            monitor("M0", 0, 1920, 1080),
            monitor("M1", 1920, 1920, 1080),
        ],
        0,
    )
    .expect("valid model");
    standard.follow_config(None, &standard_cfg, false);

    assert_eq!(standard.workspace_name(0, 1), Some("Web"));
    assert_eq!(standard.workspace_name(0, 2), None);
    assert_eq!(standard.workspace_name(0, 3), None);
    assert_eq!(standard.workspace_name(1, 1), Some("Web"));
    assert_eq!(standard.workspace_name(1, 2), Some("Mail"));
    assert_eq!(standard.workspace_name(0, 0), None);
    assert_eq!(standard.workspace_name(0, 99), None);

    let tags_cfg = MotionConfig::from_toml_str(
        r#"
        [layout]
        style = "tags"
        max_workspaces_per_monitor = 5

        [[tag_rules]]
        tag = 1
        name = "Code"
        mode = "scrolling"

        [[tag_rules]]
        tag = 2
        mode = "dwindle"
        "#,
    )
    .expect("valid tags config");
    let mut tags = WorkspaceModel::new(vec![monitor("M0", 0, 1920, 1080)], 0).expect("valid model");
    tags.follow_config(None, &tags_cfg, false);

    assert_eq!(tags.workspace_name(0, 1), Some("Code"));
    assert_eq!(tags.workspace_name(0, 2), None);
    assert_eq!(tags.workspace_name(0, 3), None);
}

#[test]
fn example_toml_overview_matches_defaults() {
    let example = MotionConfig::from_toml_str(include_str!("../config.example.toml"))
        .expect("config.example.toml parses and validates");
    assert_eq!(example.overview, OverviewSection::default());
}

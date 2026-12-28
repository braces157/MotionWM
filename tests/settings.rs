//! The settings window is a program of its own and brings its own copy of the
//! defaults. It shows them for every option that the file leaves out.

use motionwm::config::MotionConfig;
use regex::Regex;

const WINDOW: &str = include_str!("../desktop/ui/Settings.cs");

fn default_of(section: &str, key: &str) -> Option<String> {
    let all = toml::Value::try_from(MotionConfig::default()).unwrap();
    let value = all.get(section)?.get(key)?;
    Some(
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    )
}

#[test]
fn the_settings_window_shows_the_real_defaults() {
    let field = Regex::new(
        r#"(?:Number|Toggle|ToggleRefresh|Swatch|Choice)\("(\w+)", "(\w+)", "[^"]*",(?:[^;]*,)?\s*"?([\w#]+)"?\);"#,
    )
    .unwrap();
    let mut seen = Vec::new();
    for found in field.captures_iter(WINDOW) {
        let (section, key, shown) = (&found[1], &found[2], &found[3]);
        // Options that follow another setting until explicitly enabled/set.
        if matches!(
            key,
            "swap_ms"
                | "renderer"
                | "border_radius"
                | "stacked_focused_border_hex"
                | "stacked_unfocused_border_hex"
                | "light_focused_border_hex"
                | "light_unfocused_border_hex"
                | "light_stacked_focused_border_hex"
                | "light_stacked_unfocused_border_hex"
        ) {
            assert_eq!(default_of(section, key), None, "{section}.{key}");
            continue;
        }
        assert_eq!(
            default_of(section, key).as_deref(),
            Some(shown),
            "{section}.{key}"
        );
        seen.push(key.to_owned());
    }
    assert!(seen.len() >= 30, "only {} options: {seen:?}", seen.len());

    let swap = Regex::new(r#""reflow_or_swap_ms", "(\d+)"\), out reflow\)\) reflow = (\d+);"#)
        .unwrap()
        .captures(WINDOW)
        .expect("the default of swap_ms");
    let reflow = default_of("motion", "reflow_or_swap_ms").unwrap();
    assert_eq!((&swap[1], &swap[2]), (&*reflow, &*reflow));
}

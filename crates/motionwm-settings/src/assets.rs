//! Embedded monochrome SVG icons and two-tone MotionWM brand marks.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Inline SVG assets matching `assets/brand/svg/motionwm-horizontal-*.svg` and the
/// crisp monochrome 20×20 icon set from `motionwm-studio-prototype.html`.
pub struct SettingsAssets;

impl AssetSource for SettingsAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(lookup(path).map(|s| Cow::Borrowed(s.as_bytes())))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub fn lookup(path: &str) -> Option<&'static str> {
    Some(match path {
        // MotionWM horizontal logo split into 2 themeable monochrome layers (exact repo paths)
        "brand/horiz_anchor.svg" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 940 256"><path fill="#FFFFFF" d="M 85.3 58.3 L 152.28 58.3 Q 155.68 58.3 155.76 61.7 C 155.93 111.25 113.96 121.78 103.53 176.62 Q 102.94 180.02 99.54 180.02 L 85.3 180.02 A 14.28 14.28 0 0 1 71.02 165.74 L 71.02 72.58 A 14.28 14.28 0 0 1 85.3 58.3 Z"/><path fill="#FFFFFF" fill-rule="evenodd" d="M 260.72 175 L 260.72 75 L 282.32 75 L 304.72 158.6 L 327.12 75 L 348.72 75 L 348.72 175 L 332.72 175 L 332.72 108.97 L 315.03 175 L 294.42 175 L 276.72 108.97 L 276.72 175 Z M 389.22 99.5 C 406.9 99.5 421.22 116.96 421.22 138.5 C 421.22 160.04 406.9 177.5 389.22 177.5 C 371.55 177.5 357.22 160.04 357.22 138.5 C 357.22 116.96 371.55 99.5 389.22 99.5 Z M 389.22 114 C 380.66 114 373.72 124.97 373.72 138.5 C 373.72 152.03 380.66 163 389.22 163 C 397.78 163 404.72 152.03 404.72 138.5 C 404.72 124.97 397.78 114 389.22 114 Z M 437.72 80 L 454.22 80 L 454.22 102 L 468.72 102 L 468.72 116 L 454.22 116 L 454.22 154.5 C 454.22 159.5 457.52 162 463.22 162 L 469.72 162 L 469.72 175.5 L 460.22 176.5 C 444.22 176.5 437.72 169.5 437.72 154 L 437.72 116 L 426.72 116 L 426.72 102 L 437.72 102 Z M 481.72 102 L 498.22 102 L 498.22 175 L 481.72 175 Z M 484.92 73.5 L 495.02 73.5 A 4.2 4.2 0 0 1 499.22 77.7 L 499.22 87.8 A 4.2 4.2 0 0 1 495.02 92 L 484.92 92 A 4.2 4.2 0 0 1 480.72 87.8 L 480.72 77.7 A 4.2 4.2 0 0 1 484.92 73.5 Z M 540.22 99.5 C 557.9 99.5 572.22 116.96 572.22 138.5 C 572.22 160.04 557.9 177.5 540.22 177.5 C 522.55 177.5 508.22 160.04 508.22 138.5 C 508.22 116.96 522.55 99.5 540.22 99.5 Z M 540.22 114 C 531.66 114 524.72 124.97 524.72 138.5 C 524.72 152.03 531.66 163 540.22 163 C 548.78 163 555.72 152.03 555.72 138.5 C 555.72 124.97 548.78 114 540.22 114 Z M 581.72 175 L 581.72 102 L 597.22 102 L 597.22 112.5 C 601.52 104 608.92 99.5 618.52 99.5 C 633.52 99.5 642.72 109 642.72 125.5 L 642.72 175 L 626.22 175 L 626.22 128.5 C 626.22 119.2 621.22 114 612.92 114 C 603.92 114 598.22 120.2 598.22 130.5 L 598.22 175 Z M 657.72 75 L 669.32 75 L 690.32 153.36 L 711.31 75 L 722.91 75 L 743.9 153.36 L 764.9 75 L 776.5 75 L 749.7 175 L 738.11 175 L 717.11 96.64 L 696.11 175 L 684.52 175 Z M 786 175 L 786 75 L 805.5 75 L 828 158.97 L 850.5 75 L 870 75 L 870 175 L 858.8 175 L 858.8 84.98 L 834.68 175 L 821.32 175 L 797.2 84.98 L 797.2 175 Z"/></svg>"##
        }
        "brand/horiz_active.svg" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 940 256"><path fill="#FFFFFF" d="M 179.19 75.98 L 193.42 75.98 A 14.28 14.28 0 0 1 207.7 90.26 L 207.7 183.42 A 14.28 14.28 0 0 1 193.42 197.7 L 126.44 197.7 Q 123.04 197.7 122.97 194.3 C 122.8 144.75 164.76 134.22 175.2 79.38 Q 175.79 75.98 179.19 75.98 Z"/></svg>"##
        }
        "brand/sym_anchor.svg" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256"><path fill="#FFFFFF" d="M 48.5 25.5 L 147 25.5 Q 152 25.5 152.11 30.5 C 152.36 103.37 90.65 118.86 75.3 199.5 Q 74.43 204.5 69.43 204.5 L 48.5 204.5 A 21 21 0 0 1 27.5 183.5 L 27.5 46.5 A 21 21 0 0 1 48.5 25.5 Z"/></svg>"##
        }
        "brand/sym_active.svg" => {
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256"><path fill="#FFFFFF" d="M 186.57 51.5 L 207.5 51.5 A 21 21 0 0 1 228.5 72.5 L 228.5 209.5 A 21 21 0 0 1 207.5 230.5 L 109 230.5 Q 104 230.5 103.89 225.5 C 103.64 152.63 165.35 137.14 180.7 56.5 Q 181.57 51.5 186.57 51.5 Z"/></svg>"##
        }
        // Navigation icons
        "icons/motion.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.6 15.4C9.5 15.4 10 4.6 15.4 4.6"/><circle cx="3.4" cy="15.6" r="1.6"/><circle cx="16.6" cy="4.4" r="1.6"/></svg>"#
        }
        "icons/layout.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2.75" y="3.25" width="14.5" height="13.5" rx="2.25"/><path d="M10 3.25v13.5M10 10h7.25"/></svg>"#
        }
        "icons/surfaces.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2.75" y="5.75" width="10.5" height="10.5" rx="2"/><path d="M6.75 3.75h8.5a2 2 0 0 1 2 2v8.5"/></svg>"#
        }
        "icons/displays.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2.25" y="3.25" width="15.5" height="10.5" rx="2"/><path d="M7 16.75h6M10 13.75v3"/></svg>"#
        }
        "icons/input.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4.5 3.5l5 13 2-5.5 5.5-2z"/></svg>"#
        }
        "icons/shortcuts.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><rect x="2.25" y="5" width="15.5" height="10" rx="2"/><path d="M5.5 8.25h.01M8.5 8.25h.01M11.5 8.25h.01M14.5 8.25h.01M7 11.75h6"/></svg>"#
        }
        "icons/rules.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M3 5h8M3 10h5M3 15h8"/><circle cx="14.5" cy="5" r="1.75"/><circle cx="11.5" cy="10" r="1.75"/><circle cx="14.5" cy="15" r="1.75"/></svg>"#
        }
        "icons/toml.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><path d="M11.5 2.75H6a1.5 1.5 0 0 0-1.5 1.5v11.5a1.5 1.5 0 0 0 1.5 1.5h8a1.5 1.5 0 0 0 1.5-1.5V6.75z"/><path d="M8.75 9.5 7.25 11.5l1.5 2M11.75 9.5l1.5 2-1.5 2"/></svg>"#
        }
        "icons/about.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="10" cy="10" r="7.25"/><path d="M10 9.25v4.25M10 6.5h.01"/></svg>"#
        }
        // Utility icons
        "icons/search.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>"#
        }
        "icons/moon.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M13.6 10.2A6 6 0 0 1 5.8 2.4a6 6 0 1 0 7.8 7.8z"/></svg>"#
        }
        "icons/sun.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><circle cx="8" cy="8" r="3"/><path d="M8 1.5v1.2M8 13.3v1.2M1.5 8h1.2M13.3 8h1.2M3.4 3.4l.85.85M11.75 11.75l.85.85M3.4 12.6l.85-.85M11.75 4.25l.85-.85"/></svg>"#
        }
        "icons/play.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M2 1.2v7.6a.6.6 0 0 0 .9.5l6.2-3.8a.6.6 0 0 0 0-1L2.9.7a.6.6 0 0 0-.9.5z" fill="currentColor"/></svg>"#
        }
        "icons/check.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m3.5 8.5 3 3 6-6.5"/></svg>"#
        }
        "icons/chev_right.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="m6 3.5 4.5 4.5L6 12.5"/></svg>"#
        }
        "icons/chev_down.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="m3.5 6 4.5 4.5L12.5 6"/></svg>"#
        }
        "icons/info.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><circle cx="8" cy="8" r="6.25"/><path d="M8 7.5v3.25M8 5.25h.01"/></svg>"#
        }
        "icons/warn.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2 1.75 13h12.5z"/><path d="M8 6v3.5M8 11.25h.01"/></svg>"#
        }
        "icons/plus.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"><path d="M8 3v10M3 8h10"/></svg>"#
        }
        "icons/win_min.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0 5h10" stroke="currentColor" stroke-width="1"/></svg>"#
        }
        "icons/win_max.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect x="0.5" y="0.5" width="9" height="9" rx="1.2" fill="none" stroke="currentColor" stroke-width="1"/></svg>"#
        }
        "icons/win_close.svg" => {
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M0.5 0.5l9 9M9.5 0.5l-9 9" stroke="currentColor" stroke-width="1.1"/></svg>"#
        }
        _ => return None,
    })
}

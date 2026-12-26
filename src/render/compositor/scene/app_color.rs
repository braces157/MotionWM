//! The color of a new window's tile until its app has painted it.
//!
//! An app looks the same whenever it opens, so the color from last time is right for most
//! of them. The first time, dark or light is close enough for a tenth of a second. Most
//! apps open once a day, so a small file keeps the colors.

use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

/// Empty windows of dark and light apps, in BGRA.
const DARK: [u8; 4] = [32, 32, 32, 255];
const LIGHT: [u8; 4] = [243, 243, 243, 255];

/// More apps than anyone opens. The file starts over then.
const MOST_APPS: usize = 500;

#[derive(Default)]
pub(super) struct AppColors {
    first_looks: HashMap<u64, [u8; 4]>,
    /// The app of each window. Finding it out takes a moment.
    apps: HashMap<WindowId, u64>,
    file: Option<PathBuf>,
    changed: bool,
}

impl AppColors {
    /// Reads the colors of earlier sessions, and keeps new ones in the same file.
    pub fn keep_in(&mut self, file: &Path) {
        let read = std::fs::read(file).ok();
        let saved: BTreeMap<String, String> = read
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        for (app, color) in saved {
            if let (Ok(app), Some([r, g, b])) = (
                u64::from_str_radix(&app, 16),
                crate::config::parse_hex_rgb(&color),
            ) {
                self.first_looks.entry(app).or_insert([b, g, r, 255]);
            }
        }
        self.file = Some(file.to_owned());
    }

    /// Writes the file if there is something new. Nothing depends on it, so an error only
    /// means that the next session has to learn the color again.
    pub fn save(&mut self) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        let Some(file) = &self.file else { return };
        let colors: BTreeMap<_, _> = self
            .first_looks
            .iter()
            .map(|(app, [b, g, r, _])| (format!("{app:016x}"), format!("#{r:02x}{g:02x}{b:02x}")))
            .collect();
        if let Ok(json) = serde_json::to_vec_pretty(&colors) {
            // It may be the first file of MotionWM on this PC.
            if let Some(folder) = file.parent() {
                let _ = std::fs::create_dir_all(folder);
            }
            let _ = std::fs::write(file, json);
        }
    }

    /// Remembers the color of a window. How it looked right after it opened is the best
    /// answer for the next one of the same app, and any other color a stopgap.
    pub fn learn(&mut self, node: &WindowNode, bgra: [u8; 4], first_look: bool) {
        let app = self.app(node.window, node.hwnd, node.pid);
        let known = self.first_looks.get(&app).copied();
        if known.is_none() || first_look && known != Some(bgra) {
            if self.first_looks.len() >= MOST_APPS {
                self.first_looks.clear();
            }
            self.first_looks.insert(app, bgra);
            self.changed = true;
        }
    }

    pub fn of_new_window(
        &mut self,
        (window, hwnd, pid): (WindowId, isize, u32),
        dark_frame: bool,
    ) -> [u8; 4] {
        let app = self.app(window, hwnd, pid);
        let known = self.first_looks.get(&app).copied();
        known.unwrap_or_else(|| {
            if dark_frame || prefers_dark_apps() {
                DARK
            } else {
                LIGHT
            }
        })
    }

    pub fn remove(&mut self, window: WindowId) {
        self.apps.remove(&window);
    }

    fn app(&mut self, window: WindowId, hwnd: isize, pid: u32) -> u64 {
        *self.apps.entry(window).or_insert_with(|| {
            let mut class = [0u16; 256];
            let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut class) };
            let path = Win32Backend::process_path(pid).ok().flatten();
            // Many apps keep every version in a folder of its own.
            let program = path.map(|path| {
                let name = Path::new(&path).file_name();
                name.map(|name| name.to_ascii_lowercase())
            });
            let mut hasher = DefaultHasher::new();
            (program, &class[..len.max(0) as usize]).hash(&mut hasher);
            hasher.finish()
        })
    }
}

/// The user's setting for apps. Many of them never tell Windows that they are dark.
fn prefers_dark_apps() -> bool {
    let (mut light, mut size) = (1u32, size_of::<u32>() as u32);
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    read.is_ok() && light == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_window_looks_like_the_last_one_of_its_app() {
        let mut colors = AppColors::default();
        let [first, second] = [1, 2].map(|id| (WindowId(id), 0, std::process::id()));
        assert_eq!(colors.of_new_window(first, true), DARK);
        let key = colors.apps[&WindowId(1)];
        colors.first_looks.insert(key, [1, 2, 3, 255]);
        assert_eq!(colors.of_new_window(second, true), [1, 2, 3, 255]);
        colors.remove(WindowId(1));
        assert!(!colors.apps.contains_key(&WindowId(1)));
    }

    #[test]
    fn colors_outlive_the_session() {
        let folder = std::env::temp_dir().join(format!("motionwm-colors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let file = folder.join("app-colors.json");
        let mut colors = AppColors::default();
        colors.keep_in(&file);
        colors.save();
        assert!(!folder.exists());
        colors.first_looks.insert(7, [1, 2, 3, 255]);
        colors.changed = true;
        colors.save();
        let mut next = AppColors::default();
        next.keep_in(&file);
        assert_eq!(next.first_looks, HashMap::from([(7, [1, 2, 3, 255])]));
        std::fs::write(&file, "half a fi").unwrap();
        next.keep_in(&file);
        assert_eq!(next.first_looks.len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

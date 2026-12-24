#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use motionwm::model::HandleFingerprint;
use motionwm::win32::Win32Backend;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

// The tests create only private, invisible windows, even during the topmost test.
struct Hidden(HWND);

impl Hidden {
    fn new(class: PCWSTR, extra: WINDOW_EX_STYLE) -> Self {
        let instance = unsafe { GetModuleHandleW(None) }.unwrap();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | extra,
                class,
                PCWSTR::null(),
                WS_OVERLAPPEDWINDOW,
                20,
                20,
                900,
                600,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .unwrap();
        Self(hwnd)
    }

    fn fingerprint(&self) -> HandleFingerprint {
        HandleFingerprint {
            hwnd: self.0.0 as isize,
            pid: std::process::id(),
        }
    }

    fn has(&self, ex: WINDOW_EX_STYLE) -> bool {
        (unsafe { GetWindowLongW(self.0, GWL_EXSTYLE) } as u32 & ex.0) == ex.0
    }

    fn alpha(&self) -> u8 {
        let mut alpha = 0;
        unsafe { GetLayeredWindowAttributes(self.0, None, Some(&mut alpha), None) }.unwrap();
        alpha
    }
}
impl Drop for Hidden {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

#[test]
fn reversible_style_changes_preserve_native_flags_and_validate_pid() {
    let win = Hidden::new(w!("STATIC"), WINDOW_EX_STYLE::default());
    let mut backend = Win32Backend::new();
    let fp = win.fingerprint();
    backend.apply_style(HandleFingerprint { pid: 0, ..fp }, true, 50, Some(true));
    assert!(Win32Backend::window_has_caption(fp.hwnd));
    assert!(!win.has(WS_EX_TOPMOST));
    assert!(!win.has(WS_EX_LAYERED));

    backend.apply_style(fp, true, 60, Some(true));
    assert!(!Win32Backend::window_has_caption(fp.hwnd));
    assert!(win.has(WS_EX_TOPMOST));
    assert_eq!(win.alpha(), 153);
    backend.apply_style(fp, true, 80, Some(true));
    assert_eq!(win.alpha(), 204);
    backend.restore_styles();
    assert!(Win32Backend::window_has_caption(fp.hwnd));
    assert!(!win.has(WS_EX_LAYERED));
    assert!(!win.has(WS_EX_TOPMOST));
    assert!(win.has(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW));
    assert!(!unsafe { IsWindowVisible(win.0) }.as_bool());
}

#[test]
fn native_layer_and_original_topmost_band_are_preserved() {
    let win = Hidden::new(w!("STATIC"), WS_EX_LAYERED | WS_EX_TOPMOST);
    unsafe { SetLayeredWindowAttributes(win.0, COLORREF(0), 177, LWA_ALPHA) }.unwrap();
    let fp = win.fingerprint();
    let mut backend = Win32Backend::new();
    backend.apply_style(fp, false, 50, Some(false));
    assert!(!win.has(WS_EX_TOPMOST));
    assert_eq!(win.alpha(), 177);
    backend.restore_style(fp);
    assert!(win.has(WS_EX_TOPMOST));
    assert_eq!(win.alpha(), 177);
}

#[test]
fn backend_shutdown_restores_only_its_own_style_changes() {
    let win = Hidden::new(w!("STATIC"), WINDOW_EX_STYLE::default());
    let fp = win.fingerprint();
    {
        let mut backend = Win32Backend::new();
        backend.apply_style(fp, true, 80, Some(true));
        // The target modifies an unrelated style while managed.
        let style = unsafe { GetWindowLongW(win.0, GWL_STYLE) };
        unsafe { SetWindowLongW(win.0, GWL_STYLE, style | WS_CLIPCHILDREN.0 as i32) };
        assert!(!Win32Backend::window_has_caption(fp.hwnd));
    }
    assert!(Win32Backend::window_has_caption(fp.hwnd));
    assert!(!win.has(WS_EX_LAYERED));
    assert!(!win.has(WS_EX_TOPMOST));
    assert_ne!(
        unsafe { GetWindowLongW(win.0, GWL_STYLE) } as u32 & WS_CLIPCHILDREN.0,
        0
    );
}

#[test]
fn native_app_taking_over_our_layer_keeps_it_on_exit() {
    let win = Hidden::new(w!("STATIC"), WINDOW_EX_STYLE::default());
    let fp = win.fingerprint();
    let mut backend = Win32Backend::new();
    backend.apply_style(fp, false, 60, None);
    assert_eq!(win.alpha(), 153);
    unsafe { SetLayeredWindowAttributes(win.0, COLORREF(0), 177, LWA_ALPHA) }.unwrap();
    backend.restore_style(fp);
    assert_eq!(win.alpha(), 177);
}

fn minimum_probe() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READY: AtomicBool = AtomicBool::new(false);
    static SLOW: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_GETMINMAXINFO && READY.load(Ordering::Relaxed) {
            if SLOW.swap(true, Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(700));
            }
            unsafe {
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 701, y: 397 };
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(h, msg, w, l) }
    }
    let class = w!("MotionWMMinimumProbe");
    let instance = unsafe { GetModuleHandleW(None) }.unwrap();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    let win = Hidden::new(class, WINDOW_EX_STYLE::default());
    READY.store(true, Ordering::Relaxed);
    println!("hwnd={}", win.fingerprint().hwnd);
    let mut msg = MSG::default();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn minimum_tracking_uses_foreign_app_answer_and_times_out_on_a_stall() {
    const CHILD: &str = "MOTIONWM_MINIMUM_PROBE";
    if std::env::var_os(CHILD).is_some() {
        return minimum_probe();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "minimum_tracking_uses_foreign_app_answer_and_times_out_on_a_stall",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let hwnd = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.split_once("hwnd=")?.1.trim().parse().ok())
        .unwrap();
    let fp = HandleFingerprint {
        hwnd,
        pid: child.id(),
    };
    let backend = Win32Backend::new();
    let answer = backend.minimum_size(fp);
    let start = Instant::now();
    let slow = backend.minimum_size(fp);
    let elapsed = start.elapsed();
    let _ = child.kill();
    child.wait().unwrap();
    let (width, height) = answer.expect("responsive window's minimum");
    // The DWM frame, if present, may exclude invisible resize borders.
    assert!(
        (640..=701).contains(&width) && (336..=397).contains(&height),
        "{answer:?}"
    );
    assert_eq!(slow, None);
    assert!(elapsed < Duration::from_millis(400), "{elapsed:?}");
}

#[test]
fn a_window_without_a_redirection_surface_can_be_see_through_too() {
    // Browsers and Electron apps are built like this.
    let win = Hidden::new(w!("STATIC"), WS_EX_NOREDIRECTIONBITMAP);
    let fp = win.fingerprint();
    let mut backend = Win32Backend::new();
    assert_eq!(Win32Backend::opacity(fp.hwnd), 255);
    assert_eq!(Win32Backend::planned_opacity(fp.hwnd, 60), 153);
    backend.apply_style(fp, false, 60, None);
    assert_eq!(Win32Backend::opacity(fp.hwnd), 153);
    assert_eq!(Win32Backend::planned_opacity(fp.hwnd, 80), 204);
    backend.restore_style(fp);
    assert_eq!(Win32Backend::opacity(fp.hwnd), 255);

    // An app that controls its own opacity keeps it.
    let own = Hidden::new(w!("STATIC"), WS_EX_LAYERED);
    unsafe { SetLayeredWindowAttributes(own.0, COLORREF(0), 177, LWA_ALPHA) }.unwrap();
    assert_eq!(
        Win32Backend::planned_opacity(own.fingerprint().hwnd, 60),
        177
    );
}

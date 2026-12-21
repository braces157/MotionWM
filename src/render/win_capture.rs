//! Timing, resource lifetimes and fallback checks shared by Windows capture workers.

/// Pixel tolerance when checking whether a window's frame bounds have settled
/// on the requested target dimensions.
pub const SETTLE_TOLERANCE_PX: i32 = 2;

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn bounds_settled(
    actual_width: i32,
    actual_height: i32,
    target_width: i32,
    target_height: i32,
) -> bool {
    actual_width.abs_diff(target_width) <= SETTLE_TOLERANCE_PX as u32
        && actual_height.abs_diff(target_height) <= SETTLE_TOLERANCE_PX as u32
}

#[cfg(windows)]
pub(crate) use platform::*;

#[cfg(windows)]
mod platform {
    use std::time::Instant;

    use windows::Graphics::Capture::Direct3D11CaptureFrame;
    use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
    };

    use super::bounds_settled;
    use crate::win32::{PlatformBackend, Win32Backend};

    // SystemRelativeTime is measured from the QPC epoch in 100 ns units.
    pub(crate) fn qpc_100ns() -> Option<i64> {
        let (mut ticks, mut frequency) = (0, 0);
        unsafe {
            QueryPerformanceFrequency(&mut frequency).ok()?;
            QueryPerformanceCounter(&mut ticks).ok()?;
        }
        if frequency <= 0 {
            return None;
        }
        i64::try_from(i128::from(ticks) * 10_000_000 / i128::from(frequency)).ok()
    }

    pub(crate) fn frame_qpc_to_origin_ns(origin: Instant, frame_qpc_100ns: i64) -> Option<u64> {
        let now_qpc = qpc_100ns()?;
        let now_ns = origin.elapsed().as_nanos() as u64;
        let age_100ns = now_qpc.saturating_sub(frame_qpc_100ns).max(0) as u64;
        Some(now_ns.saturating_sub(age_100ns.saturating_mul(100)))
    }

    pub(crate) struct RoInitGuard(bool);

    impl RoInitGuard {
        pub(crate) fn init() -> Self {
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => Self(true),
                Err(err) if err.code() == RPC_E_CHANGED_MODE => Self(false),
                Err(_) => Self(false),
            }
        }
    }

    impl Drop for RoInitGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { RoUninitialize() };
            }
        }
    }

    pub(crate) struct FrameGuard(pub(crate) Direct3D11CaptureFrame);

    impl Drop for FrameGuard {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    pub(crate) fn fallback_bounds_ready(
        backend: &Win32Backend,
        hwnd: isize,
        target_width: i32,
        target_height: i32,
    ) -> bool {
        if hwnd == 0 {
            return false;
        }

        let Some(bounds) = backend.extended_frame_bounds(hwnd) else {
            return false;
        };
        if !bounds_settled(bounds.width, bounds.height, target_width, target_height) {
            return false;
        }

        let res = unsafe {
            SendMessageTimeoutW(
                HWND(hwnd as *mut _),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_NORMAL,
                16,
                None,
            )
        };
        res.0 != 0
    }
}

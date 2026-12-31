//! One capture of a window, from its start to its end.
//!
//! Windows never comes back from a call that starts or ends a capture while the window
//! itself goes away. So each of these calls gets a thread of its own, which nobody waits for.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::HWND,
        System::{
            SystemInformation::OSVERSIONINFOW,
            WinRT::{
                Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
        UI::WindowsAndMessaging::{IsWindow, IsWindowVisible},
    },
    core::Interface,
};

use super::RoInitGuard;
use crate::model::HandleFingerprint;
use crate::render::d3d11::D3d11Context;
use crate::win32::{PlatformBackend, Win32Backend};

/// Whether the OS supports `GraphicsCaptureSession::SetIsBorderRequired(false)` (build 20348+).
fn supports_borderless_capture() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        unsafe { RtlGetVersion(&mut version) }.is_ok() && version.dwBuildNumber >= 20348
    })
}

/// How long Windows is left alone with a window that has gone. For 25 ms after that, an
/// attempt to end its capture can last forever.
const GONE_FOR_GOOD: Duration = Duration::from_millis(250);

/// The graphics device that captures draw into.
#[derive(Clone)]
pub(crate) struct CaptureDevice {
    pub(crate) gpu: D3d11Context,
    winrt: IDirect3DDevice,
    interop: IGraphicsCaptureItemInterop,
}

// SAFETY: Windows lets every thread use all of them.
unsafe impl Send for CaptureDevice {}

impl CaptureDevice {
    pub(crate) fn new(gpu: D3d11Context) -> Option<Self> {
        let device = unsafe { CreateDirect3D11DeviceFromDXGIDevice(gpu.dxgi_device()) }.ok()?;
        Some(Self {
            winrt: device.cast().ok()?,
            interop: windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .ok()?,
            gpu,
        })
    }
}

/// A running capture. It ends when it is dropped.
pub(crate) struct Capture {
    source: HandleFingerprint,
    item: GraphicsCaptureItem,
    session: GraphicsCaptureSession,
    pub(crate) pool: Direct3D11CaptureFramePool,
    arrived: Option<i64>,
    listening: Arc<AtomicBool>,
    device: CaptureDevice,
    pub(crate) size: SizeInt32,
    pub(crate) format: DirectXPixelFormat,
    /// How long it took to start.
    pub(crate) startup: Duration,
}

/// A capture that is about to start.
pub(crate) struct Opening(Receiver<Capture>);

impl Opening {
    /// `Disconnected` means that nobody can capture this window.
    pub(crate) fn poll(&self) -> Result<Capture, TryRecvError> {
        self.0.try_recv()
    }

    pub(crate) fn wait(&self, at_most: Duration) -> Option<Capture> {
        self.0.recv_timeout(at_most).ok()
    }
}

impl Capture {
    /// Starts to capture a window. `notify` is called once this has worked or failed, and then
    /// with each picture. Those are at least `needs` pixels large.
    pub(crate) fn open(
        device: &CaptureDevice,
        hwnd: isize,
        needs: (i32, i32),
        format: DirectXPixelFormat,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Opening {
        let (sender, receiver) = mpsc::channel();
        let device = device.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(notify);
        apart(move || {
            if let Some(capture) = Self::start(device, hwnd, needs, format, Arc::clone(&notify)) {
                // It ends at once if nobody waits for it any more.
                let _ = sender.send(capture);
            }
            drop(sender);
            notify();
        });
        Opening(receiver)
    }

    fn start(
        device: CaptureDevice,
        hwnd: isize,
        needs: (i32, i32),
        format: DirectXPixelFormat,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Self> {
        let begun = Instant::now();
        let source = HandleFingerprint {
            hwnd,
            pid: Win32Backend::current_pid(hwnd)?,
        };
        let item: GraphicsCaptureItem =
            unsafe { device.interop.CreateForWindow(HWND(hwnd as *mut _)) }.ok()?;
        let size = room_for(&item, needs)?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&device.winrt, format, 2, size).ok()?;
        let listening = Arc::new(AtomicBool::new(true));
        let is_heard = Arc::clone(&listening);
        let arrived = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            if is_heard.load(Ordering::Acquire) {
                notify();
            }
            Ok(())
        }));
        let Ok(session) = pool.CreateCaptureSession(&item) else {
            let _ = pool.Close();
            return None;
        };
        let mut capture = Self {
            source,
            item,
            session,
            pool,
            arrived: arrived.ok(),
            listening,
            device,
            size,
            format,
            startup: Duration::ZERO,
        };
        // Windows 11 (build 20348+) can suppress the yellow capture border; keep aborting if
        // disabling it fails there, and only ignore the error on older Windows 10 builds.
        if supports_borderless_capture() {
            capture.session.SetIsBorderRequired(false).ok()?;
        } else {
            let _ = capture.session.SetIsBorderRequired(false);
        }
        let _ = capture.session.SetIsCursorCaptureEnabled(false);
        capture.session.StartCapture().ok()?;
        capture.startup = begun.elapsed();
        Some(capture)
    }

    /// Gets it ready for a window that has changed since. Fails if that is gone.
    pub(crate) fn fit(&mut self, needs: (i32, i32), format: DirectXPixelFormat) -> Option<()> {
        if !Win32Backend::new().is_window_valid(self.source) {
            return None;
        }
        let next = room_for(&self.item, needs)?;
        let pixels = |size: SizeInt32| i64::from(size.Width) * i64::from(size.Height);
        let has_room = next.Width <= self.size.Width && next.Height <= self.size.Height;
        if !has_room || format != self.format || pixels(self.size) > pixels(next) * 2 {
            self.replace_pool(next, format)?;
        }
        Some(())
    }

    pub(crate) fn replace_pool(
        &mut self,
        size: SizeInt32,
        format: DirectXPixelFormat,
    ) -> Option<()> {
        self.pool
            .Recreate(&self.device.winrt, format, 2, size)
            .ok()?;
        (self.size, self.format) = (size, format);
        Some(())
    }

    /// Whether somebody wants to hear of new pictures.
    pub(crate) fn listen(&self, listens: bool) {
        self.listening.store(listens, Ordering::Release);
    }

    pub(crate) fn tells_of_pictures(&self) -> bool {
        self.arrived.is_some()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.listen(false);
        let window = self.source.hwnd;
        let (item, session, pool) = (self.item.clone(), self.session.clone(), self.pool.clone());
        let (arrived, gpu) = (self.arrived, self.device.gpu.clone());
        apart(move || {
            let_go(window);
            let _ = session.Close();
            if let Some(token) = arrived {
                let _ = pool.RemoveFrameArrived(token);
            }
            let _ = pool.Close();
            drop((item, session, pool));
            // Without it, the graphics card would keep the pictures until something is drawn.
            gpu.flush();
        });
    }
}

/// Runs a call to Windows that may never return.
fn apart(call: impl FnOnce() + Send + 'static) {
    #[cfg(test)]
    let call = tests::counted(call);
    // Without a thread, `call` is dropped, and everything it holds.
    let _ = thread::Builder::new()
        .name("motionwm-capture".to_owned())
        .spawn(move || {
            let _ro = RoInitGuard::init();
            call();
        });
}

/// Comes back when the window either stays or has been gone for a while.
fn let_go(window: isize) {
    let window = HWND(window as *mut _);
    let is_there = || unsafe { IsWindow(Some(window)) }.as_bool();
    let was_there = is_there();
    // An app hides its window right before it destroys it.
    if was_there && unsafe { IsWindowVisible(window) }.as_bool() {
        return;
    }
    thread::sleep(GONE_FOR_GOOD);
    if was_there && !is_there() {
        thread::sleep(GONE_FOR_GOOD);
    }
}

/// The size of the pictures: as large as the window is and as it will be.
fn room_for(item: &GraphicsCaptureItem, needs: (i32, i32)) -> Option<SizeInt32> {
    let size = item.Size().ok()?;
    (size.Width > 0 && size.Height > 0 && needs.0 > 0 && needs.1 > 0).then(|| SizeInt32 {
        Width: size.Width.max(needs.0),
        Height: size.Height.max(needs.1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use windows::Win32::Graphics::Gdi::UpdateWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SW_HIDE, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_POPUP, WS_VISIBLE,
    };
    use windows::core::w;

    thread_local! {
        /// Each call that a test has made and that has not come back holds one of these.
        static CALLS: RefCell<Arc<()>> = RefCell::default();
    }

    pub(super) fn counted(call: impl FnOnce() + Send) -> impl FnOnce() + Send {
        let calls = CALLS.with_borrow(Arc::clone);
        move || {
            CALLS.set(calls);
            call();
        }
    }

    fn all_calls_come_back() -> bool {
        let begun = Instant::now();
        while CALLS.with_borrow(Arc::strong_count) > 1 {
            if begun.elapsed() > Duration::from_secs(5) {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    fn open(device: &CaptureDevice, window: HWND) -> Opening {
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        Capture::open(device, window.0 as isize, (60, 60), format, || {})
    }

    fn small_window(lane: i32) -> HWND {
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("captured"),
                WS_POPUP | WS_VISIBLE,
                60 * lane,
                0,
                60,
                60,
                None,
                None,
                None,
                None,
            )
        }
        .expect("window");
        let _ = unsafe { UpdateWindow(window) };
        window
    }

    #[test]
    fn windows_is_left_alone_with_a_window_that_goes() {
        let takes = |window: isize| {
            let begun = Instant::now();
            let_go(window);
            begun.elapsed()
        };
        // Other tests can keep the processor busy for so long that a try tells nothing.
        let is_left_alone = || {
            let window = small_window(7);
            let id = window.0 as isize;
            let stays = takes(id);
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
            let waits = thread::spawn(move || takes(id));
            thread::sleep(GONE_FOR_GOOD / 2);
            let _ = unsafe { DestroyWindow(window) };
            let goes = waits.join().unwrap();
            assert!(takes(id) >= GONE_FOR_GOOD);
            stays < GONE_FOR_GOOD && goes >= GONE_FOR_GOOD * 2
        };
        assert!((0..20).any(|_| is_left_alone()));
    }

    #[test]
    fn a_window_that_goes_never_keeps_its_capture() {
        let _ro = RoInitGuard::init();
        let Some(device) = D3d11Context::new().ok().and_then(CaptureDevice::new) else {
            return;
        };
        let lanes = (0..6).map(|lane| {
            let device = device.clone();
            thread::spawn(move || {
                for round in 0..12 {
                    let pause = |ms| thread::sleep(Duration::from_millis(ms));
                    let window = small_window(lane);
                    pause((round * 7 + lane as u64 * 3) % 23);
                    let capture = open(&device, window).wait(Duration::from_secs(5));
                    pause((round * 5 + lane as u64) % 31);
                    let _ = unsafe { DestroyWindow(window) };
                    // A program with few rights captures nothing.
                    let Some(capture) = capture else { return true };
                    pause((round * 3 + lane as u64) % 13);
                    drop(capture);
                }
                all_calls_come_back()
            })
        });
        let lanes: Vec<_> = lanes.collect();
        assert!(lanes.into_iter().all(|lane| lane.join().unwrap()));
    }

    #[test]
    fn a_window_that_is_gone_cannot_be_captured() {
        let Some(device) = D3d11Context::new().ok().and_then(CaptureDevice::new) else {
            return;
        };
        let window = small_window(6);
        let _ = unsafe { DestroyWindow(window) };
        let opening = open(&device, window);
        assert!(opening.wait(Duration::from_secs(5)).is_none());
        assert!(matches!(opening.poll(), Err(TryRecvError::Disconnected)));
        assert!(all_calls_come_back());
    }
}

use std::fmt;

use crate::layout::Rect;
use crate::timeline::{compute_desktop_background_crop, compute_visible_crop};

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum CompositionError {
    DeviceCreationFailed(String),
    TargetCreationFailed(String),
    VisualCreationFailed(String),
    CommitFailed(String),
    DwmError(String),
    UnsupportedPlatform,
}

impl fmt::Display for CompositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceCreationFailed(msg) => {
                write!(f, "DirectComposition device creation failed: {msg}")
            }
            Self::TargetCreationFailed(msg) => {
                write!(f, "DirectComposition target creation failed: {msg}")
            }
            Self::VisualCreationFailed(msg) => {
                write!(f, "DirectComposition visual creation failed: {msg}")
            }
            Self::CommitFailed(msg) => write!(f, "DirectComposition Commit failed: {msg}"),
            Self::DwmError(msg) => write!(f, "DWM thumbnail operation failed: {msg}"),
            Self::UnsupportedPlatform => write!(f, "DirectComposition requires Windows"),
        }
    }
}

impl std::error::Error for CompositionError {}

/// DirectComposition visual tree owning reusable visuals, clips, and commit state.
#[cfg(windows)]
pub struct CompositionTree {
    device: windows::Win32::Graphics::DirectComposition::IDCompositionDesktopDevice,
    root_visual: windows::Win32::Graphics::DirectComposition::IDCompositionVisual2,
    target: Option<windows::Win32::Graphics::DirectComposition::IDCompositionTarget>,
    pool: Vec<windows::Win32::Graphics::DirectComposition::IDCompositionVisual2>,
}

#[cfg(windows)]
impl CompositionTree {
    pub fn new(
        dxgi_device: &windows::Win32::Graphics::Dxgi::IDXGIDevice,
        initial_visual_pool: usize,
    ) -> Result<Self, CompositionError> {
        use windows::Win32::Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice,
        };

        let device: IDCompositionDesktopDevice = unsafe { DCompositionCreateDevice2(dxgi_device) }
            .map_err(|e| CompositionError::DeviceCreationFailed(e.to_string()))?;
        let root_visual = unsafe { device.CreateVisual() }
            .map_err(|e| CompositionError::VisualCreationFailed(e.to_string()))?;

        let mut pool = Vec::with_capacity(initial_visual_pool);
        for _ in 0..initial_visual_pool {
            let v = unsafe { device.CreateVisual() }
                .map_err(|e| CompositionError::VisualCreationFailed(e.to_string()))?;
            pool.push(v);
        }

        Ok(Self {
            device,
            root_visual,
            target: None,
            pool,
        })
    }

    pub fn pool_len(&self) -> usize {
        self.pool.len()
    }

    /// Binds this composition tree to an owned overlay `HWND` without recreating visuals.
    pub fn bind_hwnd(&mut self, hwnd_raw: isize, topmost: bool) -> Result<(), CompositionError> {
        use windows::Win32::Foundation::HWND;

        let hwnd = HWND(hwnd_raw as *mut _);
        let target = unsafe { self.device.CreateTargetForHwnd(hwnd, topmost) }
            .map_err(|e| CompositionError::TargetCreationFailed(e.to_string()))?;
        unsafe { target.SetRoot(&self.root_visual) }
            .map_err(|e| CompositionError::TargetCreationFailed(e.to_string()))?;
        self.target = Some(target);
        Ok(())
    }

    /// Updates a pooled visual's offset and clip rectangle. Only call for dirty visuals.
    pub fn update_visual_bounds(
        &self,
        pool_index: usize,
        offset_x: f32,
        offset_y: f32,
        clip_rect: Option<Rect>,
    ) -> Result<(), CompositionError> {
        let Some(visual) = self.pool.get(pool_index) else {
            return Ok(());
        };
        unsafe {
            let _ = visual.SetOffsetX2(offset_x);
            let _ = visual.SetOffsetY2(offset_y);
            if let Some(c) = clip_rect {
                let clip = self
                    .device
                    .CreateRectangleClip()
                    .map_err(|e| CompositionError::VisualCreationFailed(e.to_string()))?;
                let _ = clip.SetLeft2(c.left() as f32);
                let _ = clip.SetTop2(c.top() as f32);
                let _ = clip.SetRight2(c.right() as f32);
                let _ = clip.SetBottom2(c.bottom() as f32);
                let _ = visual.SetClip(&clip);
            }
        }
        Ok(())
    }

    /// Submits batched visual updates to the Windows compositor once per active frame.
    pub fn commit(&self) -> Result<(), CompositionError> {
        unsafe { self.device.Commit() }.map_err(|e| CompositionError::CommitFailed(e.to_string()))
    }

    /// Clears the target and releases bound visuals on device removal, display sleep, or cancel.
    pub fn clear_and_release(&mut self) {
        let _ = unsafe { self.root_visual.RemoveAllVisuals() };
        let _ = self.commit();
        self.target = None;
    }
}

/// Native DWM thumbnail handle wrapper with explicit Drop cleanup (P03 control path &
/// stationary Explorer desktop wallpaper layer).
#[cfg(windows)]
pub struct DwmThumbnail {
    handle: isize,
    source_origin: [i32; 2],
}

#[cfg(windows)]
impl DwmThumbnail {
    pub fn register(destination_hwnd: isize, source_hwnd: isize) -> Result<Self, CompositionError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::DwmRegisterThumbnail;

        let handle = unsafe {
            DwmRegisterThumbnail(
                HWND(destination_hwnd as *mut _),
                HWND(source_hwnd as *mut _),
            )
        }
        .map_err(|e| CompositionError::DwmError(e.to_string()))?;
        use crate::win32::{PlatformBackend, Win32Backend};
        let source_origin = match (
            Win32Backend::raw_window_rect(source_hwnd),
            Win32Backend::new().extended_frame_bounds(source_hwnd),
        ) {
            (Some(raw), Some(frame)) => {
                [frame.left() - raw.left(), frame.top() - raw.top()].map(|pad| pad.max(0))
            }
            _ => [0; 2],
        };
        Ok(Self {
            handle,
            source_origin,
        })
    }

    /// Registers Explorer's desktop shell window as a 1:1 stationary background behind previews.
    pub fn register_stationary_desktop(
        destination_hwnd: isize,
        overlay_area: Rect,
    ) -> Result<Option<Self>, CompositionError> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
            DWM_TNP_VISIBLE, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
            DwmUpdateThumbnailProperties,
        };
        use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

        let shell = unsafe { GetShellWindow() };
        if shell.0.is_null() {
            return Ok(None);
        }

        let mut raw_bounds = RECT::default();
        if unsafe {
            DwmGetWindowAttribute(
                shell,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut raw_bounds as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
        }
        .is_err()
        {
            return Ok(None);
        }

        let shell_bounds = Rect::from_ltrb(
            raw_bounds.left,
            raw_bounds.top,
            raw_bounds.right,
            raw_bounds.bottom,
        );
        let Some(crop) = compute_desktop_background_crop(shell_bounds, overlay_area) else {
            return Ok(None);
        };

        let thumb = Self::register(destination_hwnd, shell.0 as isize)?;
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE,
            rcDestination: to_win_rect(crop.destination_local),
            rcSource: to_win_rect(crop.source_crop),
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
        };
        unsafe { DwmUpdateThumbnailProperties(thumb.handle, &props) }
            .map_err(|e| CompositionError::DwmError(e.to_string()))?;
        Ok(Some(thumb))
    }

    fn visible_crop(
        &self,
        animated_rect: Rect,
        overlay_area: Rect,
        mut size: windows::Win32::Foundation::SIZE,
        native_scale: bool,
    ) -> Option<crate::timeline::VisibleCrop> {
        // DWM reports the visible size, but rcSource is relative to the raw HWND.
        // Apply the resize border only to the origin, after clipping at visible scale.
        let [left, top] = self.source_origin;
        // Crop from the top left at 1:1. Only an axis short of source pixels
        // needs scaling to fill the animated bounds while the app repaints.
        if native_scale {
            size.cx = size.cx.min(animated_rect.width);
            size.cy = size.cy.min(animated_rect.height);
        }
        let mut crop = compute_visible_crop(animated_rect, overlay_area, size.cx, size.cy, false)?;
        crop.source_crop.x += left;
        crop.source_crop.y += top;
        Some(crop)
    }

    /// Updates a live window thumbnail using edge-clipped, optional native-scale cropping.
    pub fn present(
        &self,
        animated_rect: Rect,
        overlay_area: Rect,
        alpha: u8,
        native_scale: bool,
    ) -> Result<(), CompositionError> {
        use windows::Win32::Graphics::Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
            DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize, DwmUpdateThumbnailProperties,
        };

        let size = unsafe { DwmQueryThumbnailSourceSize(self.handle) }
            .map_err(|e| CompositionError::DwmError(e.to_string()))?;

        let props = match self.visible_crop(animated_rect, overlay_area, size, native_scale) {
            Some(crop) => DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE,
                rcDestination: to_win_rect(crop.destination_local),
                rcSource: to_win_rect(crop.source_crop),
                opacity: alpha,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
            },
            None => DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_VISIBLE,
                fVisible: false.into(),
                ..Default::default()
            },
        };
        unsafe { DwmUpdateThumbnailProperties(self.handle, &props) }
            .map_err(|e| CompositionError::DwmError(e.to_string()))
    }
}

#[cfg(windows)]
impl Drop for DwmThumbnail {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Dwm::DwmUnregisterThumbnail;
        if self.handle != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.handle) };
        }
    }
}

#[cfg(windows)]
fn to_win_rect(r: Rect) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT {
        left: r.left(),
        top: r.top(),
        right: r.right(),
        bottom: r.bottom(),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::Foundation::SIZE;

    #[test]
    fn resizing_keeps_the_top_left_and_fills_each_visible_axis() {
        let thumb = DwmThumbnail {
            handle: 0,
            source_origin: [8, 2],
        };
        let area = Rect::new(-1022, 10, 1012, 1900);
        let pose = Rect::new(-1012, 20, 800, 1700);
        for (cx, cy, width, height) in [
            (992, 1880, 800, 1700),
            (488, 1880, 488, 1700),
            (992, 920, 800, 920),
        ] {
            let crop = thumb
                .visible_crop(pose, area, SIZE { cx, cy }, true)
                .unwrap();
            assert_eq!(crop.destination_local, Rect::new(10, 10, 800, 1700));
            assert_eq!(crop.source_crop, Rect::new(8, 2, width, height));
        }
        let clipped = thumb
            .visible_crop(
                Rect::new(-1422, -90, 800, 1700),
                area,
                SIZE { cx: 488, cy: 1880 },
                true,
            )
            .unwrap();
        assert_eq!(clipped.destination_local, Rect::new(0, 0, 400, 1600));
        assert_eq!(clipped.source_crop, Rect::new(252, 102, 244, 1600));
    }

    #[test]
    fn dwm_frame_offsets_do_not_shrink_the_visible_thumbnail() {
        for (area, tile, border) in [
            (
                Rect::new(105, 18, 2757, 1764),
                Rect::new(119, 32, 2729, 1736),
                10,
            ),
            (
                Rect::new(-1022, 10, 1012, 1900),
                Rect::new(-1012, 20, 992, 1880),
                8,
            ),
        ] {
            let thumb = DwmThumbnail {
                handle: 0,
                source_origin: [border, 0],
            };
            let size = SIZE {
                cx: tile.width,
                cy: tile.height,
            };
            for native in [false, true] {
                let full = thumb.visible_crop(tile, area, size, native).unwrap();
                assert_eq!(
                    full.source_crop,
                    Rect::new(border, 0, tile.width, tile.height)
                );
                assert_eq!(
                    full.destination_local,
                    Rect::new(tile.x - area.x, tile.y - area.y, tile.width, tile.height)
                );
                let clipped = thumb
                    .visible_crop(
                        Rect {
                            x: area.x - 77,
                            ..tile
                        },
                        area,
                        size,
                        native,
                    )
                    .unwrap();
                assert_eq!(
                    clipped.source_crop,
                    Rect::new(border + 77, 0, tile.width - 77, tile.height)
                );
                assert_eq!(clipped.destination_local.width, tile.width - 77);
            }
        }
    }
}

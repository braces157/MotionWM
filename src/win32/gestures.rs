//! Windows Precision Touchpad multi-finger gesture recognizer and Raw Input HID listener.

use crate::config::{GestureKind, GestureTrigger, GesturesSection};

const STROKE_GAP_RESET_MS: u64 = 250;

/// A single active contact point reported by a Precision Touchpad HID frame.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TouchContact {
    pub id: u32,
    pub x: i32,
    pub y: i32,
}

/// Touchpad logical coordinate bounds reported by HID value caps.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TouchpadBounds {
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
}

impl Default for TouchpadBounds {
    fn default() -> Self {
        Self {
            min_x: 0,
            max_x: 1000,
            min_y: 0,
            max_y: 1000,
        }
    }
}

/// Pure stateful multi-finger swipe & pinch recognizer (unit-testable without hardware).
#[derive(Clone, Debug)]
pub struct TouchpadRecognizer {
    threshold_percent: u8,
    cooldown_ms: u64,
    finger_count: u8,
    fired_in_stroke: bool,
    last_fire_ms: Option<u64>,
    start_centroid: (f64, f64),
    start_spread: f64,
    last_frame_ms: u64,
}

impl TouchpadRecognizer {
    pub fn new(swipe_threshold_percent: u8, cooldown_ms: u64) -> Self {
        Self {
            threshold_percent: swipe_threshold_percent.clamp(5, 60),
            cooldown_ms: cooldown_ms.clamp(50, 2_000),
            finger_count: 0,
            fired_in_stroke: false,
            last_fire_ms: None,
            start_centroid: (0.0, 0.0),
            start_spread: 0.0,
            last_frame_ms: 0,
        }
    }

    pub fn threshold_percent(&self) -> u8 {
        self.threshold_percent
    }

    pub fn cooldown_ms(&self) -> u64 {
        self.cooldown_ms
    }

    /// Feeds one HID frame of active contacts at `now_ms`.
    /// Returns `Some(GestureTrigger)` once per gesture stroke when threshold is crossed.
    pub fn feed(
        &mut self,
        now_ms: u64,
        bounds: TouchpadBounds,
        contacts: &[TouchContact],
    ) -> Option<GestureTrigger> {
        if contacts.len() < 3 || contacts.len() > 4 {
            self.reset();
            return None;
        }
        let fingers = contacts.len() as u8;
        let (cx, cy, spread) = contact_geometry(contacts);

        let timed_out = self.finger_count != 0
            && now_ms.saturating_sub(self.last_frame_ms) > STROKE_GAP_RESET_MS;
        if self.finger_count != fingers || timed_out {
            self.finger_count = fingers;
            self.fired_in_stroke = false;
            self.start_centroid = (cx, cy);
            self.start_spread = spread;
            self.last_frame_ms = now_ms;
            return None;
        }

        self.last_frame_ms = now_ms;
        if self.fired_in_stroke {
            return None;
        }
        if let Some(last_fire) = self.last_fire_ms
            && now_ms.saturating_sub(last_fire) < self.cooldown_ms
        {
            return None;
        }

        let span_x = (i64::from(bounds.max_x) - i64::from(bounds.min_x)).max(1) as f64;
        let span_y = (i64::from(bounds.max_y) - i64::from(bounds.min_y)).max(1) as f64;
        let dx = (cx - self.start_centroid.0) / span_x;
        let dy = (cy - self.start_centroid.1) / span_y;
        let d_spread = (spread - self.start_spread) / ((span_x + span_y) * 0.5);
        let thresh = f64::from(self.threshold_percent) / 100.0;

        let kind =
            if d_spread.abs() >= thresh * 0.85 && d_spread.abs() > dx.abs().max(dy.abs()) * 1.15 {
                if d_spread > 0.0 {
                    GestureKind::PinchOut
                } else {
                    GestureKind::PinchIn
                }
            } else if dx.abs() >= thresh && dx.abs() >= dy.abs() * 1.25 {
                if dx > 0.0 {
                    GestureKind::Right
                } else {
                    GestureKind::Left
                }
            } else if dy.abs() >= thresh && dy.abs() >= dx.abs() * 1.25 {
                if dy > 0.0 {
                    GestureKind::Down
                } else {
                    GestureKind::Up
                }
            } else {
                return None;
            };

        self.fired_in_stroke = true;
        self.last_fire_ms = Some(now_ms);
        Some(GestureTrigger {
            fingers: self.finger_count,
            kind,
        })
    }

    /// Resets any in-progress gesture stroke (e.g. when fingers lift or device resets).
    pub fn reset(&mut self) {
        self.finger_count = 0;
        self.fired_in_stroke = false;
        self.start_centroid = (0.0, 0.0);
        self.start_spread = 0.0;
        self.last_frame_ms = 0;
    }
}

fn contact_geometry(contacts: &[TouchContact]) -> (f64, f64, f64) {
    let n = contacts.len() as f64;
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    for c in contacts {
        sum_x += f64::from(c.x);
        sum_y += f64::from(c.y);
    }
    let cx = sum_x / n;
    let cy = sum_y / n;
    let spread = contacts
        .iter()
        .map(|c| (f64::from(c.x) - cx).hypot(f64::from(c.y) - cy))
        .sum::<f64>()
        / n;
    (cx, cy, spread)
}

#[cfg(windows)]
mod win_listener {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, OnceLock};
    use std::thread::JoinHandle;

    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidP_GetButtonCaps,
        HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_GetValueCaps, HidP_Input,
        HidP_MaxUsageListLength, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWHID, RAWINPUT, RAWINPUTDEVICE,
        RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIDI_PREPARSEDDATA, RIM_TYPEHID,
        RegisterRawInputDevices,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, IsWindow, MSG, PostMessageW,
        PostQuitMessage, PostThreadMessageW, RegisterClassExW, SetWindowLongPtrW, TranslateMessage,
        WM_INPUT, WM_NCCREATE, WM_NCDESTROY, WM_NULL, WM_QUIT, WNDCLASSEXW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::PCWSTR;

    use super::{
        TouchContact, TouchpadBounds, TouchpadRecognizer, USAGE_CONFIDENCE, USAGE_TIP_SWITCH,
        record_frame_contact,
    };
    use crate::config::{GestureTrigger, GesturesSection};

    const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
    const USAGE_X: u16 = 0x30;
    const USAGE_Y: u16 = 0x31;

    const USAGE_PAGE_DIGITIZER: u16 = 0x0D;
    const USAGE_TOUCH_PAD: u16 = 0x05;
    const USAGE_CONTACT_ID: u16 = 0x51;
    const USAGE_CONTACT_COUNT: u16 = 0x54;

    const MAX_RAW_INPUT_BYTES: usize = 1024 * 1024;
    const MAX_PREPARSED_BYTES: usize = 256 * 1024;
    const MAX_CACHED_DEVICES: usize = 16;
    const MAX_FRAME_CONTACTS: usize = 16;

    const CLASS_NAME: &str = "MotionWM_Touchpad_V1";

    fn class_wide() -> &'static [u16] {
        static WIDE: OnceLock<Vec<u16>> = OnceLock::new();
        WIDE.get_or_init(|| {
            CLASS_NAME
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect()
        })
    }

    fn ensure_class_registered(hinstance: HINSTANCE) -> bool {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        *REGISTERED.get_or_init(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(touchpad_wnd_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_wide().as_ptr()),
                ..Default::default()
            };
            unsafe { RegisterClassExW(&wc) != 0 }
        })
    }

    struct ContactCollection {
        link_collection: u16,
        report_id: u8,
        has_confidence: bool,
        bounds: TouchpadBounds,
        signed_x: bool,
        signed_y: bool,
        x_bits: u16,
        y_bits: u16,
    }

    struct ContactCountCap {
        link_collection: u16,
        report_id: u8,
    }

    struct DeviceLayout {
        // Heap allocation stays stable while `DeviceLayout` lives in the cache map.
        preparsed: Vec<u64>,
        contact_count: Option<ContactCountCap>,
        collections: Vec<ContactCollection>,
        default_bounds: TouchpadBounds,
        max_digitizer_usages: usize,
        recognizer: TouchpadRecognizer,
        // Hybrid/parallel multi-packet frame accumulator.
        expected_contacts: usize,
        seen_in_frame: usize,
        active_contacts: Vec<TouchContact>,
        frame_bounds: Option<TouchpadBounds>,
    }

    impl DeviceLayout {
        fn preparsed_ptr(&self) -> PHIDP_PREPARSED_DATA {
            PHIDP_PREPARSED_DATA(self.preparsed.as_ptr() as isize)
        }

        fn reset_frame(&mut self) {
            self.expected_contacts = 0;
            self.seen_in_frame = 0;
            self.active_contacts.clear();
            self.frame_bounds = None;
        }

        fn from_device(hdevice: HANDLE, threshold_percent: u8, cooldown_ms: u64) -> Option<Self> {
            let mut size: u32 = 0;
            let probe = unsafe {
                GetRawInputDeviceInfoW(Some(hdevice), RIDI_PREPARSEDDATA, None, &mut size)
            };
            if probe == u32::MAX || size == 0 || (size as usize) > MAX_PREPARSED_BYTES {
                return None;
            }
            let mut preparsed = vec![0u64; (size as usize).div_ceil(std::mem::size_of::<u64>())];
            let mut buf_size = size;
            let copied = unsafe {
                GetRawInputDeviceInfoW(
                    Some(hdevice),
                    RIDI_PREPARSEDDATA,
                    Some(preparsed.as_mut_ptr().cast()),
                    &mut buf_size,
                )
            };
            if copied == u32::MAX || copied == 0 {
                return None;
            }

            let ppd = PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize);
            let mut caps = HIDP_CAPS::default();
            if unsafe { HidP_GetCaps(ppd, &mut caps) } != HIDP_STATUS_SUCCESS {
                return None;
            }
            if caps.UsagePage != USAGE_PAGE_DIGITIZER || caps.Usage != USAGE_TOUCH_PAD {
                return None;
            }

            let mut button_caps =
                vec![HIDP_BUTTON_CAPS::default(); caps.NumberInputButtonCaps as usize];
            if !button_caps.is_empty() {
                let mut len = button_caps.len() as u16;
                let status = unsafe {
                    HidP_GetButtonCaps(HidP_Input, button_caps.as_mut_ptr(), &mut len, ppd)
                };
                if status == HIDP_STATUS_SUCCESS {
                    button_caps.truncate(len as usize);
                } else {
                    button_caps.clear();
                }
            }

            let mut value_caps =
                vec![HIDP_VALUE_CAPS::default(); caps.NumberInputValueCaps as usize];
            if !value_caps.is_empty() {
                let mut len = value_caps.len() as u16;
                let status = unsafe {
                    HidP_GetValueCaps(HidP_Input, value_caps.as_mut_ptr(), &mut len, ppd)
                };
                if status == HIDP_STATUS_SUCCESS {
                    value_caps.truncate(len as usize);
                } else {
                    value_caps.clear();
                }
            }

            let contact_count = value_caps
                .iter()
                .find(|cap| {
                    cap.UsagePage == USAGE_PAGE_DIGITIZER
                        && value_cap_contains(cap, USAGE_CONTACT_COUNT)
                })
                .map(|cap| ContactCountCap {
                    link_collection: cap.LinkCollection,
                    report_id: cap.ReportID,
                });

            let mut tip_collections = HashSet::new();
            for cap in &button_caps {
                if cap.UsagePage == USAGE_PAGE_DIGITIZER
                    && button_cap_contains(cap, USAGE_TIP_SWITCH)
                {
                    tip_collections.insert(cap.LinkCollection);
                }
            }

            #[derive(Default)]
            struct ColInfo {
                has_id: bool,
                x_cap: Option<(i32, i32, u8, u16)>,
                y_cap: Option<(i32, i32, u8, u16)>,
            }

            let mut by_col: HashMap<u16, ColInfo> = HashMap::new();
            for cap in &value_caps {
                if !tip_collections.contains(&cap.LinkCollection) {
                    continue;
                }
                let entry = by_col.entry(cap.LinkCollection).or_default();
                if cap.UsagePage == USAGE_PAGE_DIGITIZER
                    && value_cap_contains(cap, USAGE_CONTACT_ID)
                {
                    entry.has_id = true;
                } else if cap.UsagePage == USAGE_PAGE_GENERIC_DESKTOP
                    && value_cap_contains(cap, USAGE_X)
                {
                    entry.x_cap = Some((cap.LogicalMin, cap.LogicalMax, cap.ReportID, cap.BitSize));
                } else if cap.UsagePage == USAGE_PAGE_GENERIC_DESKTOP
                    && value_cap_contains(cap, USAGE_Y)
                {
                    entry.y_cap = Some((cap.LogicalMin, cap.LogicalMax, cap.ReportID, cap.BitSize));
                }
            }

            let mut collections = Vec::new();
            for (link_collection, info) in by_col {
                if let (
                    true,
                    Some((min_x, max_x, report_id, x_bits)),
                    Some((min_y, max_y, _, y_bits)),
                ) = (info.has_id, info.x_cap, info.y_cap)
                {
                    let (bx_min, bx_max) = if max_x > min_x {
                        (min_x, max_x)
                    } else {
                        (0, 1000)
                    };
                    let (by_min, by_max) = if max_y > min_y {
                        (min_y, max_y)
                    } else {
                        (0, 1000)
                    };
                    let has_confidence = button_caps.iter().any(|cap| {
                        cap.UsagePage == USAGE_PAGE_DIGITIZER
                            && cap.LinkCollection == link_collection
                            && (cap.ReportID == 0 || cap.ReportID == report_id)
                            && button_cap_contains(cap, USAGE_CONFIDENCE)
                    });
                    collections.push(ContactCollection {
                        link_collection,
                        report_id,
                        has_confidence,
                        bounds: TouchpadBounds {
                            min_x: bx_min,
                            max_x: bx_max,
                            min_y: by_min,
                            max_y: by_max,
                        },
                        signed_x: min_x < 0,
                        signed_y: min_y < 0,
                        x_bits,
                        y_bits,
                    });
                }
            }
            collections.sort_unstable_by_key(|c| c.link_collection);
            if collections.is_empty() {
                return None;
            }

            let default_bounds = collections[0].bounds;
            let max_digitizer_usages =
                unsafe { HidP_MaxUsageListLength(HidP_Input, Some(USAGE_PAGE_DIGITIZER), ppd) }
                    .clamp(1, 64) as usize;

            Some(Self {
                preparsed,
                contact_count,
                collections,
                default_bounds,
                max_digitizer_usages,
                recognizer: TouchpadRecognizer::new(threshold_percent, cooldown_ms),
                expected_contacts: 0,
                seen_in_frame: 0,
                active_contacts: Vec::with_capacity(MAX_FRAME_CONTACTS),
                frame_bounds: None,
            })
        }

        fn read_axis(
            &self,
            usage: u16,
            link_collection: u16,
            signed: bool,
            bit_size: u16,
            packet: &[u8],
        ) -> Option<i32> {
            let ppd = self.preparsed_ptr();
            let mut value = 0u32;
            let status = unsafe {
                HidP_GetUsageValue(
                    HidP_Input,
                    USAGE_PAGE_GENERIC_DESKTOP,
                    Some(link_collection),
                    usage,
                    &mut value,
                    ppd,
                    packet,
                )
            };
            if status != HIDP_STATUS_SUCCESS {
                return None;
            }
            if signed {
                Some(super::sign_extend_hid_value(value, bit_size))
            } else {
                Some(i32::try_from(value).unwrap_or(i32::MAX))
            }
        }

        /// Processes a single HID report packet and feeds completed frames into this device's recognizer.
        fn process_packet(
            &mut self,
            packet: &[u8],
            packet_mut: &mut [u8],
            usage_buf: &mut Vec<u16>,
            now_ms: u64,
        ) -> Option<GestureTrigger> {
            if packet.is_empty() {
                return None;
            }
            let report_id = packet[0];
            let ppd = self.preparsed_ptr();
            if usage_buf.len() < self.max_digitizer_usages {
                usage_buf.resize(self.max_digitizer_usages, 0);
            }

            let mut header_count_zero = false;
            if let Some(cc) = &self.contact_count
                && (cc.report_id == 0 || cc.report_id == report_id)
            {
                let mut count_val = 0u32;
                let status = unsafe {
                    HidP_GetUsageValue(
                        HidP_Input,
                        USAGE_PAGE_DIGITIZER,
                        Some(cc.link_collection),
                        USAGE_CONTACT_COUNT,
                        &mut count_val,
                        ppd,
                        packet,
                    )
                };
                if status == HIDP_STATUS_SUCCESS {
                    if count_val > 0 {
                        self.expected_contacts = (count_val as usize).min(MAX_FRAME_CONTACTS);
                        self.seen_in_frame = 0;
                        self.active_contacts.clear();
                        self.frame_bounds = None;
                    } else if self.expected_contacts == 0 {
                        header_count_zero = true;
                    }
                }
            }

            if header_count_zero {
                self.recognizer.reset();
                return None;
            }

            let has_contact_count = self.contact_count.is_some();
            if has_contact_count && self.expected_contacts == 0 {
                return None;
            }

            let mut saw_any = false;
            for col in &self.collections {
                if col.report_id != 0 && col.report_id != report_id {
                    continue;
                }
                if self.expected_contacts > 0 && self.seen_in_frame >= self.expected_contacts {
                    break;
                }

                let mut cid = 0u32;
                let cid_status = unsafe {
                    HidP_GetUsageValue(
                        HidP_Input,
                        USAGE_PAGE_DIGITIZER,
                        Some(col.link_collection),
                        USAGE_CONTACT_ID,
                        &mut cid,
                        ppd,
                        packet,
                    )
                };
                if cid_status != HIDP_STATUS_SUCCESS {
                    continue;
                }
                let (Some(x), Some(y)) = (
                    self.read_axis(
                        USAGE_X,
                        col.link_collection,
                        col.signed_x,
                        col.x_bits,
                        packet,
                    ),
                    self.read_axis(
                        USAGE_Y,
                        col.link_collection,
                        col.signed_y,
                        col.y_bits,
                        packet,
                    ),
                ) else {
                    continue;
                };

                let mut usage_len = self.max_digitizer_usages as u32;
                let tip_status = unsafe {
                    HidP_GetUsages(
                        HidP_Input,
                        USAGE_PAGE_DIGITIZER,
                        Some(col.link_collection),
                        usage_buf.as_mut_ptr(),
                        &mut usage_len,
                        ppd,
                        packet_mut,
                    )
                };
                let active_usages = if tip_status == HIDP_STATUS_SUCCESS {
                    let tip_count = (usage_len as usize).min(usage_buf.len());
                    &usage_buf[..tip_count]
                } else {
                    &[]
                };
                let tip_on = active_usages.contains(&USAGE_TIP_SWITCH);

                saw_any = true;
                if record_frame_contact(
                    has_contact_count,
                    &mut self.seen_in_frame,
                    &mut self.active_contacts,
                    col.has_confidence,
                    tip_on,
                    active_usages,
                    TouchContact { id: cid, x, y },
                ) && self.frame_bounds.is_none()
                {
                    self.frame_bounds = Some(col.bounds);
                }
            }

            if has_contact_count {
                if self.expected_contacts > 0 && self.seen_in_frame >= self.expected_contacts {
                    let bounds = self.frame_bounds.unwrap_or(self.default_bounds);
                    let trigger = self.recognizer.feed(now_ms, bounds, &self.active_contacts);
                    self.reset_frame();
                    return trigger;
                }
                None
            } else if saw_any {
                let bounds = self.frame_bounds.unwrap_or(self.default_bounds);
                let trigger = self.recognizer.feed(now_ms, bounds, &self.active_contacts);
                self.reset_frame();
                trigger
            } else {
                None
            }
        }
    }

    fn value_cap_contains(cap: &HIDP_VALUE_CAPS, usage: u16) -> bool {
        if cap.IsRange != 0 {
            let range = unsafe { cap.Anonymous.Range };
            (range.UsageMin..=range.UsageMax).contains(&usage)
        } else {
            let not_range = unsafe { cap.Anonymous.NotRange };
            not_range.Usage == usage
        }
    }

    fn button_cap_contains(cap: &HIDP_BUTTON_CAPS, usage: u16) -> bool {
        if cap.IsRange != 0 {
            let range = unsafe { cap.Anonymous.Range };
            (range.UsageMin..=range.UsageMax).contains(&usage)
        } else {
            let not_range = unsafe { cap.Anonymous.NotRange };
            not_range.Usage == usage
        }
    }

    struct ListenerState {
        threshold_percent: u8,
        cooldown_ms: u64,
        enabled_triggers: HashSet<GestureTrigger>,
        tx: Sender<GestureTrigger>,
        wake: Box<dyn Fn() + Send>,
        stop_flag: Arc<AtomicBool>,
        raw_buf: Vec<u8>,
        packet_buf: Vec<u8>,
        usage_buf: Vec<u16>,
        device_cache: HashMap<isize, Option<DeviceLayout>>,
    }

    impl ListenerState {
        fn new(
            threshold_percent: u8,
            cooldown_ms: u64,
            enabled_triggers: HashSet<GestureTrigger>,
            tx: Sender<GestureTrigger>,
            wake: Box<dyn Fn() + Send>,
            stop_flag: Arc<AtomicBool>,
        ) -> Self {
            Self {
                threshold_percent,
                cooldown_ms,
                enabled_triggers,
                tx,
                wake,
                stop_flag,
                raw_buf: Vec::new(),
                packet_buf: Vec::new(),
                usage_buf: vec![0u16; 64],
                device_cache: HashMap::new(),
            }
        }

        fn handle_wm_input(&mut self, lparam: LPARAM) {
            if self.stop_flag.load(Ordering::Acquire) {
                return;
            }
            let hraw = HRAWINPUT(lparam.0 as *mut _);
            let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
            let mut size = 0u32;
            let probe = unsafe { GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size) };
            if probe == u32::MAX || size < header_size || (size as usize) > MAX_RAW_INPUT_BYTES {
                return;
            }

            if self.raw_buf.len() < size as usize {
                self.raw_buf.resize(size as usize, 0);
            }
            let mut copied_size = size;
            let copied = unsafe {
                GetRawInputData(
                    hraw,
                    RID_INPUT,
                    Some(self.raw_buf.as_mut_ptr().cast()),
                    &mut copied_size,
                    header_size,
                )
            };
            if copied == u32::MAX || copied < header_size {
                return;
            }
            let copied_len = copied as usize;
            if copied_len > self.raw_buf.len() {
                return;
            }

            // Read header unaligned to avoid assuming alignment on the byte buffer.
            let header =
                unsafe { std::ptr::read_unaligned(self.raw_buf.as_ptr().cast::<RAWINPUTHEADER>()) };
            if header.dwType != RIM_TYPEHID.0 || header.hDevice.is_invalid() {
                return;
            }

            let hid_offset = std::mem::offset_of!(RAWINPUT, data);
            let raw_data_offset = hid_offset + std::mem::offset_of!(RAWHID, bRawData);
            if copied_len < raw_data_offset {
                return;
            }
            let dw_size_hid = u32::from_ne_bytes([
                self.raw_buf[hid_offset],
                self.raw_buf[hid_offset + 1],
                self.raw_buf[hid_offset + 2],
                self.raw_buf[hid_offset + 3],
            ]) as usize;
            let dw_count = u32::from_ne_bytes([
                self.raw_buf[hid_offset + 4],
                self.raw_buf[hid_offset + 5],
                self.raw_buf[hid_offset + 6],
                self.raw_buf[hid_offset + 7],
            ]) as usize;
            if dw_size_hid == 0 || dw_count == 0 {
                return;
            }
            let Some(payload_len) = dw_size_hid.checked_mul(dw_count) else {
                return;
            };
            let Some(payload_end) = raw_data_offset.checked_add(payload_len) else {
                return;
            };
            if payload_end > copied_len {
                return;
            }

            let device_key = header.hDevice.0 as isize;
            if !self.device_cache.contains_key(&device_key) {
                if self.device_cache.len() >= MAX_CACHED_DEVICES {
                    self.device_cache.clear();
                }
                let layout = DeviceLayout::from_device(
                    header.hDevice,
                    self.threshold_percent,
                    self.cooldown_ms,
                );
                self.device_cache.insert(device_key, layout);
            }

            let now_ms = unsafe { GetTickCount64() };
            let mut fired = Vec::new();
            {
                let Some(Some(layout)) = self.device_cache.get_mut(&device_key) else {
                    return;
                };
                if self.packet_buf.len() < dw_size_hid {
                    self.packet_buf.resize(dw_size_hid, 0);
                }
                let packet_mut = &mut self.packet_buf[..dw_size_hid];
                for packet in self.raw_buf[raw_data_offset..payload_end].chunks_exact(dw_size_hid) {
                    packet_mut.copy_from_slice(packet);
                    if let Some(trigger) =
                        layout.process_packet(packet, packet_mut, &mut self.usage_buf, now_ms)
                        && self.enabled_triggers.contains(&trigger)
                    {
                        fired.push(trigger);
                    }
                }
            }

            for trigger in fired {
                if self.tx.send(trigger).is_ok() {
                    (self.wake)();
                } else {
                    self.stop_flag.store(true, Ordering::Release);
                    unsafe { PostQuitMessage(0) };
                    return;
                }
            }
        }
    }

    struct MessageWindow {
        hwnd: HWND,
        hwnd_raw: Arc<AtomicIsize>,
        registered: bool,
    }

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            if self.registered {
                let remove = [RAWINPUTDEVICE {
                    usUsagePage: USAGE_PAGE_DIGITIZER,
                    usUsage: USAGE_TOUCH_PAD,
                    dwFlags: RIDEV_REMOVE,
                    hwndTarget: HWND::default(),
                }];
                let _ = unsafe {
                    RegisterRawInputDevices(&remove, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
                };
            }
            self.hwnd_raw.store(0, Ordering::Release);
            if unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
        }
    }

    unsafe extern "system" fn touchpad_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCCREATE => {
                if lparam.0 != 0 {
                    let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
                    if !cs.lpCreateParams.is_null() {
                        unsafe {
                            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize)
                        };
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_INPUT => {
                let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ListenerState;
                if !ptr.is_null() {
                    let state = unsafe { &mut *ptr };
                    state.handle_wm_input(lparam);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCDESTROY => {
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub(super) struct GuardInner {
        stop_flag: Arc<AtomicBool>,
        hwnd_raw: Arc<AtomicIsize>,
        thread_id: u32,
        thread: Option<JoinHandle<()>>,
    }

    impl GuardInner {
        pub(super) fn start(
            cfg: &GesturesSection,
            tx: Sender<GestureTrigger>,
            wake: impl Fn() + Send + 'static,
        ) -> Option<Self> {
            if !cfg.enabled || cfg.bindings.is_empty() {
                return None;
            }
            let enabled_triggers: HashSet<GestureTrigger> = cfg
                .bindings
                .keys()
                .filter_map(|raw| GestureTrigger::parse(raw))
                .collect();
            if enabled_triggers.is_empty() {
                return None;
            }

            let threshold = cfg.swipe_threshold_percent;
            let cooldown_ms = cfg.cooldown_ms;
            let stop_flag = Arc::new(AtomicBool::new(false));
            let hwnd_raw = Arc::new(AtomicIsize::new(0));
            let stop_bg = Arc::clone(&stop_flag);
            let hwnd_bg = Arc::clone(&hwnd_raw);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Option<u32>>();

            let thread = std::thread::Builder::new()
                .name("motionwm-touchpad".to_owned())
                .spawn(move || {
                    let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
                        let _ = ready_tx.send(None);
                        return;
                    };
                    let hinstance: HINSTANCE = hmodule.into();
                    if !ensure_class_registered(hinstance) {
                        let _ = ready_tx.send(None);
                        return;
                    }

                    // Keep `state` pinned on the heap and drop `window` before `state`.
                    let mut state = Box::new(ListenerState::new(
                        threshold,
                        cooldown_ms,
                        enabled_triggers,
                        tx,
                        Box::new(wake),
                        Arc::clone(&stop_bg),
                    ));
                    let hwnd = match unsafe {
                        CreateWindowExW(
                            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                            PCWSTR(class_wide().as_ptr()),
                            PCWSTR::null(),
                            WS_POPUP,
                            0,
                            0,
                            0,
                            0,
                            Some(HWND_MESSAGE),
                            None,
                            Some(hinstance),
                            Some(std::ptr::from_mut(&mut *state).cast()),
                        )
                    } {
                        Ok(h) if !h.0.is_null() => h,
                        _ => {
                            let _ = ready_tx.send(None);
                            return;
                        }
                    };

                    hwnd_bg.store(hwnd.0 as isize, Ordering::Release);
                    let mut window = MessageWindow {
                        hwnd,
                        hwnd_raw: Arc::clone(&hwnd_bg),
                        registered: false,
                    };

                    let rid = [RAWINPUTDEVICE {
                        usUsagePage: USAGE_PAGE_DIGITIZER,
                        usUsage: USAGE_TOUCH_PAD,
                        dwFlags: RIDEV_INPUTSINK,
                        hwndTarget: hwnd,
                    }];
                    if unsafe {
                        RegisterRawInputDevices(&rid, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
                    }
                    .is_err()
                    {
                        let _ = ready_tx.send(None);
                        return;
                    }
                    window.registered = true;

                    let tid = unsafe { GetCurrentThreadId() };
                    let _ = ready_tx.send(Some(tid));

                    let mut msg = MSG::default();
                    while !stop_bg.load(Ordering::Acquire) {
                        let status = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
                        if status <= 0 {
                            break;
                        }
                        let _ = unsafe { TranslateMessage(&msg) };
                        let _ = unsafe { DispatchMessageW(&msg) };
                    }
                    drop(window);
                    drop(state);
                })
                .ok()?;

            match ready_rx.recv() {
                Ok(Some(thread_id)) => Some(Self {
                    stop_flag,
                    hwnd_raw,
                    thread_id,
                    thread: Some(thread),
                }),
                _ => {
                    stop_flag.store(true, Ordering::Release);
                    let _ = thread.join();
                    None
                }
            }
        }

        pub(super) fn shutdown(&mut self) {
            self.stop_flag.store(true, Ordering::Release);
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                let _ = unsafe {
                    PostMessageW(Some(HWND(raw as *mut _)), WM_NULL, WPARAM(0), LPARAM(0))
                };
            }
            if self.thread_id != 0 {
                let _ =
                    unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    impl Drop for GuardInner {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

/// Background Win32 Precision Touchpad HID Raw Input listener (`motionwm-touchpad` thread).
pub struct TouchpadGestureGuard {
    #[cfg(windows)]
    inner: win_listener::GuardInner,
    #[cfg(not(windows))]
    _private: (),
}

impl TouchpadGestureGuard {
    /// Starts the passive Precision Touchpad listener if `cfg.enabled && !cfg.bindings.is_empty()`.
    /// Emits recognized `GestureTrigger`s onto `tx` and invokes `wake` to nudge the UI thread.
    pub fn start(
        cfg: &GesturesSection,
        tx: std::sync::mpsc::Sender<GestureTrigger>,
        wake: impl Fn() + Send + 'static,
    ) -> Option<Self> {
        #[cfg(windows)]
        {
            let inner = win_listener::GuardInner::start(cfg, tx, wake)?;
            Some(Self { inner })
        }
        #[cfg(not(windows))]
        {
            let _ = (cfg, tx, wake);
            None
        }
    }

    pub fn stop(self) {
        #[cfg(windows)]
        {
            let mut inner = self.inner;
            inner.shutdown();
        }
    }
}

#[cfg(any(windows, test))]
const USAGE_TIP_SWITCH: u16 = 0x42;
#[cfg(any(windows, test))]
const USAGE_CONFIDENCE: u16 = 0x47;

/// Returns whether a contact with the reported digitizer button usages passes palm rejection.
/// Devices that omit the optional `Confidence` capability accept all tip-active contacts.
#[cfg(any(windows, test))]
fn contact_is_confident(has_confidence: bool, active_usages: &[u16]) -> bool {
    !has_confidence || active_usages.contains(&USAGE_CONFIDENCE)
}

/// Advances the multi-packet frame contact counter before palm rejection so rejected contacts
/// still count toward `ContactCount`, then records unique confident tip-active contacts.
#[cfg(any(windows, test))]
fn record_frame_contact(
    has_contact_count: bool,
    seen_in_frame: &mut usize,
    active_contacts: &mut Vec<TouchContact>,
    has_confidence: bool,
    tip_on: bool,
    active_usages: &[u16],
    contact: TouchContact,
) -> bool {
    if has_contact_count {
        *seen_in_frame += 1;
    }
    if tip_on
        && contact_is_confident(has_confidence, active_usages)
        && !active_contacts.iter().any(|c| c.id == contact.id)
    {
        active_contacts.push(contact);
        true
    } else {
        false
    }
}

/// Sign-extends a raw logical HID value of `bit_size` bits into an `i32` so signed
/// logical axes match `LogicalMin..=LogicalMax` regardless of `PhysicalMin..=PhysicalMax`.
#[cfg(any(windows, test))]
pub(crate) fn sign_extend_hid_value(raw: u32, bit_size: u16) -> i32 {
    if bit_size == 0 || bit_size >= 32 {
        return raw as i32;
    }
    let shift = 32 - u32::from(bit_size);
    ((raw << shift) as i32) >> shift
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> TouchpadBounds {
        TouchpadBounds {
            min_x: 0,
            max_x: 1000,
            min_y: 0,
            max_y: 1000,
        }
    }

    fn contacts_3(cx: i32, cy: i32, radius: i32) -> [TouchContact; 3] {
        [
            TouchContact {
                id: 1,
                x: cx - radius,
                y: cy,
            },
            TouchContact {
                id: 2,
                x: cx,
                y: cy + radius,
            },
            TouchContact {
                id: 3,
                x: cx + radius,
                y: cy,
            },
        ]
    }

    fn contacts_4(cx: i32, cy: i32, radius: i32) -> [TouchContact; 4] {
        [
            TouchContact {
                id: 1,
                x: cx - radius,
                y: cy,
            },
            TouchContact {
                id: 2,
                x: cx,
                y: cy - radius,
            },
            TouchContact {
                id: 3,
                x: cx + radius,
                y: cy,
            },
            TouchContact {
                id: 4,
                x: cx,
                y: cy + radius,
            },
        ]
    }

    #[test]
    fn three_finger_directional_swipes_fire_expected_triggers() {
        let cases = [
            ((-220, 0), GestureKind::Left),
            ((220, 0), GestureKind::Right),
            ((0, -220), GestureKind::Up),
            ((0, 220), GestureKind::Down),
        ];
        for ((dx, dy), expected) in cases {
            let mut rec = TouchpadRecognizer::new(18, 300);
            assert_eq!(rec.feed(0, bounds(), &contacts_3(500, 500, 80)), None);
            assert_eq!(
                rec.feed(50, bounds(), &contacts_3(500 + dx, 500 + dy, 80)),
                Some(GestureTrigger {
                    fingers: 3,
                    kind: expected,
                })
            );
        }
    }

    #[test]
    fn four_finger_swipes_fire_with_four_finger_count() {
        let cases = [
            ((-220, 0), GestureKind::Left),
            ((220, 0), GestureKind::Right),
            ((0, -220), GestureKind::Up),
            ((0, 220), GestureKind::Down),
        ];
        for ((dx, dy), expected) in cases {
            let mut rec = TouchpadRecognizer::new(18, 300);
            assert_eq!(rec.feed(0, bounds(), &contacts_4(500, 500, 80)), None);
            assert_eq!(
                rec.feed(60, bounds(), &contacts_4(500 + dx, 500 + dy, 80)),
                Some(GestureTrigger {
                    fingers: 4,
                    kind: expected,
                })
            );
        }
    }

    #[test]
    fn pinch_in_and_pinch_out_are_detected() {
        let mut rec = TouchpadRecognizer::new(18, 300);
        // Pinch out: spread grows from 100 -> 300 (+200, well above 18% * 0.85 = 153).
        assert_eq!(rec.feed(0, bounds(), &contacts_3(500, 500, 100)), None);
        assert_eq!(
            rec.feed(50, bounds(), &contacts_3(500, 500, 300)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::PinchOut,
            })
        );

        // Lift and wait past cooldown, then pinch in: spread shrinks from 300 -> 100.
        assert_eq!(rec.feed(100, bounds(), &[]), None);
        assert_eq!(rec.feed(400, bounds(), &contacts_4(500, 500, 300)), None);
        assert_eq!(
            rec.feed(450, bounds(), &contacts_4(500, 500, 100)),
            Some(GestureTrigger {
                fingers: 4,
                kind: GestureKind::PinchIn,
            })
        );
    }

    #[test]
    fn single_fire_per_stroke_and_finger_lift_reset() {
        let mut rec = TouchpadRecognizer::new(18, 300);
        assert_eq!(rec.feed(0, bounds(), &contacts_3(500, 500, 80)), None);
        assert_eq!(
            rec.feed(40, bounds(), &contacts_3(720, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );
        // Further movement in same stroke never fires again, even past cooldown.
        assert_eq!(rec.feed(500, bounds(), &contacts_3(950, 500, 80)), None);

        // Lifting fingers (< 3) resets the stroke so the next swipe can fire.
        assert_eq!(
            rec.feed(520, bounds(), &contacts_3(500, 500, 80)[..2]),
            None
        );
        assert_eq!(rec.feed(550, bounds(), &contacts_3(500, 500, 80)), None);
        assert_eq!(
            rec.feed(600, bounds(), &contacts_3(280, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Left,
            })
        );
    }

    #[test]
    fn cooldown_blocks_rapid_re_fire_after_lift() {
        let mut rec = TouchpadRecognizer::new(18, 300);
        assert_eq!(rec.feed(100, bounds(), &contacts_3(500, 500, 80)), None);
        assert_eq!(
            rec.feed(120, bounds(), &contacts_3(720, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );
        // Lift and start a new stroke inside cooldown (120 + 300 = 420).
        assert_eq!(rec.feed(150, bounds(), &[]), None);
        assert_eq!(rec.feed(200, bounds(), &contacts_3(500, 500, 80)), None);
        assert_eq!(rec.feed(350, bounds(), &contacts_3(280, 500, 80)), None);
        // Crossing cooldown fires using the new stroke's anchor.
        assert_eq!(
            rec.feed(420, bounds(), &contacts_3(280, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Left,
            })
        );
    }

    #[test]
    fn diagonal_noise_and_sub_threshold_motion_do_not_fire() {
        let mut rec = TouchpadRecognizer::new(18, 300);
        assert_eq!(rec.feed(0, bounds(), &contacts_3(500, 500, 80)), None);
        // Sub-threshold horizontal swipe (17% < 18%).
        assert_eq!(rec.feed(40, bounds(), &contacts_3(670, 500, 80)), None);
        // Diagonal motion (dx == dy = 25%).
        assert_eq!(rec.feed(80, bounds(), &contacts_3(750, 750, 80)), None);
        // Pure horizontal past threshold still fires cleanly.
        assert_eq!(
            rec.feed(120, bounds(), &contacts_3(750, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );
    }

    #[test]
    fn parameter_clamping_gap_reset_and_degenerate_bounds() {
        let mut rec = TouchpadRecognizer::new(1, 10);
        assert_eq!(rec.threshold_percent(), 5);
        assert_eq!(rec.cooldown_ms(), 50);

        let rec_high = TouchpadRecognizer::new(99, 5_000);
        assert_eq!(rec_high.threshold_percent(), 60);
        assert_eq!(rec_high.cooldown_ms(), 2_000);

        // Degenerate bounds clamp span to 1 without NaN/panic.
        let flat = TouchpadBounds {
            min_x: 500,
            max_x: 500,
            min_y: 500,
            max_y: 500,
        };
        assert_eq!(rec.feed(0, flat, &contacts_3(500, 500, 0)), None);
        assert_eq!(
            rec.feed(20, flat, &contacts_3(510, 500, 0)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );

        // Gap > 250 ms resets anchor so the moved point becomes the new baseline.
        assert_eq!(rec.feed(400, bounds(), &contacts_3(100, 500, 80)), None);
        assert_eq!(
            rec.feed(440, bounds(), &contacts_3(200, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );
    }

    #[test]
    fn sign_extend_hid_value_handles_signed_bit_widths() {
        assert_eq!(sign_extend_hid_value(0x0FFF, 12), -1);
        assert_eq!(sign_extend_hid_value(0x0800, 12), -2048);
        assert_eq!(sign_extend_hid_value(0x07FF, 12), 2047);
        assert_eq!(sign_extend_hid_value(0xFFFF, 16), -1);
        assert_eq!(sign_extend_hid_value(0x8000, 16), -32768);
        assert_eq!(sign_extend_hid_value(0xFFFF_FFFE, 32), -2);
    }

    #[test]
    fn confidence_usage_rejects_palm_and_advances_frame_count() {
        assert!(!contact_is_confident(true, &[USAGE_TIP_SWITCH]));
        assert!(contact_is_confident(
            true,
            &[USAGE_TIP_SWITCH, USAGE_CONFIDENCE]
        ));
        assert!(contact_is_confident(false, &[USAGE_TIP_SWITCH]));

        let base = contacts_3(500, 500, 80);
        let palm = TouchContact {
            id: 9,
            x: 950,
            y: 950,
        };

        // Confidence-capable device: palm with Confidence=0 is ignored, yet seen_in_frame advances.
        let mut seen = 0;
        let mut accepted = Vec::new();
        for c in base {
            assert!(record_frame_contact(
                true,
                &mut seen,
                &mut accepted,
                true,
                true,
                &[USAGE_TIP_SWITCH, USAGE_CONFIDENCE],
                c,
            ));
        }
        let baseline_geom = contact_geometry(&accepted);
        assert!(!record_frame_contact(
            true,
            &mut seen,
            &mut accepted,
            true,
            true,
            &[USAGE_TIP_SWITCH],
            palm,
        ));
        assert_eq!(seen, 4);
        assert_eq!(accepted.len(), 3);
        assert_eq!(contact_geometry(&accepted), baseline_geom);

        // Legacy device without Confidence capability: Tip=1 without Confidence bit is accepted.
        let mut legacy_seen = 0;
        let mut legacy_accepted = Vec::new();
        assert!(record_frame_contact(
            true,
            &mut legacy_seen,
            &mut legacy_accepted,
            false,
            true,
            &[USAGE_TIP_SWITCH],
            palm,
        ));
        assert_eq!(legacy_seen, 1);
        assert_eq!(legacy_accepted, vec![palm]);

        // Duplicate confident contact and lifted contact advance seen_in_frame without adding duplicates.
        assert!(!record_frame_contact(
            true,
            &mut seen,
            &mut accepted,
            true,
            true,
            &[USAGE_TIP_SWITCH, USAGE_CONFIDENCE],
            base[0],
        ));
        assert!(!record_frame_contact(
            true,
            &mut seen,
            &mut accepted,
            true,
            false,
            &[USAGE_CONFIDENCE],
            palm,
        ));
        assert_eq!(seen, 6);
        assert_eq!(accepted.len(), 3);
    }

    #[test]
    fn palm_in_four_contact_frame_completes_as_three_finger_gesture() {
        let mut rec = TouchpadRecognizer::new(18, 300);
        let expected_contacts = 4;
        let frames = [
            (0_u64, contacts_3(300, 500, 80), (950, 950)),
            (50_u64, contacts_3(520, 500, 80), (100, 100)),
        ];
        let mut triggers = Vec::new();

        for (now_ms, fingers, (palm_x, palm_y)) in frames {
            let mut seen_in_frame = 0;
            let mut active_contacts = Vec::new();
            for c in fingers {
                assert!(record_frame_contact(
                    true,
                    &mut seen_in_frame,
                    &mut active_contacts,
                    true,
                    true,
                    &[USAGE_TIP_SWITCH, USAGE_CONFIDENCE],
                    c,
                ));
            }
            assert!(!record_frame_contact(
                true,
                &mut seen_in_frame,
                &mut active_contacts,
                true,
                true,
                &[USAGE_TIP_SWITCH],
                TouchContact {
                    id: 4,
                    x: palm_x,
                    y: palm_y,
                },
            ));
            assert_eq!(seen_in_frame, expected_contacts);
            assert_eq!(active_contacts.len(), 3);
            triggers.push(rec.feed(now_ms, bounds(), &active_contacts));
        }

        assert_eq!(
            triggers,
            vec![
                None,
                Some(GestureTrigger {
                    fingers: 3,
                    kind: GestureKind::Right,
                }),
            ]
        );
    }

    #[test]
    fn independent_device_recognizers_isolate_strokes_and_resets() {
        let mut dev_a = TouchpadRecognizer::new(18, 300);
        let mut dev_b = TouchpadRecognizer::new(18, 300);

        // Device A anchors at x = 200; stationary contacts on device B at x = 800 must not fire.
        assert_eq!(dev_a.feed(0, bounds(), &contacts_3(200, 500, 80)), None);
        assert_eq!(dev_b.feed(10, bounds(), &contacts_3(800, 500, 80)), None);
        assert_eq!(dev_b.feed(30, bounds(), &contacts_3(800, 500, 80)), None);

        // Zero-contact reset on device B must not cancel device A's active stroke.
        assert_eq!(dev_b.feed(40, bounds(), &[]), None);
        assert_eq!(
            dev_a.feed(50, bounds(), &contacts_3(420, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Right,
            })
        );

        // Device A's cooldown must not suppress an independent swipe on device B.
        assert_eq!(dev_b.feed(55, bounds(), &contacts_3(800, 500, 80)), None);
        assert_eq!(
            dev_b.feed(70, bounds(), &contacts_3(580, 500, 80)),
            Some(GestureTrigger {
                fingers: 3,
                kind: GestureKind::Left,
            })
        );
    }
}

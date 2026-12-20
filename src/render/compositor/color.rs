use std::collections::HashMap;
use std::num::NonZeroU32;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};

const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const ADVANCED_COLOR_MODE_HDR: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct AdvancedColorInfo2 {
    base: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    active_color_mode: u32,
}

fn hdr_active(target: DISPLAYCONFIG_DEVICE_INFO_HEADER) -> bool {
    let mut color = AdvancedColorInfo2::default();
    color.base.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: GET_ADVANCED_COLOR_INFO_2,
        size: size_of::<AdvancedColorInfo2>() as u32,
        ..target
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut color.base.header) } == 0 {
        return color.active_color_mode == ADVANCED_COLOR_MODE_HDR;
    }
    // Pre-24H2 fallback: bit 1 reports advanced color enabled (may include WCG).
    color.base.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
    color.base.header.size = size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
    unsafe {
        DisplayConfigGetDeviceInfo(&mut color.base.header) == 0
            && color.base.Anonymous.value & 2 != 0
    }
}

fn active_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    for _ in 0..3 {
        let mut path_count = 0;
        let mut mode_count = 0;
        let flags = QDC_ONLY_ACTIVE_PATHS;
        if unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) }
            != ERROR_SUCCESS
        {
            break;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        match unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        } {
            ERROR_SUCCESS => {
                paths.truncate(path_count as usize);
                return paths;
            }
            ERROR_INSUFFICIENT_BUFFER => continue,
            _ => break,
        }
    }
    Vec::new()
}

pub(super) fn hdr_white_levels() -> HashMap<String, NonZeroU32> {
    let mut levels = HashMap::new();
    for path in active_paths() {
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if !hdr_active(white.header) {
            continue;
        }
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 {
            continue;
        }
        let name = String::from_utf16_lossy(&source.viewGdiDeviceName);
        let level = if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 {
            white.SDRWhiteLevel.max(1000)
        } else {
            1000
        };
        levels.insert(
            name.trim_end_matches('\0').to_owned(),
            NonZeroU32::new(level).unwrap(),
        );
    }
    levels
}

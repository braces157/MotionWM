//! Compute shader and equivalent CPU fallback sample conversion.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{HRESULT, PCSTR, w};

use super::TileCell;

const HLSL_GRID_SHADER: &str = r#"
Texture2D<float4> SrcTex : register(t0);

struct TileCell {
    uint w0;
    uint w1;
    uint w2;
    uint w3;
};

RWStructuredBuffer<TileCell> OutCells : register(u0);

cbuffer Params : register(b0) {
    uint ValidW;
    uint ValidH;
    uint OldW;
    uint OldH;
    uint MarginPx;
    uint Flags;
    float ScRgbScale;
    uint Pad1;
};

TileCell SampleRect(
    uint x0,
    uint x1,
    uint y0,
    uint y1,
    uint clampMinX,
    uint clampMaxX,
    uint clampMinY,
    uint clampMaxY
) {
    uint opaqueCount = 0;
    uint nonBlackCount = 0;
    uint edgeCount = 0;
    uint sumR = 0, sumG = 0, sumB = 0, sumA = 0;
    uint minR = 255, minG = 255, minB = 255;
    uint maxR = 0, maxG = 0, maxB = 0;
    uint minLuma = 255, maxLuma = 0;
    uint beyondSdr = 0;

    uint prevRowR[6];
    uint prevRowG[6];
    uint prevRowB[6];

    [loop]
    for (uint sy = 0; sy < 6; ++sy) {
        uint py = y0 + ((y1 > y0) ? ((sy * 2 + 1) * (y1 - y0)) / 12 : 0);
        py = clamp(py, clampMinY, clampMaxY);
        uint prevR = 0, prevG = 0, prevB = 0;
        [unroll]
        for (uint sx = 0; sx < 6; ++sx) {
            uint px = x0 + ((x1 > x0) ? ((sx * 2 + 1) * (x1 - x0)) / 12 : 0);
            px = clamp(px, clampMinX, clampMaxX);

            float4 c = SrcTex.Load(int3(px, py, 0));
            if (ScRgbScale > 0.0) {
                float3 relative = c.rgb * ScRgbScale;
                if (any(relative > 1.02) || any(relative < -0.01)) beyondSdr++;
                float3 linearRgb = saturate(relative);
                c.rgb = linearRgb <= 0.0031308 ? 12.92 * linearRgb
                    : 1.055 * pow(linearRgb, 1.0 / 2.4) - 0.055;
            }
            uint r = (uint)round(saturate(c.r) * 255.0);
            uint g = (uint)round(saturate(c.g) * 255.0);
            uint b = (uint)round(saturate(c.b) * 255.0);
            uint a = (uint)round(saturate(c.a) * 255.0);

            if (a > 0) {
                opaqueCount++;
                if ((r | g | b) != 0) nonBlackCount++;
                sumR += r; sumG += g; sumB += b;
                minR = min(minR, r); minG = min(minG, g); minB = min(minB, b);
                maxR = max(maxR, r); maxG = max(maxG, g); maxB = max(maxB, b);
                uint luma = (r * 77 + g * 150 + b * 29) >> 8;
                minLuma = min(minLuma, luma);
                maxLuma = max(maxLuma, luma);
            }
            sumA += a;

            if (sx > 0) {
                uint dr = (r > prevR) ? (r - prevR) : (prevR - r);
                uint dg = (g > prevG) ? (g - prevG) : (prevG - g);
                uint db = (b > prevB) ? (b - prevB) : (prevB - b);
                if (max(dr, max(dg, db)) >= 10) edgeCount++;
            }
            if (sy > 0) {
                uint dr = (r > prevRowR[sx]) ? (r - prevRowR[sx]) : (prevRowR[sx] - r);
                uint dg = (g > prevRowG[sx]) ? (g - prevRowG[sx]) : (prevRowG[sx] - g);
                uint db = (b > prevRowB[sx]) ? (b - prevRowB[sx]) : (prevRowB[sx] - b);
                if (max(dr, max(dg, db)) >= 10) edgeCount++;
            }
            prevR = r; prevG = g; prevB = b;
            prevRowR[sx] = r; prevRowG[sx] = g; prevRowB[sx] = b;
        }
    }

    uint avgR = (opaqueCount > 0) ? (sumR / opaqueCount) : 0;
    uint avgG = (opaqueCount > 0) ? (sumG / opaqueCount) : 0;
    uint avgB = (opaqueCount > 0) ? (sumB / opaqueCount) : 0;
    uint avgA = sumA / 36;
    uint spread = (opaqueCount > 0)
        ? max(maxR - minR, max(maxG - minG, maxB - minB))
        : 0;
    uint mx = max(avgR, max(avgG, avgB));
    uint mn = min(avgR, min(avgG, avgB));
    uint chroma = mx - mn;

    TileCell res;
    res.w0 = (opaqueCount & 0xFFFF) | ((nonBlackCount & 0xFFFF) << 16);
    res.w1 = (edgeCount & 0xFFFF) | ((spread & 0xFFFF) << 16);
    res.w2 = (avgB & 0xFF) | ((avgG & 0xFF) << 8) | ((avgR & 0xFF) << 16) | ((avgA & 0xFF) << 24);
    res.w3 = (minLuma & 0xFF) | ((maxLuma & 0xFF) << 8) | ((chroma & 0xFF) << 16)
        | (beyondSdr << 24);
    return res;
}

[numthreads(16, 20, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID) {
    uint tx = tid.x;
    uint ty = tid.y;
    if (tx >= 16 || ty >= 20) return;

    uint maxX = (ValidW > 0) ? (ValidW - 1) : 0;
    uint maxY = (ValidH > 0) ? (ValidH - 1) : 0;
    uint x0 = 0, x1 = 0, y0 = 0, y1 = 0;
    uint clampMinX = 0, clampMaxX = 0, clampMinY = 0, clampMaxY = 0;
    uint outIdx = ty * 16 + tx;

    if (ty < 16) {
        x0 = (tx * ValidW) / 16;
        x1 = ((tx + 1) * ValidW) / 16;
        y0 = (ty * ValidH) / 16;
        y1 = ((ty + 1) * ValidH) / 16;
        clampMinX = min(MarginPx, maxX);
        clampMaxX = (maxX > MarginPx) ? (maxX - MarginPx) : maxX;
        clampMinY = min(MarginPx, maxY);
        clampMaxY = (maxY > MarginPx) ? (maxY - MarginPx) : maxY;
    } else if (ty == 16) {
        outIdx = 256u + tx;
        if ((Flags & 1u) == 0u || ValidW <= OldW) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dw = ValidW - OldW;
        if (dw > 300u) {
            uint rightInset = min(max(MarginPx, 8u), dw / 8u);
            uint rx1 = (ValidW > rightInset) ? (ValidW - rightInset) : ValidW;
            uint outerW = max(1u, min(dw / 5u, 160u));
            x0 = max(OldW, (rx1 > outerW) ? (rx1 - outerW) : OldW);
            x1 = max(x0 + 1u, rx1);
        } else {
            uint rightInset = (dw > 180u) ? min(max(MarginPx, dw / 16u), 16u) : min(MarginPx, dw / 4u);
            x0 = min(OldW, maxX);
            x1 = (ValidW > rightInset) ? max(x0 + 1u, ValidW - rightInset) : (x0 + 1u);
        }
        x1 = min(x1, ValidW);
        clampMinX = x0;
        clampMaxX = (x1 > 0u) ? (x1 - 1u) : x0;

        uint yPad = (ValidH >= 64u) ? (ValidH / 16u) : min(MarginPx, ValidH / 4u);
        uint ySpan = (ValidH > yPad * 2u) ? (ValidH - yPad * 2u) : ValidH;
        y0 = yPad + (tx * ySpan) / 16u;
        y1 = yPad + ((tx + 1u) * ySpan) / 16u;
        y1 = max(y1, min(y0 + 1u, ValidH));
        clampMinY = min(yPad, maxY);
        clampMaxY = (maxY > yPad) ? (maxY - yPad) : maxY;
    } else if (ty == 17) {
        outIdx = 272u + tx;
        if ((Flags & 2u) == 0u || ValidH <= OldH) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dh = ValidH - OldH;
        if (dh > 300u) {
            uint botInset = min(max(MarginPx, 8u), dh / 8u);
            uint by1 = (ValidH > botInset) ? (ValidH - botInset) : ValidH;
            uint outerH = max(1u, min(dh / 5u, 160u));
            y0 = max(OldH, (by1 > outerH) ? (by1 - outerH) : OldH);
            y1 = max(y0 + 1u, by1);
        } else {
            uint botInset = (dh > 180u) ? min(max(MarginPx, dh / 16u), 16u) : min(MarginPx, dh / 4u);
            y0 = min(OldH, maxY);
            y1 = (ValidH > botInset) ? max(y0 + 1u, ValidH - botInset) : (y0 + 1u);
        }
        y1 = min(y1, ValidH);
        clampMinY = y0;
        clampMaxY = (y1 > 0u) ? (y1 - 1u) : y0;

        uint xPad = (ValidW >= 64u) ? (ValidW / 16u) : min(MarginPx, ValidW / 4u);
        uint xSpan = (ValidW > xPad * 2u) ? (ValidW - xPad * 2u) : ValidW;
        x0 = xPad + (tx * xSpan) / 16u;
        x1 = xPad + ((tx + 1u) * xSpan) / 16u;
        x1 = max(x1, min(x0 + 1u, ValidW));
        clampMinX = min(xPad, maxX);
        clampMaxX = (maxX > xPad) ? (maxX - xPad) : maxX;
    } else if (ty == 18) {
        outIdx = 288u + tx;
        if ((Flags & 4u) == 0u || ValidW <= OldW) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dw = ValidW - OldW;
        uint seamPad = min(8u, dw / 8u);
        uint rightInset = min(max(MarginPx, 8u), dw / 8u);
        uint seamW = max(1u, min(dw / 4u, 200u));
        x0 = min(OldW + seamPad, maxX);
        uint limitX = (ValidW > rightInset) ? (ValidW - rightInset) : ValidW;
        x1 = min(max(x0 + 1u, x0 + seamW), max(x0 + 1u, limitX));
        x1 = min(x1, ValidW);
        clampMinX = x0;
        clampMaxX = (x1 > 0u) ? (x1 - 1u) : x0;

        uint yPad = (ValidH >= 64u) ? (ValidH / 16u) : min(MarginPx, ValidH / 4u);
        uint ySpan = (ValidH > yPad * 2u) ? (ValidH - yPad * 2u) : ValidH;
        y0 = yPad + (tx * ySpan) / 16u;
        y1 = yPad + ((tx + 1u) * ySpan) / 16u;
        y1 = max(y1, min(y0 + 1u, ValidH));
        clampMinY = min(yPad, maxY);
        clampMaxY = (maxY > yPad) ? (maxY - yPad) : maxY;
    } else {
        outIdx = 304u + tx;
        if ((Flags & 8u) == 0u || ValidH <= OldH) {
            TileCell zeroCell = { 0, 0, 0, 0 };
            OutCells[outIdx] = zeroCell;
            return;
        }
        uint dh = ValidH - OldH;
        uint seamPad = min(8u, dh / 8u);
        uint botInset = min(max(MarginPx, 8u), dh / 8u);
        uint seamH = max(1u, min(dh / 4u, 200u));
        y0 = min(OldH + seamPad, maxY);
        uint limitY = (ValidH > botInset) ? (ValidH - botInset) : ValidH;
        y1 = min(max(y0 + 1u, y0 + seamH), max(y0 + 1u, limitY));
        y1 = min(y1, ValidH);
        clampMinY = y0;
        clampMaxY = (y1 > 0u) ? (y1 - 1u) : y0;

        uint xPad = (ValidW >= 64u) ? (ValidW / 16u) : min(MarginPx, ValidW / 4u);
        uint xSpan = (ValidW > xPad * 2u) ? (ValidW - xPad * 2u) : ValidW;
        x0 = xPad + (tx * xSpan) / 16u;
        x1 = xPad + ((tx + 1u) * xSpan) / 16u;
        x1 = max(x1, min(x0 + 1u, ValidW));
        clampMinX = min(xPad, maxX);
        clampMaxX = (maxX > xPad) ? (maxX - xPad) : maxX;
    }

    OutCells[outIdx] = SampleRect(x0, x1, y0, y1, clampMinX, clampMaxX, clampMinY, clampMaxY);
}
"#;

/// Writes `PageMap` cells. See the `page` module.
const HLSL_PAGE_SHADER: &str = r#"
Texture2D<float4> SrcTex : register(t0);
RWStructuredBuffer<uint> OutCells : register(u0);

cbuffer Params : register(b0) {
    uint Cell;
    uint Cols;
    uint Rows;
    float ScRgbScale;
    // Where the first row starts, and the first cell in the buffer.
    uint Top;
    uint Base;
    // Whether the rows count from the lower edge.
    uint IsLow;
    uint Pad;
};

int Luma(uint2 at) {
    float3 c = SrcTex.Load(int3(at, 0)).rgb;
    if (ScRgbScale > 0.0) {
        float3 l = saturate(c * ScRgbScale);
        c = l <= 0.0031308 ? 12.92 * l : 1.055 * pow(l, 1.0 / 2.4) - 0.055;
    }
    uint3 v = (uint3)round(saturate(c) * 255.0);
    return (int)((v.r * 77 + v.g * 150 + v.b * 29) >> 8);
}

int4 Lumas(uint4 columns, uint y) {
    return int4(Luma(uint2(columns.x, y)), Luma(uint2(columns.y, y)),
                Luma(uint2(columns.z, y)), Luma(uint2(columns.w, y)));
}

int Spread(int4 v) {
    return max(max(v.x, v.y), max(v.z, v.w)) - min(min(v.x, v.y), min(v.z, v.w));
}

// The mean and the range of all rows of a cell, and the first row that differs all along from
// the one above it, with plain space on one side, like the edge of a box. A thin line is more
// than that. The highest bit says that it is only the lower end of a line, because something
// hides where that begins.
uint LowCell(uint4 columns, uint top) {
    int4 sums = 0, lows = 255, highs = 0;
    uint edge = 0, last = 0, at = 0;
    int lastWay = 0;
    bool isLine = false, isBusy = false;
    int4 before = Lumas(columns, max(top, 1) - 1);
    [loop]
    for (uint i = 0; i < Cell; ++i) {
        int4 here = Lumas(columns, top + i);
        sums += here;
        lows = min(lows, here);
        highs = max(highs, here);
        int4 by = here - before;
        if (!isLine && all(abs(by) > PAGE_STEP)
            && min(Spread(before), Spread(here)) <= PAGE_STEP) {
            int way = all(by > 0) ? 1 : all(by < 0) ? -1 : 0;
            bool isBack = last > 0 && way != 0 && way != lastWay;
            isLine = isBack && i - at <= Cell / 8;
            uint value = i + 1 + (isBusy && Spread(before) <= PAGE_STEP ? 128 : 0);
            if (isLine) edge = last;
            else if (edge == 0) edge = value;
            // A smooth edge takes two rows.
            if (last == 0 || isBack || i > at + 1) last = value;
            at = i;
            lastWay = way;
        }
        isBusy = any(abs(by) > PAGE_STEP);
        before = here;
    }
    uint mean = (uint)(sums.x + sums.y + sums.z + sums.w) / (Cell * 4);
    uint lo = min(min(lows.x, lows.y), min(lows.z, lows.w));
    uint hi = max(max(highs.x, highs.y), max(highs.z, highs.w));
    return mean | (lo << 8) | (hi << 16) | (edge << 24);
}

[numthreads(8, 8, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= Cols || tid.y >= Rows) return;
    uint2 corner = tid.xy * Cell + uint2(0, Top);
    uint4 columns = corner.x + uint4(1, 3, 5, 7) * Cell / 8;
    uint index = Base + tid.y * Cols + tid.x;
    if (IsLow != 0) {
        OutCells[index] = LowCell(columns, corner.y);
        return;
    }
    int sum = 0, lo = 255, hi = 0;
    // Where the cell stops looking like the pixels next to it, from both sides. 15 and 0
    // stand for nowhere.
    int first = 15, last = 0;
    [unroll]
    for (uint row = 0; row < 4; ++row) {
        uint y = corner.y + (row * 2 + 1) * Cell / 8;
        int4 lumas = Lumas(columns, y);
        sum += lumas.x + lumas.y + lumas.z + lumas.w;
        lo = min(lo, min(min(lumas.x, lumas.y), min(lumas.z, lumas.w)));
        hi = max(hi, max(max(lumas.x, lumas.y), max(lumas.z, lumas.w)));
        // The window has a border.
        int from = corner.x == 0 ? 3 : 0;
        int before = Luma(uint2(max(corner.x + from * Cell / 16, 1) - 1, y));
        int after = Luma(uint2(corner.x + Cell, y));
        // The first and the last pixel have to be among them, or an edge gets lost.
        [loop]
        for (int part = from; part <= 16; ++part) {
            int luma = Luma(uint2(corner.x + min(part * Cell / 16, Cell - 1), y));
            if (abs(luma - before) > PAGE_STEP) first = min(first, min(part, 14));
            if (abs(luma - after) > PAGE_STEP) last = max(last, clamp(part, 1, 15));
        }
    }
    OutCells[index] = (sum / 16) | (lo << 8) | (hi << 16) | (first << 24) | (last << 28);
}
"#;

type D3dCompileFn = unsafe extern "system" fn(
    p_src_data: *const c_void,
    src_data_size: usize,
    p_source_name: PCSTR,
    p_defines: *const c_void,
    p_include: *mut ID3DInclude,
    p_entrypoint: PCSTR,
    p_target: PCSTR,
    flags1: u32,
    flags2: u32,
    pp_code: *mut Option<ID3DBlob>,
    pp_error_msgs: *mut Option<ID3DBlob>,
) -> HRESULT;

pub(super) fn compile_grid_cs_bytecode() -> Option<&'static [u8]> {
    static BYTECODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    BYTECODE
        .get_or_init(|| compile_shader(HLSL_GRID_SHADER, c"CSMain", c"cs_5_0"))
        .as_deref()
}

pub(super) fn compile_page_cs_bytecode() -> Option<&'static [u8]> {
    static BYTECODE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    BYTECODE
        .get_or_init(|| {
            let source = HLSL_PAGE_SHADER.replace("PAGE_STEP", &super::page::STEP.to_string());
            compile_shader(&source, c"CSMain", c"cs_5_0")
        })
        .as_deref()
}

/// Compiles one entry point of `source` for a shader model such as `ps_5_0`.
pub(in crate::render::compositor) fn compile_shader(
    source: &str,
    entry: &std::ffi::CStr,
    model: &std::ffi::CStr,
) -> Option<Vec<u8>> {
    struct LibraryGuard(windows::Win32::Foundation::HMODULE);
    impl Drop for LibraryGuard {
        fn drop(&mut self) {
            let _ = unsafe { windows::Win32::Foundation::FreeLibrary(self.0) };
        }
    }
    let module = unsafe { LoadLibraryW(w!("d3dcompiler_47.dll")) }.ok()?;
    let _lib = LibraryGuard(module);
    let proc = unsafe { GetProcAddress(module, PCSTR(c"D3DCompile".as_ptr().cast())) }?;
    let d3d_compile: D3dCompileFn = unsafe { std::mem::transmute(proc) };
    let src = source.as_bytes();
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let hr = unsafe {
        d3d_compile(
            src.as_ptr().cast(),
            src.len(),
            PCSTR(c"motionwm.hlsl".as_ptr().cast()),
            std::ptr::null(),
            std::ptr::null_mut(),
            PCSTR(entry.as_ptr().cast()),
            PCSTR(model.as_ptr().cast()),
            1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
            0,
            &mut code,
            &mut errs,
        )
    };
    let bytes = if hr.is_err() {
        if let Some(blob) = errs.take() {
            let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
            let len = unsafe { blob.GetBufferSize() };
            let msg = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) });
            eprintln!("MotionWM shader compile failed: {msg}");
        }
        None
    } else if let Some(blob) = code.take() {
        let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
        let len = unsafe { blob.GetBufferSize() };
        if ptr.is_null() || len == 0 {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
        }
    } else {
        None
    };
    // Drop COM blobs owned by d3dcompiler_47.dll before `_lib` unloads it.
    drop(code);
    drop(errs);
    bytes
}

pub(super) fn scrgb_to_bgra(rgba: [u16; 4], scale: f32) -> [u8; 4] {
    fn positive_half(bits: u16) -> f32 {
        match bits >> 10 {
            0 => f32::from(bits) * 2.0_f32.powi(-24),
            1..=30 => f32::from_bits((u32::from(bits) << 13) + ((127 - 15) << 23)),
            31 if bits == 0x7c00 => f32::INFINITY,
            _ => 0.0,
        }
    }

    let srgb = |channel| {
        let linear = (positive_half(channel) * scale).min(1.0);
        let encoded = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (encoded * 255.0).round_ties_even() as u8
    };
    let [red, green, blue, alpha] = rgba;
    [
        srgb(blue),
        srgb(green),
        srgb(red),
        (positive_half(alpha) * 255.0).round_ties_even() as u8,
    ]
}

pub(super) fn summarize_2x2_to_cell(px: [[u8; 4]; 4]) -> TileCell {
    let mut op = 0u32;
    let mut nb = 0u32;
    let mut sum = [0u32; 4];
    let mut min_c = [255u8; 3];
    let mut max_c = [0u8; 3];
    let mut edges = 0u16;
    for &[b, g, r, a] in &px {
        sum[3] += u32::from(a);
        if a > 0 {
            op += 1;
            if (b | g | r) != 0 {
                nb += 1;
            }
            sum[0] += u32::from(b);
            sum[1] += u32::from(g);
            sum[2] += u32::from(r);
            min_c[0] = min_c[0].min(b);
            min_c[1] = min_c[1].min(g);
            min_c[2] = min_c[2].min(r);
            max_c[0] = max_c[0].max(b);
            max_c[1] = max_c[1].max(g);
            max_c[2] = max_c[2].max(r);
        }
    }
    for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3)] {
        let diff = px[a][0]
            .abs_diff(px[b][0])
            .max(px[a][1].abs_diff(px[b][1]))
            .max(px[a][2].abs_diff(px[b][2]));
        if diff >= 10 {
            edges += 1;
        }
    }
    // Scale 4-sample counts to 36-sample equivalent so downstream ratios match compute shader.
    let op36 = (op * 9) as u16;
    let nb36 = (nb * 9) as u16;
    let avg = [
        sum[0].checked_div(op).unwrap_or(0) as u8,
        sum[1].checked_div(op).unwrap_or(0) as u8,
        sum[2].checked_div(op).unwrap_or(0) as u8,
        if op > 0 { (sum[3] / 4) as u8 } else { 0 },
    ];
    let spread = if op > 0 {
        u16::from(
            (max_c[0] - min_c[0])
                .max(max_c[1] - min_c[1])
                .max(max_c[2] - min_c[2]),
        )
    } else {
        0
    };
    let mx = avg[0].max(avg[1]).max(avg[2]);
    let mn = avg[0].min(avg[1]).min(avg[2]);
    TileCell::from_stats(op36, nb36, edges * 4, spread, avg, mn, mx, mx - mn)
}

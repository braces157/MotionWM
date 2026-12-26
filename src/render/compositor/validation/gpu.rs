//! D3D11 dispatch, readback slots and ticket lifecycle.

use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX,
    D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
    D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
    D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

use super::page::{MAX_PAGE_CELLS, PageGrid, PageMap};
use super::sampling::{
    compile_grid_cs_bytecode, compile_page_cs_bytecode, scrgb_to_bgra, summarize_2x2_to_cell,
};
use super::{GRID_CELLS, GRID_DIM, RESIZE_GRID_CELLS, ResizeGridResult, STRIP_CELLS, TileCell};
use crate::render::d3d11::D3d11Context;

const INITIAL_COMPUTE_SLOTS: usize = 4;
const INITIAL_FALLBACK_SLOTS: usize = 2;
const MAX_READBACK_SLOTS: usize = 16;
const FLAG_RIGHT_STRIP: u32 = 1;
const FLAG_BOTTOM_STRIP: u32 = 2;
const FLAG_RIGHT_SEAM: u32 = 4;
const FLAG_BOTTOM_SEAM: u32 = 8;
const DEFAULT_MARGIN_PX: u32 = 4;

#[repr(C)]
#[derive(Copy, Clone)]
struct GridParams {
    valid_w: u32,
    valid_h: u32,
    old_w: u32,
    old_h: u32,
    margin_px: u32,
    flags: u32,
    scrgb_scale: f32,
    pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct PageParams {
    grid: PageGrid,
    scrgb_scale: f32,
    top: u32,
    base: u32,
    is_low: u32,
    pad: u32,
}

const GRID_BYTES: usize = std::mem::size_of::<TileCell>() * RESIZE_GRID_CELLS;
const PAGE_BYTES: usize = std::mem::size_of::<u32>() * MAX_PAGE_CELLS;

/// A second pass over the frame that writes a [`PageMap`].
struct PagePass {
    shader: ID3D11ComputeShader,
    cbuffer: ID3D11Buffer,
    cells: ID3D11Buffer,
    view: ID3D11UnorderedAccessView,
}

struct ComputeReadbackSlot {
    buffer: ID3D11Buffer,
    /// The page cells behind the grid, the display scale they were taken at, and the size
    /// of the picture.
    page: Option<(PageGrid, u32, (u32, u32))>,
    hdr: bool,
    in_use: bool,
    version: u64,
    has_right_strip: bool,
    has_bottom_strip: bool,
    has_right_seam: bool,
    has_bottom_seam: bool,
}

struct FallbackReadbackSlot {
    texture: ID3D11Texture2D,
    format: DXGI_FORMAT,
    scrgb_scale: f32,
    in_use: bool,
    version: u64,
    has_right_strip: bool,
    has_bottom_strip: bool,
    has_right_seam: bool,
    has_bottom_seam: bool,
}

/// Exclusively-owned, versioned asynchronous D3D11 compute-shader grid analyzer.
///
/// Each pending request reserves its own staging readback slot until it is
/// either read back or explicitly discarded via [`Self::discard_ticket`],
/// guaranteeing concurrent windows can never overwrite each other's results.
///
/// Falls back cleanly to per-slot batched staging readback textures if the
/// system lacks `d3dcompiler_47.dll` or an incoming WGC texture lacks SRV bind.
pub struct GpuGridValidator {
    d3d11: D3d11Context,
    shader: Option<ID3D11ComputeShader>,
    cbuffer: Option<ID3D11Buffer>,
    uav_buf: Option<ID3D11Buffer>,
    uav: Option<ID3D11UnorderedAccessView>,
    page_pass: Option<PagePass>,
    compute_slots: Vec<ComputeReadbackSlot>,
    fallback_slots: Vec<FallbackReadbackSlot>,
    next_version: u64,
}

/// Pending non-blocking readback ticket from [`GpuGridValidator::dispatch`]
/// or [`GpuGridValidator::dispatch_for_resize`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct PendingGridTicket {
    pub slot: usize,
    pub version: u64,
    pub is_compute: bool,
}

/// An 8-bit picture keeps such a window as it is. Its rounded corners may be transparent.
/// This looks at samples, about 30 pixels apart in a maximized window. A smaller highlight
/// can slip through and is as bright as white until the motion is over.
fn fits_sdr(cells: &[TileCell; GRID_CELLS]) -> bool {
    let at_edge = |i: usize| i == 0 || i == GRID_DIM - 1;
    let is_corner = |i: usize| at_edge(i % GRID_DIM) && at_edge(i / GRID_DIM);
    cells
        .iter()
        .enumerate()
        .all(|(i, c)| c.beyond_sdr_count() == 0 && (is_corner(i) || c.avg_bgra()[3] == 255))
}

fn constant_buffer(dev: &ID3D11Device, bytes: usize) -> Option<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    unsafe { dev.CreateBuffer(&desc, None, Some(&mut buffer)) }.ok()?;
    buffer
}

/// A buffer that a shader fills with `count` cells.
fn cells_buffer(
    dev: &ID3D11Device,
    stride: u32,
    count: u32,
) -> Option<(ID3D11Buffer, ID3D11UnorderedAccessView)> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: stride * count,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: stride,
    };
    let mut buffer = None;
    unsafe { dev.CreateBuffer(&desc, None, Some(&mut buffer)) }.ok()?;
    let buffer = buffer?;
    let view_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D11_BUFFER_UAV {
                FirstElement: 0,
                NumElements: count,
                Flags: 0,
            },
        },
    };
    let mut view = None;
    unsafe { dev.CreateUnorderedAccessView(&buffer, Some(&view_desc), Some(&mut view)) }.ok()?;
    Some((buffer, view?))
}

/// The caller holds the context lock.
unsafe fn write_params<T: Copy>(
    ctx: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    value: &T,
) -> bool {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        if ctx
            .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_err()
        {
            return false;
        }
        mapped.pData.cast::<T>().write_unaligned(*value);
        ctx.Unmap(buffer, 0);
    }
    true
}

/// The caller holds the context lock.
unsafe fn copy_bytes(
    ctx: &ID3D11DeviceContext,
    from: &ID3D11Buffer,
    bytes: usize,
    to: &ID3D11Buffer,
    at: usize,
) {
    let range = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: bytes as u32,
        bottom: 1,
        back: 1,
    };
    unsafe { ctx.CopySubresourceRegion(to, 0, at as u32, 0, 0, from, 0, Some(&range)) };
}

impl GpuGridValidator {
    pub fn new(d3d11: D3d11Context) -> Self {
        let mut validator = Self {
            d3d11: d3d11.clone(),
            shader: None,
            cbuffer: None,
            uav_buf: None,
            uav: None,
            page_pass: None,
            compute_slots: Vec::with_capacity(INITIAL_COMPUTE_SLOTS),
            fallback_slots: Vec::with_capacity(INITIAL_FALLBACK_SLOTS),
            next_version: 1,
        };
        validator.init_compute();
        validator.init_fallback_staging();
        validator
    }

    pub fn uses_compute_shader(&self) -> bool {
        self.shader.is_some()
    }

    pub fn in_use_count(&self) -> usize {
        self.compute_slots.iter().filter(|s| s.in_use).count()
            + self.fallback_slots.iter().filter(|s| s.in_use).count()
    }

    #[cfg(test)]
    pub(crate) fn disable_compute_for_test(&mut self) {
        self.shader = None;
    }

    fn next_ticket_version(&mut self) -> u64 {
        let v = self.next_version;
        self.next_version = self.next_version.wrapping_add(1).max(1);
        v
    }

    fn create_compute_staging_buffer(&self) -> Option<ID3D11Buffer> {
        let total_bytes = (GRID_BYTES + PAGE_BYTES) as u32;
        let stg_desc = D3D11_BUFFER_DESC {
            ByteWidth: total_bytes,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut buf = None;
        unsafe {
            self.d3d11
                .device()
                .CreateBuffer(&stg_desc, None, Some(&mut buf))
                .ok()?;
        }
        buf
    }

    fn create_fallback_staging_texture(&self, format: DXGI_FORMAT) -> Option<ID3D11Texture2D> {
        // 32x32 full grid + 4 x (32x2) strip bands (right, bottom, right seam, bottom seam).
        let desc = D3D11_TEXTURE2D_DESC {
            Width: (GRID_DIM * 2) as u32,
            Height: (GRID_DIM * 2 + 8) as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            self.d3d11
                .device()
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .ok()?;
        }
        tex
    }

    fn init_compute(&mut self) {
        let Some(bytecode) = compile_grid_cs_bytecode() else {
            return;
        };
        let dev = self.d3d11.device();
        let mut cs = None;
        if unsafe { dev.CreateComputeShader(bytecode, None, Some(&mut cs)) }.is_err() {
            return;
        }
        let Some(cs) = cs else {
            return;
        };

        let cb = constant_buffer(dev, std::mem::size_of::<GridParams>());
        let Some((uav_buf, uav)) = cells_buffer(
            dev,
            std::mem::size_of::<TileCell>() as u32,
            RESIZE_GRID_CELLS as u32,
        ) else {
            return;
        };

        let mut slots = Vec::with_capacity(INITIAL_COMPUTE_SLOTS);
        for _ in 0..INITIAL_COMPUTE_SLOTS {
            let Some(buffer) = self.create_compute_staging_buffer() else {
                return;
            };
            slots.push(ComputeReadbackSlot {
                buffer,
                page: None,
                hdr: false,
                in_use: false,
                version: 0,
                has_right_strip: false,
                has_bottom_strip: false,
                has_right_seam: false,
                has_bottom_seam: false,
            });
        }

        self.shader = Some(cs);
        self.cbuffer = cb;
        self.uav_buf = Some(uav_buf);
        self.uav = Some(uav);
        self.page_pass = self.create_page_pass();
        self.compute_slots = slots;
    }

    fn create_page_pass(&self) -> Option<PagePass> {
        let dev = self.d3d11.device();
        let mut shader = None;
        unsafe { dev.CreateComputeShader(compile_page_cs_bytecode()?, None, Some(&mut shader)) }
            .ok()?;
        let (cells, view) = cells_buffer(dev, 4, MAX_PAGE_CELLS as u32)?;
        Some(PagePass {
            shader: shader?,
            cbuffer: constant_buffer(dev, std::mem::size_of::<PageParams>())?,
            cells,
            view,
        })
    }

    fn init_fallback_staging(&mut self) {
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        for _ in 0..INITIAL_FALLBACK_SLOTS {
            if let Some(texture) = self.create_fallback_staging_texture(format) {
                self.fallback_slots.push(FallbackReadbackSlot {
                    texture,
                    format,
                    scrgb_scale: 0.0,
                    in_use: false,
                    version: 0,
                    has_right_strip: false,
                    has_bottom_strip: false,
                    has_right_seam: false,
                    has_bottom_seam: false,
                });
            }
        }
    }

    fn acquire_compute_slot(
        &mut self,
        has_right_strip: bool,
        has_bottom_strip: bool,
        has_right_seam: bool,
        has_bottom_seam: bool,
    ) -> Option<(usize, u64)> {
        let idx = if let Some(free) = self.compute_slots.iter().position(|s| !s.in_use) {
            free
        } else if self.compute_slots.len() < MAX_READBACK_SLOTS {
            let buffer = self.create_compute_staging_buffer()?;
            let idx = self.compute_slots.len();
            self.compute_slots.push(ComputeReadbackSlot {
                buffer,
                page: None,
                hdr: false,
                in_use: false,
                version: 0,
                has_right_strip: false,
                has_bottom_strip: false,
                has_right_seam: false,
                has_bottom_seam: false,
            });
            idx
        } else {
            return None;
        };
        let version = self.next_ticket_version();
        let slot = &mut self.compute_slots[idx];
        slot.in_use = true;
        slot.version = version;
        slot.has_right_strip = has_right_strip;
        slot.has_bottom_strip = has_bottom_strip;
        slot.has_right_seam = has_right_seam;
        slot.has_bottom_seam = has_bottom_seam;
        Some((idx, version))
    }

    fn acquire_fallback_slot(
        &mut self,
        format: DXGI_FORMAT,
        scrgb_scale: f32,
        has_right_strip: bool,
        has_bottom_strip: bool,
        has_right_seam: bool,
        has_bottom_seam: bool,
    ) -> Option<(usize, u64)> {
        let idx = if let Some(free) = self
            .fallback_slots
            .iter()
            .position(|slot| !slot.in_use && slot.format == format)
        {
            free
        } else if self.fallback_slots.len() < MAX_READBACK_SLOTS {
            let texture = self.create_fallback_staging_texture(format)?;
            let idx = self.fallback_slots.len();
            self.fallback_slots.push(FallbackReadbackSlot {
                texture,
                format,
                scrgb_scale,
                in_use: false,
                version: 0,
                has_right_strip: false,
                has_bottom_strip: false,
                has_right_seam: false,
                has_bottom_seam: false,
            });
            idx
        } else {
            let free = self.fallback_slots.iter().position(|slot| !slot.in_use)?;
            self.fallback_slots[free].texture = self.create_fallback_staging_texture(format)?;
            self.fallback_slots[free].format = format;
            free
        };
        let version = self.next_ticket_version();
        let slot = &mut self.fallback_slots[idx];
        slot.in_use = true;
        slot.version = version;
        slot.scrgb_scale = scrgb_scale;
        slot.has_right_strip = has_right_strip;
        slot.has_bottom_strip = has_bottom_strip;
        slot.has_right_seam = has_right_seam;
        slot.has_bottom_seam = has_bottom_seam;
        Some((idx, version))
    }

    /// Releases a previously issued ticket when its owner cancels, retargets,
    /// or observes a newer invalidating frame before readback completes.
    pub fn discard_ticket(&mut self, ticket: PendingGridTicket) {
        if ticket.is_compute {
            if let Some(slot) = self.compute_slots.get_mut(ticket.slot)
                && slot.in_use
                && slot.version == ticket.version
            {
                slot.in_use = false;
            }
        } else if let Some(slot) = self.fallback_slots.get_mut(ticket.slot)
            && slot.in_use
            && slot.version == ticket.version
        {
            slot.in_use = false;
        }
    }

    /// Submits GPU compute analysis (non-blocking) for `texture` and returns an
    /// exclusively-owned ticket whose result can be polled with [`Self::try_read_grid`].
    pub fn dispatch(
        &mut self,
        texture: &ID3D11Texture2D,
        valid_w: u32,
        valid_h: u32,
    ) -> Option<PendingGridTicket> {
        self.dispatch_for_resize(texture, valid_w, valid_h, valid_w, valid_h)
    }

    /// Submits GPU analysis (non-blocking) for a resize from `(old_w, old_h)` to
    /// `(valid_w, valid_h)`, sampling both the 16x16 grid and any newly exposed
    /// right/bottom strips in a single GPU dispatch.
    pub fn dispatch_for_resize(
        &mut self,
        texture: &ID3D11Texture2D,
        old_w: u32,
        old_h: u32,
        valid_w: u32,
        valid_h: u32,
    ) -> Option<PendingGridTicket> {
        self.dispatch_frame(texture, (old_w, old_h), (valid_w, valid_h), 1000, None)
    }

    /// With a `page_dpi`, the result also holds a [`PageMap`].
    pub(crate) fn dispatch_frame(
        &mut self,
        texture: &ID3D11Texture2D,
        (old_w, old_h): (u32, u32),
        (valid_w, valid_h): (u32, u32),
        sdr_white_level: u32,
        page_dpi: Option<u32>,
    ) -> Option<PendingGridTicket> {
        if valid_w == 0 || valid_h == 0 {
            return None;
        }
        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut tex_desc) };
        let scrgb_scale = match tex_desc.Format {
            DXGI_FORMAT_B8G8R8A8_UNORM => 0.0,
            DXGI_FORMAT_R16G16B16A16_FLOAT => 1000.0 / sdr_white_level.max(1000) as f32,
            _ => return None,
        };
        let vw = valid_w.min(tex_desc.Width);
        let vh = valid_h.min(tex_desc.Height);
        if vw == 0 || vh == 0 {
            return None;
        }
        let ow = old_w.min(vw);
        let oh = old_h.min(vh);
        let dw = vw.saturating_sub(ow);
        let dh = vh.saturating_sub(oh);
        let has_right_strip = dw > 2;
        let has_bottom_strip = dh > 2;
        let has_right_seam = dw > 300;
        let has_bottom_seam = dh > 300;
        let flags = (u32::from(has_right_strip) * FLAG_RIGHT_STRIP)
            | (u32::from(has_bottom_strip) * FLAG_BOTTOM_STRIP)
            | (u32::from(has_right_seam) * FLAG_RIGHT_SEAM)
            | (u32::from(has_bottom_seam) * FLAG_BOTTOM_SEAM);
        let can_bind_srv = (tex_desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;

        if can_bind_srv
            && self.shader.is_some()
            && self.cbuffer.is_some()
            && self.uav_buf.is_some()
            && self.uav.is_some()
        {
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: tex_desc.Format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            if unsafe {
                self.d3d11.device().CreateShaderResourceView(
                    texture,
                    Some(&srv_desc),
                    Some(&mut srv),
                )
            }
            .is_ok()
                && let Some(srv) = srv
            {
                let (slot_idx, version) = self.acquire_compute_slot(
                    has_right_strip,
                    has_bottom_strip,
                    has_right_seam,
                    has_bottom_seam,
                )?;
                let params = GridParams {
                    valid_w: vw,
                    valid_h: vh,
                    old_w: ow,
                    old_h: oh,
                    margin_px: DEFAULT_MARGIN_PX,
                    flags,
                    scrgb_scale,
                    pad1: 0,
                };
                let cs = self.shader.as_ref().unwrap();
                let cb = self.cbuffer.as_ref().unwrap();
                let uav_buf = self.uav_buf.as_ref().unwrap();
                let uav = self.uav.as_ref().unwrap();
                let page = page_dpi
                    .zip(self.page_pass.as_ref())
                    .map(|(dpi, pass)| (PageGrid::new((vw, vh), dpi), dpi, pass))
                    .filter(|(grid, _, _)| grid.len() > 0);
                self.compute_slots[slot_idx].hdr = scrgb_scale > 0.0;
                self.compute_slots[slot_idx].page =
                    page.as_ref().map(|&(grid, dpi, _)| (grid, dpi, (vw, vh)));
                let staging_buf = &self.compute_slots[slot_idx].buffer;
                let mapped_ok = {
                    let _guard = self.d3d11.lock_context();
                    let ctx = self.d3d11.immediate_context();
                    unsafe {
                        let mut written = write_params(ctx, cb, &params);
                        if written {
                            ctx.CSSetShader(cs, None);
                            ctx.CSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
                            ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
                            ctx.CSSetUnorderedAccessViews(0, 1, Some(&Some(uav.clone())), None);
                            ctx.Dispatch(1, 1, 1);
                        }
                        if written && let Some((grid, dpi, pass)) = page {
                            let from_top = PageParams {
                                grid,
                                scrgb_scale,
                                top: 0,
                                base: 0,
                                is_low: 0,
                                pad: 0,
                            };
                            let from_below = PageParams {
                                top: grid.first_low(vh, dpi),
                                base: grid.len() as u32,
                                is_low: 1,
                                ..from_top
                            };
                            ctx.CSSetShader(&pass.shader, None);
                            ctx.CSSetConstantBuffers(0, Some(&[Some(pass.cbuffer.clone())]));
                            let view = Some(pass.view.clone());
                            ctx.CSSetUnorderedAccessViews(0, 1, Some(&view), None);
                            for params in [from_top, from_below].iter().take(grid.sets()) {
                                written &= write_params(ctx, &pass.cbuffer, params);
                                ctx.Dispatch(grid.cols.div_ceil(8), grid.rows.div_ceil(8), 1);
                            }
                        }
                        // Unbind immediately so WGC / DComp never sees lingering SRV hazard.
                        ctx.CSSetShaderResources(0, Some(&[None]));
                        ctx.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
                        if written {
                            copy_bytes(ctx, uav_buf, GRID_BYTES, staging_buf, 0);
                            if let Some((grid, _, pass)) = page {
                                copy_bytes(
                                    ctx,
                                    &pass.cells,
                                    grid.len() * grid.sets() * 4,
                                    staging_buf,
                                    GRID_BYTES,
                                );
                            }
                        }
                        written
                    }
                };
                if mapped_ok {
                    return Some(PendingGridTicket {
                        slot: slot_idx,
                        version,
                        is_compute: true,
                    });
                }
                self.compute_slots[slot_idx].in_use = false;
                return None;
            }
        }

        // Fallback: copy 32x32 subsampled full grid + optional 32x2 outer-edge and seam strips
        // into an exclusively reserved staging texture.
        let (slot_idx, version) = self.acquire_fallback_slot(
            tex_desc.Format,
            scrgb_scale,
            has_right_strip,
            has_bottom_strip,
            has_right_seam,
            has_bottom_seam,
        )?;
        let staging = &self.fallback_slots[slot_idx].texture;
        let max_x = vw.saturating_sub(1);
        let max_y = vh.saturating_sub(1);
        let _guard = self.d3d11.lock_context();
        let ctx = self.d3d11.immediate_context();
        let copy_px = |dst_x: u32, dst_y: u32, src_x: u32, src_y: u32| {
            let src_box = D3D11_BOX {
                left: src_x,
                top: src_y,
                front: 0,
                right: src_x + 1,
                bottom: src_y + 1,
                back: 1,
            };
            unsafe {
                ctx.CopySubresourceRegion(staging, 0, dst_x, dst_y, 0, texture, 0, Some(&src_box));
            }
        };
        // Use asymmetric (2/7, 5/7) sub-cell offsets inside each 16x16 cell so the
        // 2x2 fallback sampler avoids power-of-2 beat aliasing on periodic UI rows/grids.
        for ty in 0..GRID_DIM {
            let y0 = (u64::from(vh) * ty as u64) / GRID_DIM as u64;
            let y1 = (u64::from(vh) * (ty + 1) as u64) / GRID_DIM as u64;
            let y_span = y1.saturating_sub(y0);
            for dy in 0..2u32 {
                let num = if dy == 0 { 2u64 } else { 5u64 };
                let y = (y0 + (num * y_span) / 7) as u32;
                let y = y.min(max_y);
                for tx in 0..GRID_DIM {
                    let x0 = (u64::from(vw) * tx as u64) / GRID_DIM as u64;
                    let x1 = (u64::from(vw) * (tx + 1) as u64) / GRID_DIM as u64;
                    let x_span = x1.saturating_sub(x0);
                    for dx in 0..2u32 {
                        let num_x = if dx == 0 { 2u64 } else { 5u64 };
                        let x = (x0 + (num_x * x_span) / 7) as u32;
                        let x = x.min(max_x);
                        copy_px((tx as u32) * 2 + dx, (ty as u32) * 2 + dy, x, y);
                    }
                }
            }
        }
        let copy_vertical_strip = |dst_row: u32, sx0: u32, sx1: u32| {
            let clamp_rx1 = sx1.saturating_sub(1).max(sx0);
            let y_pad = if vh >= 64 {
                vh / 16
            } else {
                DEFAULT_MARGIN_PX.min(vh / 4)
            };
            let y_span = vh.saturating_sub(y_pad * 2).max(1);
            let c_min_y = y_pad.min(max_y);
            let c_max_y = max_y.saturating_sub(y_pad).max(c_min_y);
            for cell in 0..STRIP_CELLS {
                let sy0 = y_pad + ((cell as u32) * y_span) / STRIP_CELLS as u32;
                let sy1 = (y_pad + (((cell + 1) as u32) * y_span) / STRIP_CELLS as u32)
                    .max((sy0 + 1).min(vh));
                for dy in 0..2u32 {
                    let py = (sy0 + ((dy * 2 + 1) * sy1.saturating_sub(sy0)) / 4)
                        .clamp(c_min_y, c_max_y);
                    for dx in 0..2u32 {
                        let px = (sx0 + ((dx * 2 + 1) * sx1.saturating_sub(sx0)) / 4)
                            .clamp(sx0, clamp_rx1);
                        copy_px((cell as u32) * 2 + dx, dst_row + dy, px, py);
                    }
                }
            }
        };
        let copy_horizontal_strip = |dst_row: u32, sy0: u32, sy1: u32| {
            let clamp_by1 = sy1.saturating_sub(1).max(sy0);
            let x_pad = if vw >= 64 {
                vw / 16
            } else {
                DEFAULT_MARGIN_PX.min(vw / 4)
            };
            let x_span = vw.saturating_sub(x_pad * 2).max(1);
            let c_min_x = x_pad.min(max_x);
            let c_max_x = max_x.saturating_sub(x_pad).max(c_min_x);
            for cell in 0..STRIP_CELLS {
                let sx0 = x_pad + ((cell as u32) * x_span) / STRIP_CELLS as u32;
                let sx1 = (x_pad + (((cell + 1) as u32) * x_span) / STRIP_CELLS as u32)
                    .max((sx0 + 1).min(vw));
                for dy in 0..2u32 {
                    let py =
                        (sy0 + ((dy * 2 + 1) * sy1.saturating_sub(sy0)) / 4).clamp(sy0, clamp_by1);
                    for dx in 0..2u32 {
                        let px = (sx0 + ((dx * 2 + 1) * sx1.saturating_sub(sx0)) / 4)
                            .clamp(c_min_x, c_max_x);
                        copy_px((cell as u32) * 2 + dx, dst_row + dy, px, py);
                    }
                }
            }
        };
        if has_right_strip {
            let (sx0, sx1) = if dw > 300 {
                let right_inset = DEFAULT_MARGIN_PX.max(8).min(dw / 8);
                let rx1 = vw.saturating_sub(right_inset);
                let outer_w = (dw / 5).clamp(1, 160);
                let sx0 = ow.max(rx1.saturating_sub(outer_w)).min(max_x);
                (sx0, rx1.max(sx0 + 1).min(vw))
            } else {
                let right_inset = if dw > 180 {
                    DEFAULT_MARGIN_PX.max(dw / 16).min(16)
                } else {
                    DEFAULT_MARGIN_PX.min(dw / 4)
                };
                let sx0 = ow.min(max_x);
                (sx0, vw.saturating_sub(right_inset).max(sx0 + 1).min(vw))
            };
            copy_vertical_strip((GRID_DIM * 2) as u32, sx0, sx1);
        }
        if has_bottom_strip {
            let (sy0, sy1) = if dh > 300 {
                let bot_inset = DEFAULT_MARGIN_PX.max(8).min(dh / 8);
                let by1 = vh.saturating_sub(bot_inset);
                let outer_h = (dh / 5).clamp(1, 160);
                let sy0 = oh.max(by1.saturating_sub(outer_h)).min(max_y);
                (sy0, by1.max(sy0 + 1).min(vh))
            } else {
                let bot_inset = if dh > 180 {
                    DEFAULT_MARGIN_PX.max(dh / 16).min(16)
                } else {
                    DEFAULT_MARGIN_PX.min(dh / 4)
                };
                let sy0 = oh.min(max_y);
                (sy0, vh.saturating_sub(bot_inset).max(sy0 + 1).min(vh))
            };
            copy_horizontal_strip((GRID_DIM * 2 + 2) as u32, sy0, sy1);
        }
        if has_right_seam {
            let seam_pad = 8u32.min(dw / 8);
            let right_inset = DEFAULT_MARGIN_PX.max(8).min(dw / 8);
            let seam_w = (dw / 4).clamp(1, 200);
            let sx0 = (ow + seam_pad).min(max_x);
            let limit_x = vw.saturating_sub(right_inset);
            let sx1 = (sx0 + seam_w).min(limit_x.max(sx0 + 1)).min(vw);
            copy_vertical_strip((GRID_DIM * 2 + 4) as u32, sx0, sx1);
        }
        if has_bottom_seam {
            let seam_pad = 8u32.min(dh / 8);
            let bot_inset = DEFAULT_MARGIN_PX.max(8).min(dh / 8);
            let seam_h = (dh / 4).clamp(1, 200);
            let sy0 = (oh + seam_pad).min(max_y);
            let limit_y = vh.saturating_sub(bot_inset);
            let sy1 = (sy0 + seam_h).min(limit_y.max(sy0 + 1)).min(vh);
            copy_horizontal_strip((GRID_DIM * 2 + 6) as u32, sy0, sy1);
        }
        Some(PendingGridTicket {
            slot: slot_idx,
            version,
            is_compute: false,
        })
    }

    /// Attempts to read back the 16x16 grid for `ticket`, releasing its slot on completion.
    ///
    /// When `non_blocking` is true, uses `D3D11_MAP_FLAG_DO_NOT_WAIT` so the GPU
    /// pipeline is never stalled; returns `Ok(false)` while GPU work is pending.
    #[allow(clippy::result_unit_err)]
    pub fn try_read_grid(
        &mut self,
        ticket: PendingGridTicket,
        non_blocking: bool,
        out: &mut [TileCell; GRID_CELLS],
    ) -> Result<bool, ()> {
        let mut full_res = ResizeGridResult::default();
        let ready = self.try_read_resize_grid(ticket, non_blocking, &mut full_res)?;
        if ready {
            out.copy_from_slice(&full_res.full);
        }
        Ok(ready)
    }

    /// Attempts to read back both the 16x16 grid and any newly-exposed resize strips
    /// for `ticket`, verifying exclusive slot ownership and releasing the slot on finish.
    #[allow(clippy::result_unit_err)]
    pub fn try_read_resize_grid(
        &mut self,
        ticket: PendingGridTicket,
        non_blocking: bool,
        out: &mut ResizeGridResult,
    ) -> Result<bool, ()> {
        let flags = if non_blocking {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        } else {
            0
        };
        let _guard = self.d3d11.lock_context();
        let ctx = self.d3d11.immediate_context();
        if ticket.is_compute {
            let slot = self.compute_slots.get_mut(ticket.slot).ok_or(())?;
            if !slot.in_use || slot.version != ticket.version {
                return Err(());
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match unsafe { ctx.Map(&slot.buffer, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
                Ok(()) => {
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            mapped.pData.cast::<TileCell>(),
                            RESIZE_GRID_CELLS,
                        )
                    };
                    out.full.copy_from_slice(&slice[..GRID_CELLS]);
                    out.right_strip
                        .copy_from_slice(&slice[GRID_CELLS..GRID_CELLS + STRIP_CELLS]);
                    out.bottom_strip.copy_from_slice(
                        &slice[GRID_CELLS + STRIP_CELLS..GRID_CELLS + STRIP_CELLS * 2],
                    );
                    out.right_seam_strip.copy_from_slice(
                        &slice[GRID_CELLS + STRIP_CELLS * 2..GRID_CELLS + STRIP_CELLS * 3],
                    );
                    out.bottom_seam_strip
                        .copy_from_slice(&slice[GRID_CELLS + STRIP_CELLS * 3..RESIZE_GRID_CELLS]);
                    out.has_right_strip = slot.has_right_strip;
                    out.has_bottom_strip = slot.has_bottom_strip;
                    out.has_right_seam = slot.has_right_seam;
                    out.has_bottom_seam = slot.has_bottom_seam;
                    out.page = slot.page.map(|(grid, dpi, size)| {
                        let first = unsafe { mapped.pData.cast::<u8>().add(GRID_BYTES) };
                        let count = grid.len() * grid.sets();
                        let cells =
                            unsafe { std::slice::from_raw_parts(first.cast::<u32>(), count) };
                        PageMap::new(grid, dpi, size, cells)
                    });
                    out.fits_sdr = slot.hdr && fits_sdr(&out.full);
                    unsafe { ctx.Unmap(&slot.buffer, 0) };
                    slot.in_use = false;
                    Ok(true)
                }
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                Err(_) => {
                    slot.in_use = false;
                    Err(())
                }
            }
        } else {
            let slot = self.fallback_slots.get_mut(ticket.slot).ok_or(())?;
            if !slot.in_use || slot.version != ticket.version {
                return Err(());
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match unsafe { ctx.Map(&slot.texture, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
                Ok(()) => {
                    let base = mapped.pData.cast::<u8>();
                    let pitch = mapped.RowPitch as usize;
                    let read_2x2 = |cell_x: usize, row_start: usize| -> TileCell {
                        let mut px = [[0u8; 4]; 4];
                        for dy in 0..2 {
                            let row = unsafe { base.add((row_start + dy) * pitch) };
                            for dx in 0..2 {
                                let column = cell_x * 2 + dx;
                                px[dy * 2 + dx] = if slot.format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                                    let rgba = unsafe {
                                        row.cast::<[u16; 4]>().add(column).read_unaligned()
                                    };
                                    scrgb_to_bgra(rgba, slot.scrgb_scale)
                                } else {
                                    unsafe { *row.cast::<[u8; 4]>().add(column) }
                                };
                            }
                        }
                        summarize_2x2_to_cell(px)
                    };
                    for ty in 0..GRID_DIM {
                        for tx in 0..GRID_DIM {
                            out.full[ty * GRID_DIM + tx] = read_2x2(tx, ty * 2);
                        }
                    }
                    if slot.has_right_strip {
                        for cell in 0..STRIP_CELLS {
                            out.right_strip[cell] = read_2x2(cell, GRID_DIM * 2);
                        }
                    } else {
                        out.right_strip = [TileCell::default(); STRIP_CELLS];
                    }
                    if slot.has_bottom_strip {
                        for cell in 0..STRIP_CELLS {
                            out.bottom_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 2);
                        }
                    } else {
                        out.bottom_strip = [TileCell::default(); STRIP_CELLS];
                    }
                    if slot.has_right_seam {
                        for cell in 0..STRIP_CELLS {
                            out.right_seam_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 4);
                        }
                    } else {
                        out.right_seam_strip = [TileCell::default(); STRIP_CELLS];
                    }
                    if slot.has_bottom_seam {
                        for cell in 0..STRIP_CELLS {
                            out.bottom_seam_strip[cell] = read_2x2(cell, GRID_DIM * 2 + 6);
                        }
                    } else {
                        out.bottom_seam_strip = [TileCell::default(); STRIP_CELLS];
                    }
                    out.has_right_strip = slot.has_right_strip;
                    out.has_bottom_strip = slot.has_bottom_strip;
                    out.has_right_seam = slot.has_right_seam;
                    out.has_bottom_seam = slot.has_bottom_seam;
                    out.page = None;
                    out.fits_sdr = false;
                    unsafe { ctx.Unmap(&slot.texture, 0) };
                    slot.in_use = false;
                    Ok(true)
                }
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(false),
                Err(_) => {
                    slot.in_use = false;
                    Err(())
                }
            }
        }
    }
}

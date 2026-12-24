//! Turns the capture of an ordinary window on an HDR display into an 8-bit picture.
//!
//! On such a display a capture holds half floats, in which the white of ordinary windows
//! has the brightness from the Windows settings. Those windows only have 256 steps per
//! channel, though, and get every one of them back. The picture takes half the memory and
//! half the time to copy, and it looks right in recordings that read the screen as SDR,
//! where a half float surface comes out too bright.

use crate::render::compositor::validation::compile_shader;
use crate::render::d3d11::D3d11Context;
use std::num::NonZeroU32;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11PixelShader, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::core::Result;

const SHADER: &str = r#"
Texture2D<float4> Src : register(t0);

cbuffer Params : register(b0) {
    float Scale;
    float3 Pad;
};

float4 VSMain(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float4 PSMain(float4 at : SV_Position) : SV_Target {
    float4 c = Src.Load(int3(at.xy, 0));
    float3 l = saturate(c.rgb * Scale);
    float3 s = l <= 0.0031308 ? 12.92 * l : 1.055 * pow(l, 1.0 / 2.4) - 0.055;
    return float4(floor(s * 255.0 + 0.5) / 255.0, c.a);
}
"#;

pub(super) struct SdrPass {
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    params: ID3D11Buffer,
}

impl SdrPass {
    pub fn new(gpu: &D3d11Context) -> Result<Self> {
        let device = gpu.device();
        let vertex_code = compile_shader(SHADER, c"VSMain", c"vs_5_0").ok_or(E_FAIL)?;
        let pixel_code = compile_shader(SHADER, c"PSMain", c"ps_5_0").ok_or(E_FAIL)?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let (mut vertex, mut pixel, mut params) = (None, None, None);
        unsafe {
            device.CreateVertexShader(&vertex_code, None, Some(&mut vertex))?;
            device.CreatePixelShader(&pixel_code, None, Some(&mut pixel))?;
            device.CreateBuffer(&desc, None, Some(&mut params))?;
        }
        Ok(Self {
            vertex: vertex.ok_or(E_FAIL)?,
            pixel: pixel.ok_or(E_FAIL)?,
            params: params.ok_or(E_FAIL)?,
        })
    }

    /// Draws `from` into `to`, whose size decides how much of it.
    pub fn draw(
        &self,
        gpu: &D3d11Context,
        from: &ID3D11Texture2D,
        to: &ID3D11Texture2D,
        (width, height): (u32, u32),
        white_level: NonZeroU32,
    ) -> Result<()> {
        let (mut source, mut target) = (None, None);
        unsafe {
            gpu.device()
                .CreateShaderResourceView(from, None, Some(&mut source))?;
            gpu.device()
                .CreateRenderTargetView(to, None, Some(&mut target))?;
        }
        let view = D3D11_VIEWPORT {
            Width: width as f32,
            Height: height as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        let params = [1000.0 / white_level.get().max(1000) as f32, 0.0, 0.0, 0.0];
        let _guard = gpu.lock_context();
        let context = gpu.immediate_context();
        unsafe {
            context.UpdateSubresource(&self.params, 0, None, params.as_ptr().cast(), 0, 0);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            context.PSSetShaderResources(0, Some(&[source]));
            context.RSSetViewports(Some(&[view]));
            context.RSSetState(None);
            context.OMSetBlendState(None, None, u32::MAX);
            context.OMSetDepthStencilState(None, 0);
            context.OMSetRenderTargets(Some(&[target]), None);
            context.Draw(3, 0);
            // The capture returns to its pool, and nobody else expects these.
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&[None]), None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compositor::validation::{GpuGridValidator, ResizeGridResult};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
        D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };

    const SIZE: u32 = 256;

    fn half(value: f32) -> u16 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits() + (1 << 12);
        (((bits >> 23 & 255) - 112) << 10 | (bits >> 13 & 1023)) as u16
    }

    /// A window with every 8-bit step of all three channels, as an HDR capture shows it.
    fn capture(gpu: &D3d11Context, level: u32, brightest: f32) -> ID3D11Texture2D {
        let light = |code: u32| {
            let c = code as f32 / 255.0;
            let l = if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            };
            half(l * level as f32 / 1000.0 * if code == 255 { brightest } else { 1.0 })
        };
        let px: Vec<[u16; 4]> = (0..SIZE * SIZE)
            .map(|i| {
                [
                    light(i % 256),
                    light(i / 256),
                    light((i % 256 + i / 256) % 256),
                    half(1.0),
                ]
            })
            .collect();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: SIZE,
            Height: SIZE,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr().cast(),
            SysMemPitch: SIZE * 8,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        unsafe {
            gpu.device()
                .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
        }
        .unwrap();
        texture.unwrap()
    }

    #[test]
    fn every_step_of_an_ordinary_window_survives() {
        let gpu = D3d11Context::new().unwrap();
        let pass = SdrPass::new(&gpu).unwrap();
        for level in [1000, 2000, 2500, 4800] {
            let from = capture(&gpu, level, 1.0);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { from.GetDesc(&mut desc) };
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            let (mut to, mut read) = (None, None);
            unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut to)) }.unwrap();
            desc.BindFlags = 0;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            unsafe { gpu.device().CreateTexture2D(&desc, None, Some(&mut read)) }.unwrap();
            let (to, read) = (to.unwrap(), read.unwrap());
            let white = NonZeroU32::new(level).unwrap();
            pass.draw(&gpu, &from, &to, (SIZE, SIZE), white).unwrap();
            let _guard = gpu.lock_context();
            let context = gpu.immediate_context();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context.CopyResource(&read, &to);
                context
                    .Map(&read, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .unwrap();
            }
            for y in 0..SIZE {
                let row = unsafe {
                    mapped
                        .pData
                        .cast::<u8>()
                        .add((y * mapped.RowPitch) as usize)
                };
                let row = unsafe { std::slice::from_raw_parts(row.cast::<[u8; 4]>(), 256) };
                for (x, px) in row.iter().enumerate() {
                    let (r, g) = (x as u8, y as u8);
                    assert_eq!(*px, [r.wrapping_add(g), g, r, 255], "{r} {g} at {level}");
                }
            }
            unsafe { context.Unmap(&read, 0) };
        }
    }

    #[test]
    fn hdr_content_keeps_its_half_floats() {
        let gpu = D3d11Context::new().unwrap();
        let mut validator = GpuGridValidator::new(gpu.clone());
        let mut fits = |texture: &ID3D11Texture2D| {
            let size = (SIZE, SIZE);
            let ticket = validator
                .dispatch_frame(texture, size, size, 2500, None)
                .unwrap();
            let mut grid = ResizeGridResult::default();
            assert!(
                validator
                    .try_read_resize_grid(ticket, false, &mut grid)
                    .unwrap()
            );
            grid.fits_sdr
        };
        assert!(fits(&capture(&gpu, 2500, 1.0)));
        // Twice as bright as the white of an ordinary window.
        assert!(!fits(&capture(&gpu, 5000, 1.0)));
    }
}

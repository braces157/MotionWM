use std::fmt;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DriverBackend {
    Hardware,
    Warp,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum D3d11Error {
    CreateDeviceFailed(String),
    DxgiCastFailed(String),
    DeviceRemoved(i32),
    UnsupportedPlatform,
}

impl fmt::Display for D3d11Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateDeviceFailed(msg) => write!(f, "D3D11CreateDevice failed: {msg}"),
            Self::DxgiCastFailed(msg) => write!(f, "IDXGIDevice cast failed: {msg}"),
            Self::DeviceRemoved(hr) => write!(f, "D3D11 device removed (HRESULT=0x{hr:08x})"),
            Self::UnsupportedPlatform => write!(f, "Direct3D 11 requires Windows"),
        }
    }
}

impl std::error::Error for D3d11Error {}

/// Reusable Direct3D 11 device & immediate context owned by MotionWM for DirectComposition surfaces.
#[cfg(windows)]
pub struct D3d11Context {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    dxgi_device: windows::Win32::Graphics::Dxgi::IDXGIDevice,
    backend: DriverBackend,
}

#[cfg(windows)]
impl D3d11Context {
    /// Creates a BGRA-capable D3D11 device (Hardware preferred, WARP fallback).
    pub fn new() -> Result<Self, D3d11Error> {
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_11_1,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
        };
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::core::Interface;

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;

        let backend = match unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        } {
            Ok(()) => DriverBackend::Hardware,
            Err(_) => {
                unsafe {
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_WARP,
                        windows::Win32::Foundation::HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                }
                .map_err(|e| D3d11Error::CreateDeviceFailed(e.to_string()))?;
                DriverBackend::Warp
            }
        };

        let device = device.ok_or_else(|| {
            D3d11Error::CreateDeviceFailed("D3D11CreateDevice returned null device".to_owned())
        })?;
        let context = context.ok_or_else(|| {
            D3d11Error::CreateDeviceFailed("D3D11CreateDevice returned null context".to_owned())
        })?;
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| D3d11Error::DxgiCastFailed(e.to_string()))?;

        Ok(Self {
            device,
            context,
            dxgi_device,
            backend,
        })
    }

    pub fn backend(&self) -> DriverBackend {
        self.backend
    }

    pub fn device(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device {
        &self.device
    }

    pub fn immediate_context(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
        &self.context
    }

    pub fn dxgi_device(&self) -> &windows::Win32::Graphics::Dxgi::IDXGIDevice {
        &self.dxgi_device
    }

    /// Checks whether the GPU adapter was reset or removed (display sleep / TDR).
    pub fn check_device_healthy(&self) -> Result<(), D3d11Error> {
        match unsafe { self.device.GetDeviceRemovedReason() } {
            Ok(()) => Ok(()),
            Err(err) => Err(D3d11Error::DeviceRemoved(err.code().0)),
        }
    }
}

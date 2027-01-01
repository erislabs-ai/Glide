//! DXGI Desktop Duplication (Windows 8+, WDDM 1.2 drivers). Faster on
//! capable machines and gives a free "nothing changed" signal; on anything
//! older or on any error Glide falls back to GDI permanently for the session.

use glide_core::geometry::Rect;
use glide_core::imaging::Frame;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::*;

pub struct Dup {
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    pub rect: Rect,
    last: Option<Frame>,
}

// COM pointers here are free-threaded D3D11 objects used by one thread at a time.
unsafe impl Send for Dup {}

impl Dup {
    pub fn new(monitor: Rect) -> Result<Dup, String> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("factory: {e}"))?;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                let mut oi = 0;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    let desc = output.GetDesc().map_err(|e| e.to_string())?;
                    let rc = desc.DesktopCoordinates;
                    let r = Rect::new(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
                    if r == monitor {
                        let output1: IDXGIOutput1 = output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;
                        let mut device = None;
                        let mut ctx = None;
                        D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))
                            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
                        let device = device.ok_or("no device")?;
                        let dup = output1.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput: {e}"))?;
                        return Ok(Dup { _device: device, ctx: ctx.ok_or("no context")?, dup, staging: None, rect: r, last: None });
                    }
                    oi += 1;
                }
                ai += 1;
            }
            Err("monitor not found among DXGI outputs".into())
        }
    }

    /// Latest desktop image. If nothing changed since the previous call, the
    /// cached frame is returned without touching the GPU.
    pub fn grab(&mut self) -> Result<Frame, String> {
        unsafe {
            let timeout = if self.last.is_some() { 0 } else { 500 };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return self.last.clone().ok_or_else(|| "no frame yet".to_string());
                }
                Err(e) => return Err(format!("AcquireNextFrame: {e}")),
            }
            let out = (|| -> Result<Frame, String> {
                let tex: ID3D11Texture2D = res.ok_or("no resource")?.cast().map_err(|e| e.to_string())?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                    return Err("unexpected desktop format".into());
                }
                let need_new = match &self.staging {
                    Some(s) => {
                        let mut sd = D3D11_TEXTURE2D_DESC::default();
                        s.GetDesc(&mut sd);
                        sd.Width != desc.Width || sd.Height != desc.Height
                    }
                    None => true,
                };
                if need_new {
                    let sd = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: desc.SampleDesc,
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut st = None;
                    self._device.CreateTexture2D(&sd, None, Some(&mut st)).map_err(|e| format!("staging: {e}"))?;
                    self.staging = st;
                }
                let staging = self.staging.as_ref().ok_or("no staging")?;
                self.ctx.CopyResource(staging, &tex);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).map_err(|e| format!("Map: {e}"))?;
                let (w, h) = (desc.Width as usize, desc.Height as usize);
                let mut data = Vec::with_capacity(w * h * 4);
                for y in 0..h {
                    let row = std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), w * 4);
                    data.extend_from_slice(row);
                }
                self.ctx.Unmap(staging, 0);
                Ok(Frame { w: w as u32, h: h as u32, stride: w * 4, data })
            })();
            let _ = self.dup.ReleaseFrame();
            let f = out?;
            self.last = Some(f.clone());
            Ok(f)
        }
    }
}

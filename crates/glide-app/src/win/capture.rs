//! Screen capture: GDI BitBlt (works on every Windows version and driver)
//! and an optional DXGI Desktop Duplication path (see `dxgi.rs`).
//! Thumbnails for change detection use StretchBlt(HALFTONE) straight from the
//! screen into a 160x90 DIB, so the full frame is never copied for them.

use glide_core::geometry::Rect;
use glide_core::imaging::Frame;
use glide_core::perception::{THUMB_H, THUMB_W};
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub rect: Rect,
    pub work: Rect,
    pub primary: bool,
    pub index: usize,
    pub count: usize,
}

fn r(rc: &RECT) -> Rect {
    Rect::new(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top)
}

unsafe extern "system" fn enum_cb(h: HMONITOR, _dc: HDC, _rc: *mut RECT, data: LPARAM) -> BOOL {
    let v = &mut *(data.0 as *mut Vec<(Rect, Rect, bool)>);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if GetMonitorInfoW(h, &mut mi).as_bool() {
        v.push((r(&mi.rcMonitor), r(&mi.rcWork), mi.dwFlags & 1 == 1));
    }
    BOOL(1)
}

pub fn monitors() -> Vec<Monitor> {
    let mut v: Vec<(Rect, Rect, bool)> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_cb), LPARAM(&mut v as *mut _ as isize));
    }
    // Primary first, then left-to-right.
    v.sort_by_key(|(rc, _, p)| (!*p, rc.x, rc.y));
    let count = v.len();
    v.into_iter().enumerate().map(|(i, (rect, work, primary))| Monitor { rect, work, primary, index: i, count }).collect()
}

fn monitor_containing(x: i32, y: i32) -> Option<Monitor> {
    monitors().into_iter().find(|m| m.rect.contains(x, y))
}

/// The monitor the user is working on: the foreground window's, else the
/// cursor's, else the primary.
pub fn active_monitor() -> Monitor {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let h = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
            if !h.is_invalid() {
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(h, &mut mi).as_bool() {
                    let rect = r(&mi.rcMonitor);
                    if let Some(m) = monitors().into_iter().find(|m| m.rect == rect) {
                        return m;
                    }
                }
            }
        }
        let mut p = POINT::default();
        if GetCursorPos(&mut p).is_ok() {
            if let Some(m) = monitor_containing(p.x, p.y) {
                return m;
            }
        }
    }
    monitors().into_iter().next().unwrap_or(Monitor { rect: Rect::new(0, 0, 1024, 768), work: Rect::new(0, 0, 1024, 768), primary: true, index: 0, count: 1 })
}

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Dib {
    unsafe fn new(w: i32, h: i32) -> Result<Dib, String> {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| format!("CreateDIBSection: {e}"))?;
        let old = SelectObject(dc, bmp.into());
        Ok(Dib { dc, bmp, old, bits: bits as *mut u8, w, h })
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Reusable GDI capture buffers (one full-size DIB, one thumbnail DIB).
#[derive(Default)]
pub struct Gdi {
    full: Option<Dib>,
    thumb: Option<Dib>,
}

// GDI memory DCs and DIB sections are process-wide objects; a `Gdi` is only
// ever used by one thread at a time (it lives inside a Desktop).
unsafe impl Send for Gdi {}

impl Gdi {
    pub fn capture(&mut self, area: Rect) -> Result<Frame, String> {
        unsafe {
            if self.full.as_ref().map(|d| d.w != area.w || d.h != area.h).unwrap_or(true) {
                self.full = Some(Dib::new(area.w, area.h)?);
            }
            let d = self.full.as_ref().unwrap();
            let screen = GetDC(None);
            // No CAPTUREBLT: avoids cursor flicker; layered windows that opt
            // out of capture (Glide's HUD) stay out of screenshots.
            let ok = BitBlt(d.dc, 0, 0, area.w, area.h, Some(screen), area.x, area.y, SRCCOPY);
            ReleaseDC(None, screen);
            ok.map_err(|e| format!("BitBlt: {e}"))?;
            let len = (area.w * area.h * 4) as usize;
            let data = std::slice::from_raw_parts(d.bits, len).to_vec();
            Ok(Frame { w: area.w as u32, h: area.h as u32, stride: area.w as usize * 4, data })
        }
    }

    /// 160x90 luma thumbnail of `area`, scaled by GDI.
    pub fn thumbnail(&mut self, area: Rect) -> Result<Vec<u8>, String> {
        unsafe {
            if self.thumb.is_none() {
                self.thumb = Some(Dib::new(THUMB_W as i32, THUMB_H as i32)?);
            }
            let d = self.thumb.as_ref().unwrap();
            let screen = GetDC(None);
            SetStretchBltMode(d.dc, HALFTONE);
            let _ = SetBrushOrgEx(d.dc, 0, 0, None);
            let ok = StretchBlt(d.dc, 0, 0, d.w, d.h, Some(screen), area.x, area.y, area.w, area.h, SRCCOPY);
            ReleaseDC(None, screen);
            if !ok.as_bool() {
                return Err("StretchBlt failed".into());
            }
            let px = std::slice::from_raw_parts(d.bits, (d.w * d.h * 4) as usize);
            Ok(px.chunks_exact(4).map(|p| ((p[2] as u32 * 77 + p[1] as u32 * 150 + p[0] as u32 * 29) >> 8) as u8).collect())
        }
    }
}

/// Average luminance (0..1) of the screen inside `area`, sampled through a
/// tiny 16x4 HALFTONE DIB: picks dark or white ink for canvas text. Glide's
/// own overlay windows are excluded from capture, so they never count.
pub fn luma_under(area: Rect) -> Option<f32> {
    if area.w < 1 || area.h < 1 {
        return None;
    }
    unsafe {
        let d = Dib::new(16, 4).ok()?;
        let screen = GetDC(None);
        SetStretchBltMode(d.dc, HALFTONE);
        let _ = SetBrushOrgEx(d.dc, 0, 0, None);
        let ok = StretchBlt(d.dc, 0, 0, d.w, d.h, Some(screen), area.x, area.y, area.w, area.h, SRCCOPY);
        ReleaseDC(None, screen);
        if !ok.as_bool() {
            return None;
        }
        let px = std::slice::from_raw_parts(d.bits, (d.w * d.h * 4) as usize);
        let sum: u32 = px.chunks_exact(4).map(|p| (p[2] as u32 * 54 + p[1] as u32 * 183 + p[0] as u32 * 19) >> 8).sum();
        Some(sum as f32 / (d.w * d.h) as f32 / 255.0)
    }
}

//! The agent's view of Windows: capture + input + UI Automation + shell.

use super::capture::{active_monitor, Gdi, Monitor};
use super::dxgi::Dup;
use glide_core::actions::Action;
use glide_core::agent::{Desktop, RawImage, Shot};
use glide_core::cancel::CancelToken;
use glide_core::config::Config;
use glide_core::geometry::{fit_within, CoordMap, Rect};
use glide_core::imaging::{downscale_to_rgb, encode_jpeg_adaptive, gray_thumb, Frame};
use glide_core::perception::{THUMB_H, THUMB_W};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Set once Desktop Duplication fails anywhere, so we stop retrying it.
static DXGI_BROKEN: AtomicBool = AtomicBool::new(false);
/// One duplication per process, shared by every Desktop (pre-capture and
/// agent threads overlap; Windows limits concurrent duplications).
static DUP: Mutex<Option<Dup>> = Mutex::new(None);

pub struct WinDesktop {
    cfg: Config,
    gdi: Gdi,
    monitor: Monitor,
    epoch: Instant,
}

impl WinDesktop {
    pub fn new(cfg: &Config) -> Self {
        WinDesktop { cfg: cfg.clone(), gdi: Gdi::default(), monitor: active_monitor(), epoch: Instant::now() }
    }

    fn grab(&mut self, m: Rect) -> Result<(Frame, &'static str), String> {
        if self.cfg.use_desktop_duplication && !DXGI_BROKEN.load(Ordering::Relaxed) {
            if let Ok(mut slot) = DUP.lock() {
                if slot.as_ref().map(|d| d.rect != m).unwrap_or(true) {
                    *slot = match Dup::new(m) {
                        Ok(d) => Some(d),
                        Err(e) => {
                            super::util::log(&format!("desktop duplication unavailable, using GDI: {e}"));
                            DXGI_BROKEN.store(true, Ordering::Relaxed);
                            None
                        }
                    };
                }
                if let Some(d) = slot.as_mut() {
                    match d.grab() {
                        Ok(f) if f.w as i32 == m.w && f.h as i32 == m.h => return Ok((f, "dxgi")),
                        Ok(_) => *slot = None, // rotated or mode change: GDI handles it
                        Err(e) => {
                            super::util::log(&format!("desktop duplication error, using GDI: {e}"));
                            *slot = None;
                            DXGI_BROKEN.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        Ok((self.gdi.capture(m)?, "gdi"))
    }

    /// Downscale to the model size and JPEG-encode. Returns the RGB too when
    /// the delta pipeline needs it.
    fn encode(&self, f: &Frame, keep_rgb: bool) -> (String, u32, u32, usize, f64, Option<RawImage>) {
        let t = Instant::now();
        let (w, h) = fit_within(f.w, f.h, self.cfg.screenshot_max_w, self.cfg.screenshot_max_h);
        let rgb = downscale_to_rgb(f, w, h);
        let (jpg, _q) = encode_jpeg_adaptive(&rgb, w, h, self.cfg.jpeg_quality, 40, self.cfg.jpeg_max_bytes);
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpg);
        let raw = keep_rgb.then_some(RawImage { rgb, w, h });
        (b64, w, h, jpg.len(), t.elapsed().as_secs_f64() * 1000.0, raw)
    }
}

impl WinDesktop {
    /// One masking path for every image: mask a password field, or withhold
    /// the image if the check could not be resolved (retried once first).
    fn apply_privacy(&self, frame: &mut glide_core::imaging::Frame, m: Rect, mut p: glide_core::responsive::FocusPrivacy) -> Result<(), String> {
        use glide_core::responsive::{screen_policy, FocusPrivacy};
        if p == FocusPrivacy::Unknown {
            p = super::uia::focus_privacy(400);
        }
        if let Some(r) = screen_policy(true, p)? {
            frame.redact(Rect::new(r[0] - m.x - 4, r[1] - m.y - 4, r[2] + 8, r[3] + 8));
        }
        Ok(())
    }
}

impl Desktop for WinDesktop {
    fn capture(&mut self) -> Result<Shot, String> {
        self.monitor = active_monitor();
        let m = self.monitor.rect;
        let t0 = Instant::now();
        // Older Windows cannot exclude overlay windows from capture: hide
        // the canvas for the duration of the grab.
        let hide = super::canvas::NEEDS_HIDE_FOR_CAPTURE.load(Ordering::SeqCst);
        if hide {
            canvas_hidden(true);
        }
        // Look for a focused password field while the frame is grabbed
        // (both take tens of ms; they used to run one after the other).
        let password = (self.cfg.redact_password_fields && self.cfg.pipeline_overlap).then(super::uia::focus_privacy_async);
        let grabbed = self.grab(m);
        if hide {
            canvas_hidden(false);
        }
        let (mut frame, _path) = grabbed?;
        let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if self.cfg.redact_password_fields {
            let p = match password {
                Some(collect) => collect(),
                None => super::uia::focus_privacy(150),
            };
            self.apply_privacy(&mut frame, m, p)?;
        }
        // The freshness check, the stale-screen guard and settling all
        // compare this thumbnail with `thumbnail()`, which GDI scales
        // (HALFTONE). A software thumbnail of the same frame differs on any
        // text (sparse samples vs a full average), so the screenshot taken
        // while the user spoke always looked stale and was re-captured on
        // the critical path (0.5.7: 25 of 30 requests). Use the same scaler.
        let thumb = match self.gdi.thumbnail(m) {
            Ok(t) => t,
            Err(_) => gray_thumb(&frame, THUMB_W, THUMB_H),
        };
        let keep = self.cfg.screenshot_delta != glide_core::delta::DeltaMode::Off;
        let (b64, w, h, bytes, encode_ms, raw) = self.encode(&frame, keep);
        let note = if self.monitor.count > 1 {
            format!("{w}x{h}, monitor {} of {}", self.monitor.index + 1, self.monitor.count)
        } else {
            format!("{w}x{h}")
        };
        Ok(Shot { b64, map: CoordMap::new(m, w, h), thumb, note, bytes, capture_ms, encode_ms, taken_ms: self.now_ms(), raw })
    }

    fn capture_region(&mut self, r: Rect) -> Result<String, String> {
        let m = self.monitor.rect;
        let (mut frame, _) = self.grab(m)?;
        // Zoomed crops get the same password masking as full screenshots.
        if self.cfg.redact_password_fields {
            self.apply_privacy(&mut frame, m, super::uia::focus_privacy(150))?;
        }
        let local = Rect::new(r.x - m.x, r.y - m.y, r.w, r.h);
        let crop = frame.crop(local);
        Ok(self.encode(&crop, false).0)
    }

    fn thumbnail(&mut self) -> Result<Vec<u8>, String> {
        self.gdi.thumbnail(self.monitor.rect)
    }

    fn perform(&mut self, a: &Action, map: &CoordMap, cancel: &CancelToken) -> Result<(), String> {
        // Glide's own HUD is excluded from screenshots, so Claude may aim at
        // something underneath it: let such a click pass through the HUD.
        if let Some((x, y)) = a.target_point().and_then(|(x, y)| map.to_desktop(x, y).ok()) {
            hud_pass_through_at(x, y);
        }
        super::input::perform(a, map, self.cfg.cursor_glide_ms, cancel)
    }

    fn begin_name_lookup(&mut self, x: i32, y: i32) -> Box<dyn FnOnce() -> Option<String> + Send> {
        super::uia::name_at_async(x, y)
    }

    fn glide_to(&mut self, x: i32, y: i32, cancel: &CancelToken) -> Result<(), String> {
        super::input::move_to(x, y, self.cfg.cursor_glide_ms, cancel)
    }

    fn tracks_pointer(&self) -> bool {
        true
    }

    fn cursor_pos(&mut self) -> (i32, i32) {
        super::input::cursor_pos()
    }

    fn element_name_at(&mut self, x: i32, y: i32) -> Option<String> {
        super::uia::name_at(x, y)
    }

    fn foreground_title(&mut self) -> Option<String> {
        super::shell::foreground_title()
    }

    fn app_health(&mut self) -> glide_core::responsive::AppHealth {
        let busy = ui_signals().map(|s| s.busy).unwrap_or(false);
        super::shell::app_health(busy)
    }

    fn windows(&mut self) -> Vec<glide_core::agent::WindowInfo> {
        super::shell::windows_info()
    }

    fn volume(&mut self) -> Option<(f32, bool)> {
        // COM on a short-lived MTA thread, so the caller's apartment does
        // not matter.
        std::thread::spawn(|| unsafe {
            use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
            use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
            use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).ok()?;
            Some((vol.GetMasterVolumeLevelScalar().ok()?, vol.GetMute().ok()?.as_bool()))
        })
        .join()
        .ok()
        .flatten()
    }

    fn controls(&mut self) -> Vec<glide_core::resolve::Item> {
        super::uia::controls()
    }

    fn click_desktop(&mut self, x: i32, y: i32, cancel: &CancelToken) -> Result<(), String> {
        let m = self.monitor.rect;
        let map = CoordMap::new(m, m.w as u32, m.h as u32);
        let a = Action::Click { button: glide_core::actions::Button::Left, count: 1, at: Some(((x - m.x) as f64, (y - m.y) as f64)), mods: vec![] };
        self.perform(&a, &map, cancel)
    }

    fn thumb_map(&mut self) -> Option<CoordMap> {
        let m = self.monitor.rect;
        Some(CoordMap::new(m, m.w as u32, m.h as u32))
    }

    fn bind_focus(&mut self) -> glide_core::agent::FocusBind {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        super::uia::bind_focus(NEXT.fetch_add(1, Ordering::SeqCst))
    }

    fn focus_matches(&mut self, token: u64) -> glide_core::agent::FocusCheck {
        super::uia::check_focus(token)
    }

    fn focus_id(&mut self) -> Option<u64> {
        ui_signals().map(|s| s.focus).filter(|f| *f != 0)
    }

    fn foreground_id(&mut self) -> Option<u64> {
        super::shell::foreground_id()
    }

    fn focus_window(&mut self, id: u64) -> Result<(), String> {
        super::shell::focus_id(id)
    }

    fn capture_gray(&mut self, r: Rect, factor: u32) -> Result<(Vec<u8>, u32, u32), String> {
        let f = self.gdi.capture(r)?;
        Ok(glide_core::tracker::gray_from_bgra(&f.data, f.w, f.h, f.stride, factor))
    }

    fn monitor_rect(&mut self) -> Rect {
        self.monitor = active_monitor();
        self.monitor.rect
    }

    fn open(&mut self, target: &str) -> Result<String, String> {
        super::shell::open(target, &CancelToken::never())
    }

    fn switch_window(&mut self, title: &str) -> Result<String, String> {
        super::shell::switch(title)
    }

    fn open_tracked(&mut self, target: &str, keyword: &str) -> Result<glide_core::agent::OpenHandle, String> {
        super::shell::open_tracked(target, keyword)
    }

    fn switch_tracked(&mut self, title: &str) -> Result<glide_core::agent::OpenHandle, String> {
        super::shell::switch_tracked(title)
    }

    fn undo_open(&mut self, h: &glide_core::agent::OpenHandle) -> Result<String, String> {
        super::shell::undo(h)
    }

    fn list_windows(&mut self) -> Result<String, String> {
        Ok(super::shell::list())
    }

    fn ui_signals(&mut self) -> Option<glide_core::settle::UiSignals> {
        ui_signals()
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

fn canvas_hidden(hide: bool) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG};
    let h = super::ui::HUD_HWND.load(Ordering::SeqCst);
    if h == 0 {
        return;
    }
    unsafe {
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(HWND(h as *mut _), super::ui::WM_APP_CANVAS_HIDE, WPARAM(hide as usize), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut res));
        if hide {
            // Let DWM present the frame without the overlay.
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }
}

/// Readiness hints for UI settling: the wait / app-starting cursor (shown
/// while an app launches or the window under the pointer is busy), a hung
/// foreground window, and which window and control have focus. A few cheap
/// user32 calls, polled with each settle sample.
fn ui_signals() -> Option<glide_core::settle::UiSignals> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorInfo, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsHungAppWindow, LoadCursorW, CURSORINFO, GUITHREADINFO, IDC_APPSTARTING, IDC_WAIT,
    };
    unsafe {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        let busy = if GetCursorInfo(&mut ci).is_ok() {
            // Shared system cursors: LoadCursorW returns the same handle.
            let wait = LoadCursorW(None, IDC_WAIT).map(|h| h.0).unwrap_or(std::ptr::null_mut());
            let starting = LoadCursorW(None, IDC_APPSTARTING).map(|h| h.0).unwrap_or(std::ptr::null_mut());
            !ci.hCursor.0.is_null() && (ci.hCursor.0 == wait || ci.hCursor.0 == starting)
        } else {
            false
        };
        let fg = GetForegroundWindow();
        let hung = !fg.0.is_null() && IsHungAppWindow(fg).as_bool();
        let mut focus = 0u64;
        if !fg.0.is_null() {
            let tid = GetWindowThreadProcessId(fg, None);
            let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            if tid != 0 && GetGUIThreadInfo(tid, &mut gti).is_ok() {
                focus = gti.hwndFocus.0 as u64;
            }
        }
        Some(glide_core::settle::UiSignals { busy, hung, foreground: fg.0 as u64, focus })
    }
}

/// Make the HUD click-through for a moment if a click by Glide is about to
/// land on it. The HUD stays visible; it ignores the mouse for 400 ms after
/// the latest such click, then takes clicks again.
fn hud_pass_through_at(x: i32, y: i32) {
    use std::sync::atomic::AtomicU64;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GetWindowRect, SetWindowLongW, GWL_EXSTYLE, WS_EX_TRANSPARENT};
    static UNTIL: AtomicU64 = AtomicU64::new(0);
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let raw = super::ui::HUD_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hud = HWND(raw as *mut _);
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hud, &mut r).is_err() || x < r.left || x >= r.right || y < r.top || y >= r.bottom {
            return;
        }
        let ex = GetWindowLongW(hud, GWL_EXSTYLE) as u32;
        SetWindowLongW(hud, GWL_EXSTYLE, (ex | WS_EX_TRANSPARENT.0) as i32);
    }
    let epoch = *EPOCH.get_or_init(Instant::now);
    let until = epoch.elapsed().as_millis() as u64 + 400;
    UNTIL.store(until, Ordering::SeqCst);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(420));
        if epoch.elapsed().as_millis() as u64 >= UNTIL.load(Ordering::SeqCst) {
            let hud = HWND(raw as *mut _);
            unsafe {
                let ex = GetWindowLongW(hud, GWL_EXSTYLE) as u32;
                SetWindowLongW(hud, GWL_EXSTYLE, (ex & !WS_EX_TRANSPARENT.0) as i32);
            }
        }
    });
}

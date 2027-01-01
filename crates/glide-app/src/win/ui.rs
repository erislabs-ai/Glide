//! Native windows: the HUD (layered, per-pixel alpha, never activates, kept
//! out of screen capture), the agent cursor overlay, the tray icon and menus.
//! All drawing goes through glide-hud into a DIB + UpdateLayeredWindow; frames
//! are only produced while something animates.

use super::util::{pcw, wide, SendHwnd};
use crate::orchestrator::Ev;
use crate::platform::Ui;
use crossbeam_channel::Sender;
use glide_hud::anim::HudFrame;
use glide_hud::cursor::{cursor_canvas, render_cursor, DOT_X, DOT_Y};
use glide_hud::hud::{canvas_size, reply_top};
use glide_hud::{HitTarget, HudLayout, HudModel, HudRenderer, Role};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tiny_skia::Pixmap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_APP_REDRAW: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_APP_CURSOR: u32 = WM_APP + 2;
pub const WM_APP_TRAY: u32 = WM_APP + 3;
pub const WM_APP_CANVAS: u32 = WM_APP + 5;
pub const WM_APP_OBSERVE: u32 = WM_APP + 6;
pub const WM_APP_CANVAS_HIDE: u32 = WM_APP + 7;
/// The HUD window, for threads that need to message the UI thread.
pub static HUD_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

const TIMER_ANIM: usize = 1;
const TIMER_PTT: usize = 2;
const TIMER_CURSOR_HIDE: usize = 3;

pub const HK_TALK: i32 = 1;
pub const HK_STOP: i32 = 2;
pub const HK_MUTE: i32 = 3;

pub const MENU_TALK: usize = 100;
pub const MENU_TYPE: usize = 101;
pub const MENU_MUTE: usize = 102;
pub const MENU_HISTORY: usize = 103;
pub const MENU_SETTINGS: usize = 104;
pub const MENU_REPORT: usize = 105;
pub const MENU_QUIT: usize = 106;
pub const MENU_STOP: usize = 107;
pub const MENU_CLEAR: usize = 108;
pub const MENU_FORGET: usize = 109;

/// State shared between the orchestrator thread and the UI thread.
#[derive(Default)]
pub struct Shared {
    pub model: HudModel,
    pub cursor: Option<(String, Option<(i32, i32)>)>,
    pub canvas_ops: Vec<glide_core::canvas::CanvasOp>,
    pub frame: Option<Option<glide_core::geometry::Rect>>,
}

/// The orchestrator's handle to the UI (cheap, thread-safe).
pub struct WinUi {
    pub hud: SendHwnd,
    pub shared: Arc<Mutex<Shared>>,
    pub level: Arc<AtomicU32>,
}

impl Ui for WinUi {
    fn update(&self, f: &mut dyn FnMut(&mut HudModel)) {
        if let Ok(mut s) = self.shared.lock() {
            f(&mut s.model);
        }
        unsafe {
            let _ = PostMessageW(Some(self.hud.get()), WM_APP_REDRAW, WPARAM(0), LPARAM(0));
        }
    }
    fn level(&self, l: f32) {
        self.level.store(l.to_bits(), Ordering::Relaxed);
    }
    fn cursor(&self, label: Option<&str>, at: Option<(i32, i32)>) {
        if let Ok(mut s) = self.shared.lock() {
            s.cursor = label.map(|l| (l.to_string(), at));
        }
        unsafe {
            let _ = PostMessageW(Some(self.hud.get()), WM_APP_CURSOR, WPARAM(0), LPARAM(0));
        }
    }
    fn set_history(&self, h: Vec<(Role, String)>) {
        if let Ok(mut s) = self.shared.lock() {
            s.model.history = h;
        }
    }
    fn canvas(&self, op: glide_core::canvas::CanvasOp) {
        if let Ok(mut s) = self.shared.lock() {
            s.canvas_ops.push(op);
        }
        unsafe {
            let _ = PostMessageW(Some(self.hud.get()), WM_APP_CANVAS, WPARAM(0), LPARAM(0));
        }
    }
    fn observing(&self, _purpose: Option<&str>, monitor: Option<glide_core::geometry::Rect>) {
        if let Ok(mut s) = self.shared.lock() {
            s.frame = Some(monitor);
        }
        unsafe {
            let _ = PostMessageW(Some(self.hud.get()), WM_APP_OBSERVE, WPARAM(0), LPARAM(0));
        }
    }
}

pub(crate) struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

impl Surface {
    pub(crate) unsafe fn new(w: u32, h: u32) -> Option<Surface> {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(dc, bmp.into());
        Some(Surface { dc, bmp, old, bits: bits as *mut u8, w, h })
    }

    /// Copy a premultiplied RGBA pixmap in as premultiplied BGRA.
    pub(crate) unsafe fn blit(&mut self, pm: &Pixmap) {
        let dst = std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize);
        for (d, s) in dst.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    pub(crate) unsafe fn present(&self, hwnd: HWND, x: i32, y: i32) {
        self.present_alpha(hwnd, x, y, 255);
    }

    pub(crate) unsafe fn present_alpha(&self, hwnd: HWND, x: i32, y: i32, alpha: u8) {
        let screen = GetDC(None);
        let pt = POINT { x, y };
        let size = SIZE { cx: self.w as i32, cy: self.h as i32 };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&pt), Some(&size), Some(self.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        ReleaseDC(None, screen);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct UiState {
    pub hud: HWND,
    pub cursor_hwnd: HWND,
    pub tx: Sender<Ev>,
    pub shared: Arc<Mutex<Shared>>,
    pub level: Arc<AtomicU32>,
    renderer: HudRenderer,
    pub canvas: super::canvas::CanvasWin,
    pm: Option<Pixmap>,
    surface: Option<Surface>,
    layout: HudLayout,
    model: HudModel,
    hover: Option<HitTarget>,
    press: Option<(HitTarget, POINT, (i32, i32))>,
    dragging: bool,
    /// Top-centre of the HUD (the mark) in desktop pixels.
    pub anchor: (i32, i32),
    start: Instant,
    smooth_level: f32,
    animating: bool,
    anim_interval: u32,
    // agent cursor
    cur_pm: Option<Pixmap>,
    cur_surface: Option<Surface>,
    cur_label: String,
    cur_from: (f32, f32),
    cur_to: (f32, f32),
    cur_pos: (f32, f32),
    cur_t0: Option<Instant>,
    cur_visible: bool,
    pub talk_vk: u16,
    pub on_anchor_moved: Option<Box<dyn Fn(i32, i32)>>,
    pub on_menu: Option<Box<dyn Fn(usize)>>,
}

thread_local! {
    pub static STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

fn scale_for(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

impl UiState {
    pub fn new(hud: HWND, cursor_hwnd: HWND, tx: Sender<Ev>, shared: Arc<Mutex<Shared>>, level: Arc<AtomicU32>, anchor: (i32, i32)) -> Self {
        UiState {
            hud,
            cursor_hwnd,
            tx,
            shared,
            level,
            renderer: HudRenderer::new(),
            canvas: super::canvas::CanvasWin::new(),
            pm: None,
            surface: None,
            layout: HudLayout::default(),
            model: HudModel::default(),
            hover: None,
            press: None,
            dragging: false,
            anchor,
            start: Instant::now(),
            smooth_level: 0.0,
            animating: false,
            anim_interval: 0,
            cur_pm: None,
            cur_surface: None,
            cur_label: String::new(),
            cur_from: (0.0, 0.0),
            cur_to: (0.0, 0.0),
            cur_pos: (0.0, 0.0),
            cur_t0: None,
            cur_visible: false,
            talk_vk: 0x20,
            on_anchor_moved: None,
            on_menu: None,
        }
    }

    fn pull_model(&mut self) {
        if let Ok(s) = self.shared.lock() {
            self.model = s.model.clone();
        }
        self.model.hover = self.hover;
    }

    pub fn paint(&mut self) {
        let t0 = Instant::now();
        let scale = scale_for(self.hud);
        let (w, h) = canvas_size(scale, self.model.show_history && !self.model.history.is_empty());
        if self.pm.as_ref().map(|p| p.width() != w || p.height() != h).unwrap_or(true) {
            self.pm = Pixmap::new(w, h);
            self.surface = unsafe { Surface::new(w, h) };
        }
        let lv = f32::from_bits(self.level.load(Ordering::Relaxed));
        self.smooth_level = self.smooth_level * 0.55 + lv * 0.45;
        self.model.level = self.smooth_level;
        self.model.t = self.start.elapsed().as_secs_f32();
        let (Some(pm), Some(surf)) = (self.pm.as_mut(), self.surface.as_mut()) else {
            return;
        };
        self.layout = self.renderer.render(pm, &self.model, scale);
        let (x, y) = clamp_to_screen(self.anchor, w as i32, h as i32);
        unsafe {
            surf.blit(pm);
            surf.present(self.hud, x, y);
        }
        // The on-screen reply hangs in the slot under the chip (below the
        // user's words while those are shown).
        let caption_on = !self.model.caption.trim().is_empty() && self.model.caption_alpha > 0.01 && self.model.state != glide_hud::HudState::Confirming;
        self.canvas.set_hud(HudFrame { cx: x as f32 + w as f32 / 2.0, top: y as f32 + reply_top(caption_on) * scale, scale });
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let _ = ms;
        let canvas_busy = self.canvas.animating();
        let want_anim = self.model.animating() || self.cur_t0.is_some() || canvas_busy || self.renderer.busy(self.model.t);
        // Pen strokes run at ~60 fps; the HUD alone is fine at 30.
        let interval = if want_anim {
            if canvas_busy {
                16
            } else {
                33
            }
        } else {
            0
        };
        if interval != self.anim_interval {
            self.anim_interval = interval;
            self.animating = want_anim;
            unsafe {
                if interval > 0 {
                    SetTimer(Some(self.hud), TIMER_ANIM, interval, None);
                } else {
                    let _ = KillTimer(Some(self.hud), TIMER_ANIM);
                }
            }
        }
    }

    pub fn update_cursor(&mut self) {
        let target = self.shared.lock().ok().and_then(|s| s.cursor.clone());
        let scale = scale_for(self.hud);
        match target {
            Some((label, Some((x, y)))) => {
                if label != self.cur_label || self.cur_pm.is_none() {
                    let (w, h) = cursor_canvas(scale);
                    let mut pm = Pixmap::new(w, h).unwrap();
                    render_cursor(&mut pm, &self.renderer.fonts, &label, 1.0, scale);
                    let mut surf = unsafe { Surface::new(w, h) };
                    if let Some(s) = surf.as_mut() {
                        unsafe { s.blit(&pm) };
                    }
                    self.cur_pm = Some(pm);
                    self.cur_surface = surf;
                    self.cur_label = label;
                }
                let to = (x as f32 - DOT_X * scale, y as f32 - DOT_Y * scale);
                if !self.cur_visible {
                    self.cur_pos = to;
                    self.cur_from = to;
                } else {
                    self.cur_from = self.cur_pos;
                }
                self.cur_to = to;
                self.cur_t0 = Some(Instant::now());
                self.cur_visible = true;
                unsafe {
                    let _ = KillTimer(Some(self.hud), TIMER_CURSOR_HIDE);
                    let _ = ShowWindow(self.cursor_hwnd, SW_SHOWNOACTIVATE);
                }
                self.step_cursor();
                if self.anim_interval != 16 {
                    self.animating = true;
                    self.anim_interval = 16;
                    unsafe {
                        SetTimer(Some(self.hud), TIMER_ANIM, 16, None);
                    }
                }
            }
            Some((_label, None)) => {}
            None => {
                // Linger briefly so a fast action is still visible.
                unsafe {
                    SetTimer(Some(self.hud), TIMER_CURSOR_HIDE, 700, None);
                }
            }
        }
    }

    fn step_cursor(&mut self) {
        let Some(t0) = self.cur_t0 else { return };
        let k = (t0.elapsed().as_secs_f32() / 0.16).min(1.0);
        let e = 1.0 - (1.0 - k).powi(3);
        self.cur_pos = (self.cur_from.0 + (self.cur_to.0 - self.cur_from.0) * e, self.cur_from.1 + (self.cur_to.1 - self.cur_from.1) * e);
        if let Some(s) = &self.cur_surface {
            unsafe { s.present(self.cursor_hwnd, self.cur_pos.0 as i32, self.cur_pos.1 as i32) };
        }
        if k >= 1.0 {
            self.cur_t0 = None;
        }
    }

    fn hide_cursor(&mut self) {
        self.cur_visible = false;
        self.cur_label.clear();
        unsafe {
            let _ = ShowWindow(self.cursor_hwnd, SW_HIDE);
        }
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        if let Some((_t, p0, a0)) = self.press {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            let (dx, dy) = (p.x - p0.x, p.y - p0.y);
            if self.dragging || dx.abs() + dy.abs() > 4 {
                self.dragging = true;
                self.anchor = (a0.0 + dx, a0.1 + dy);
                self.paint();
            }
            return;
        }
        let hit = self.layout.hit(x as f32, y as f32);
        if hit != self.hover {
            self.hover = hit;
            self.model.hover = hit;
            self.paint();
            if hit.is_some() {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hud, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
        }
    }
}

/// Keep the whole HUD canvas inside the work area of the monitor under its
/// anchor, so the mark and its captions never slide off screen.
pub fn clamp_to_screen(anchor: (i32, i32), w: i32, h: i32) -> (i32, i32) {
    let x = anchor.0 - w / 2;
    let y = anchor.1;
    unsafe {
        let mon = MonitorFromPoint(POINT { x: anchor.0, y: anchor.1 }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (x, y);
        }
        let r = mi.rcWork;
        (x.clamp(r.left, (r.right - w).max(r.left)), y.clamp(r.top, (r.bottom - h).max(r.top)))
    }
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

pub unsafe extern "system" fn hud_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = STATE.with(|cell| {
        let mut guard = match cell.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => return None,
        };
        let st = guard.as_mut()?;
        if st.hud != hwnd {
            return None;
        }
        match msg {
            WM_APP_REDRAW => {
                st.pull_model();
                st.paint();
                Some(LRESULT(0))
            }
            WM_APP_CANVAS => {
                let ops = st.shared.lock().map(|mut s| std::mem::take(&mut s.canvas_ops)).unwrap_or_default();
                for op in ops {
                    st.canvas.apply(op, &st.renderer.fonts);
                }
                if st.canvas.animating() && st.anim_interval != 16 {
                    st.animating = true;
                    st.anim_interval = 16;
                    SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
                }
                Some(LRESULT(0))
            }
            WM_APP_OBSERVE => {
                if let Some(f) = st.shared.lock().ok().and_then(|mut s| s.frame.take()) {
                    st.canvas.set_frame(f);
                }
                Some(LRESULT(0))
            }
            WM_APP_CANVAS_HIDE => {
                st.canvas.hide_for_capture(wp.0 == 1);
                Some(LRESULT(1))
            }
            WM_APP_CURSOR => {
                st.update_cursor();
                Some(LRESULT(0))
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_ANIM => {
                        st.canvas.step(&st.renderer.fonts);
                        st.step_cursor();
                        st.pull_model();
                        st.paint();
                    }
                    TIMER_CURSOR_HIDE => {
                        let _ = KillTimer(Some(hwnd), TIMER_CURSOR_HIDE);
                        let still_none = st.shared.lock().map(|s| s.cursor.is_none()).unwrap_or(true);
                        if still_none {
                            st.hide_cursor();
                        }
                    }
                    TIMER_PTT => {
                        if GetAsyncKeyState(st.talk_vk as i32) as u16 & 0x8000 == 0 {
                            let _ = KillTimer(Some(hwnd), TIMER_PTT);
                            let _ = st.tx.send(Ev::TalkReleased);
                        }
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                st.mouse_move(x, y);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                if st.hover.is_some() {
                    st.hover = None;
                    st.model.hover = None;
                    st.paint();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                if let Some(t) = st.layout.hit(x as f32, y as f32) {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    st.press = Some((t, p, st.anchor));
                    st.dragging = false;
                    SetCapture(hwnd);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                if let Some((t, _, _)) = st.press.take() {
                    if st.dragging {
                        st.dragging = false;
                        // Remember where it actually sits, not an off-screen drag point.
                        let (w, h) = (st.layout.w as i32, st.layout.h as i32);
                        let (x, y) = clamp_to_screen(st.anchor, w, h);
                        st.anchor = (x + w / 2, y);
                        if let Some(cb) = &st.on_anchor_moved {
                            cb(st.anchor.0, st.anchor.1);
                        }
                    } else {
                        let (x, y) = lparam_xy(lp);
                        if st.layout.hit(x as f32, y as f32) == Some(t) {
                            let _ = st.tx.send(Ev::Click(t));
                        }
                    }
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                let muted = st.model.state == glide_hud::HudState::Muted;
                if let Some(cb) = &st.on_menu {
                    let id = show_menu(hwnd, muted);
                    if id != 0 {
                        cb(id);
                    }
                }
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let ev = (lp.0 & 0xFFFF) as u32;
                if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    let muted = st.model.state == glide_hud::HudState::Muted;
                    if let Some(cb) = &st.on_menu {
                        let id = show_menu(hwnd, muted);
                        if id != 0 {
                            cb(id);
                        }
                    }
                } else if ev == WM_LBUTTONUP {
                    let _ = st.tx.send(Ev::Click(HitTarget::Mark));
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                // Hotkeys with Alt or Win: keep the app under them from
                // reacting to the bare modifier when it is released.
                let mods = (lp.0 & 0xFFFF) as u32;
                if mods & (MOD_ALT.0 | MOD_WIN.0) != 0 {
                    super::input::mask_modifier_release();
                }
                match wp.0 as i32 {
                    HK_TALK => {
                        let _ = st.tx.send(Ev::TalkPressed);
                        SetTimer(Some(hwnd), TIMER_PTT, 30, None);
                    }
                    HK_STOP => {
                        let _ = st.tx.send(Ev::Stop);
                    }
                    HK_MUTE => {
                        let _ = st.tx.send(Ev::ToggleMute);
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                st.pm = None;
                st.paint();
                Some(LRESULT(0))
            }
            _ => None,
        }
    });
    if let Some(r) = handled {
        return r;
    }
    match msg {
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe extern "system" fn cursor_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn show_menu(hwnd: HWND, muted: bool) -> usize {
    let Ok(m) = CreatePopupMenu() else { return 0 };
    let item = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
        let w = wide(text);
        let _ = AppendMenuW(m, flags, id, pcw(&w));
    };
    item(MENU_TALK, "Talk\tAlt+C", MF_STRING);
    item(MENU_TYPE, "Type a request\u{2026}", MF_STRING);
    item(MENU_STOP, "Stop\tCtrl+Alt+Esc", MF_STRING);
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
    item(MENU_MUTE, "Mute microphone\tCtrl+Alt+M", if muted { MF_STRING | MF_CHECKED } else { MF_STRING });
    item(MENU_HISTORY, "Conversation history", MF_STRING);
    item(MENU_CLEAR, "Clear screen drawings", MF_STRING);
    item(MENU_FORGET, "Forget what Glide learned", MF_STRING);
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
    item(MENU_SETTINGS, "Settings\u{2026}", MF_STRING);
    item(MENU_REPORT, "Performance report", MF_STRING);
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
    item(MENU_QUIT, "Quit Glide", MF_STRING);
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    // The menu needs the foreground to close when clicking elsewhere; give it
    // back to the user's window afterwards so their keyboard focus is intact.
    let prev = GetForegroundWindow();
    let _ = SetForegroundWindow(hwnd);
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(m);
    if !prev.0.is_null() && prev != hwnd {
        let _ = SetForegroundWindow(prev);
    }
    id.0 as usize
}

pub unsafe fn register_classes() -> HINSTANCE {
    let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
    let classes: [(&str, WNDPROC); 2] = [("GlideHud", Some(hud_proc)), ("GlideCursor", Some(cursor_proc))];
    for (name, proc_) in classes {
        let n = wide(name);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc_,
            hInstance: hinst,
            lpszClassName: pcw(&n),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        std::mem::forget(n);
    }
    hinst
}

pub unsafe fn create_overlay(class: &str, title: &str, click_through: bool) -> HWND {
    let c = wide(class);
    let t = wide(title);
    let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if click_through {
        ex |= WS_EX_TRANSPARENT;
    }
    let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
    let hwnd = CreateWindowExW(ex, pcw(&c), pcw(&t), WS_POPUP, 0, 0, 10, 10, None, None, Some(hinst), None).unwrap_or_default();
    // Keep Glide's own overlay out of screenshots sent to the model
    // (Windows 10 2004+; silently unsupported on older versions).
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    hwnd
}

/// Build an HICON from a premultiplied RGBA pixmap.
pub unsafe fn icon_from_pixmap(pm: &Pixmap) -> HICON {
    let (w, h) = (pm.width() as i32, pm.height() as i32);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    let screen = GetDC(None);
    let mut bits = std::ptr::null_mut();
    let Ok(color) = CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        ReleaseDC(None, screen);
        return HICON::default();
    };
    ReleaseDC(None, screen);
    let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
    for (d, s) in dst.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
        d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
    }
    let mask = CreateBitmap(w, h, 1, 1, None);
    let ii = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&ii).unwrap_or_default();
    let _ = DeleteObject(mask.into());
    let _ = DeleteObject(color.into());
    icon
}

pub fn mark_icon(size: u32) -> Pixmap {
    let mut pm = Pixmap::new(size, size).unwrap();
    let s = size as f32;
    glide_hud::hud::draw_mark(&mut pm, s / 2.0, s / 2.0, s * 0.92, 0.0, 0.0, 1.0, tiny_skia::Transform::identity());
    pm
}

pub unsafe fn add_tray(hwnd: HWND) {
    let icon = icon_from_pixmap(&mark_icon(32));
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip = wide("Glide by Yune");
    for (i, c) in tip.iter().take(127).enumerate() {
        nid.szTip[i] = *c;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

pub unsafe fn remove_tray(hwnd: HWND) {
    let nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

/// Parse "ctrl+alt+space" into RegisterHotKey modifiers + VK.
pub fn parse_hotkey(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let c = glide_core::keys::parse_combo(s).ok()?;
    let mut m = MOD_NOREPEAT;
    for vk in &c.mods {
        m |= match *vk {
            0x11 => MOD_CONTROL,
            0x12 => MOD_ALT,
            0x10 => MOD_SHIFT,
            0x5B => MOD_WIN,
            _ => HOT_KEY_MODIFIERS(0),
        };
    }
    match c.key? {
        glide_core::keys::KeyCode::Vk(vk) => Some((m, vk as u32)),
        _ => None,
    }
}

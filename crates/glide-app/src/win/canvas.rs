//! The screen canvas overlay on Windows. Every element is its own small
//! layered window: transparent to clicks, topmost, never activated, excluded
//! from screen capture so Glide's own drawings never reach Claude. Drawing
//! cost scales with the element, multi-monitor and per-monitor DPI work
//! because positions are physical desktop pixels. Motion (the pen writing
//! text on, strokes drawing, fades, glides) comes from `glide_hud::anim`.

use super::ui::Surface;
use super::util::{pcw, wide};
use glide_core::canvas::{Anchor, CanvasOp};
use glide_core::geometry::Rect;
use glide_hud::anim::{Animator, HudFrame};
use glide_hud::text::Fonts;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tiny_skia::{Color, Paint, Pixmap, Transform};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

/// True when Windows cannot exclude overlay windows from capture (before
/// Windows 10 2004) and canvas windows exist: capture must hide them briefly.
pub static NEEDS_HIDE_FOR_CAPTURE: AtomicBool = AtomicBool::new(false);

/// One element's layered window.
struct Win {
    hwnd: HWND,
    surface: Option<Surface>,
    /// Window the element follows, and that window's rect when it was placed.
    follow: Option<(HWND, RECT)>,
    shift: (i32, i32),
    /// Last presented position and opacity (re-presented when a followed
    /// window moves).
    at: (i32, i32),
    alpha: u8,
    hidden: bool,
}

pub struct CanvasWin {
    anim: Animator,
    wins: HashMap<String, Win>,
    hook: Option<HWINEVENTHOOK>,
    frame: Vec<(HWND, Surface, i32, i32)>,
    excluded_ok: bool,
    capture_hidden: bool,
    epoch: Instant,
}

unsafe extern "system" fn canvas_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe fn register_class() {
    let n = wide("GlideCanvas");
    let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
    let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(canvas_proc), hInstance: hinst, lpszClassName: pcw(&n), ..Default::default() };
    RegisterClassExW(&wc);
}

unsafe fn overlay_window() -> (HWND, bool) {
    let c = wide("GlideCanvas");
    let t = wide("Glide canvas");
    let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
    let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let hwnd = CreateWindowExW(ex, pcw(&c), pcw(&t), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None).unwrap_or_default();
    let excluded = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
    (hwnd, excluded)
}

fn window_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r).ok().map(|_| r) }
}

unsafe extern "system" fn on_location(_h: HWINEVENTHOOK, _ev: u32, hwnd: HWND, id_object: i32, _child: i32, _thread: u32, _time: u32) {
    if id_object != 0 {
        return; // OBJID_WINDOW only
    }
    super::ui::STATE.with(|cell| {
        if let Ok(mut g) = cell.try_borrow_mut() {
            if let Some(st) = g.as_mut() {
                st.canvas.window_moved(hwnd);
            }
        }
    });
}

impl CanvasWin {
    pub fn new() -> Self {
        CanvasWin { anim: Animator::new(), wins: HashMap::new(), hook: None, frame: vec![], excluded_ok: true, capture_hidden: false, epoch: Instant::now() }
    }

    fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    /// Something is still being written, drawn, moved or faded.
    pub fn animating(&self) -> bool {
        self.anim.busy(self.now())
    }

    /// Where the HUD's reply slot is (desktop px) and its DPI scale.
    pub fn set_hud(&mut self, f: HudFrame) {
        let now = self.now();
        self.anim.set_hud_at(f, now);
    }

    fn update_hook(&mut self) {
        let need = self.wins.values().any(|w| w.follow.is_some());
        unsafe {
            match (need, self.hook) {
                (true, None) => {
                    let h = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_location), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
                    if !h.is_invalid() {
                        self.hook = Some(h);
                    }
                }
                (false, Some(h)) => {
                    let _ = UnhookWinEvent(h);
                    self.hook = None;
                }
                _ => {}
            }
        }
        NEEDS_HIDE_FOR_CAPTURE.store(!self.excluded_ok && !self.wins.is_empty(), Ordering::SeqCst);
    }

    pub fn apply(&mut self, op: CanvasOp, fonts: &Fonts) {
        if let CanvasOp::Upsert(e) = &op {
            let follow = match &e.anchor {
                Anchor::Window { title } => super::shell::find_window(title).and_then(|hw| window_rect(hw).map(|wr| (hw, wr))),
                _ => None,
            };
            if let Some(w) = self.wins.get_mut(&e.id) {
                w.follow = follow;
                w.shift = (0, 0);
            } else {
                unsafe {
                    let (hwnd, excluded) = overlay_window();
                    self.excluded_ok &= excluded;
                    self.wins.insert(e.id.clone(), Win { hwnd, surface: None, follow, shift: (0, 0), at: (0, 0), alpha: 0, hidden: false });
                }
            }
        }
        let now = self.now();
        self.anim.apply(op, now, fonts, &mut |r| super::capture::luma_under(r));
        self.step(fonts);
        self.update_hook();
    }

    /// Advance animations and present what changed; called from the HUD
    /// animation timer.
    pub fn step(&mut self, fonts: &Fonts) {
        let now = self.now();
        for o in self.anim.frames(now, fonts) {
            if o.gone {
                if let Some(w) = self.wins.remove(&o.id) {
                    unsafe {
                        let _ = DestroyWindow(w.hwnd);
                    }
                }
                continue;
            }
            let Some(w) = self.wins.get_mut(&o.id) else {
                continue;
            };
            unsafe {
                if let Some(pm) = &o.pm {
                    if w.surface.as_ref().map(|s| s.w != pm.width() || s.h != pm.height()).unwrap_or(true) {
                        w.surface = Surface::new(pm.width(), pm.height());
                    }
                    if let Some(s) = w.surface.as_mut() {
                        s.blit(pm);
                    }
                }
                let first = w.alpha == 0 && w.at == (0, 0);
                w.at = (o.x, o.y);
                w.alpha = (o.alpha * 255.0).round() as u8;
                if let Some(s) = &w.surface {
                    if !w.hidden {
                        s.present_alpha(w.hwnd, o.x + w.shift.0, o.y + w.shift.1, w.alpha);
                    }
                }
                if first && !w.hidden && !self.capture_hidden {
                    let _ = ShowWindow(w.hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
        // Windows whose element vanished without a fade (cleared at once).
        let live = self.anim.ids();
        let stale: Vec<String> = self.wins.keys().filter(|k| !live.contains(k)).cloned().collect();
        for k in stale {
            if let Some(w) = self.wins.remove(&k) {
                unsafe {
                    let _ = DestroyWindow(w.hwnd);
                }
            }
        }
        NEEDS_HIDE_FOR_CAPTURE.store(!self.excluded_ok && !self.wins.is_empty(), Ordering::SeqCst);
    }

    /// A followed window moved or resized (WinEvent hook).
    pub fn window_moved(&mut self, hwnd: HWND) {
        for w in self.wins.values_mut() {
            let Some((fw, r0)) = w.follow else { continue };
            if fw != hwnd {
                continue;
            }
            unsafe {
                let minimized = IsIconic(fw).as_bool() || !IsWindowVisible(fw).as_bool();
                if minimized != w.hidden {
                    w.hidden = minimized;
                    let _ = ShowWindow(w.hwnd, if minimized { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                if let Some(wr) = window_rect(fw) {
                    w.shift = (wr.left - r0.left, wr.top - r0.top);
                    if let (false, Some(s)) = (minimized, &w.surface) {
                        s.present_alpha(w.hwnd, w.at.0 + w.shift.0, w.at.1 + w.shift.1, w.alpha);
                    }
                }
            }
        }
    }

    /// Only used where Windows cannot exclude windows from capture.
    pub fn hide_for_capture(&mut self, hide: bool) {
        if hide == self.capture_hidden {
            return;
        }
        self.capture_hidden = hide;
        for w in self.wins.values() {
            if !w.hidden && w.surface.is_some() {
                unsafe {
                    let _ = ShowWindow(w.hwnd, if hide { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
            }
        }
    }

    /// Observation indicator: a soft frame around the observed monitor
    /// (four thin click-through strips, rendered once).
    pub fn set_frame(&mut self, monitor: Option<Rect>) {
        for (h, _, _, _) in self.frame.drain(..) {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        let Some(m) = monitor else { return };
        let t = 6;
        let strips = [(m.x, m.y, m.w, t, 0), (m.x, m.bottom() - t, m.w, t, 1), (m.x, m.y, t, m.h, 2), (m.right() - t, m.y, t, m.h, 3)];
        for (x, y, w, h, side) in strips {
            let Some(mut pm) = Pixmap::new(w.max(1) as u32, h.max(1) as u32) else {
                continue;
            };
            // Bright 2 px line at the screen edge fading inward, with a dark
            // hairline so it reads on light and dark backgrounds.
            for i in 0..t {
                let (a, c) = match i {
                    0 => (150u8, 20u8),
                    1 | 2 => (235, 255),
                    _ => ((120 - (i - 3) * 40).max(20) as u8, 255),
                };
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(c, c, c, a));
                let r = match side {
                    0 => tiny_skia::Rect::from_xywh(0.0, i as f32, w as f32, 1.0),
                    1 => tiny_skia::Rect::from_xywh(0.0, (t - 1 - i) as f32, w as f32, 1.0),
                    2 => tiny_skia::Rect::from_xywh(i as f32, 0.0, 1.0, h as f32),
                    _ => tiny_skia::Rect::from_xywh((t - 1 - i) as f32, 0.0, 1.0, h as f32),
                };
                if let Some(r) = r {
                    pm.fill_rect(r, &p, Transform::identity(), None);
                }
            }
            unsafe {
                let (hwnd, _) = overlay_window();
                if let Some(mut s) = Surface::new(pm.width(), pm.height()) {
                    s.blit(&pm);
                    s.present(hwnd, x, y);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    self.frame.push((hwnd, s, x, y));
                }
            }
        }
    }
}

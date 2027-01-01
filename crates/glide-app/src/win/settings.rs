//! Settings and "Type a request" windows (standard Win32 controls).

use super::util::{from_wide, pcw, wide};
use glide_core::config::{Config, PermissionMode, ReplyStyle, TtsProvider, VoiceMode};
use std::cell::RefCell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

const ID_OK: usize = 1;
const ID_CANCEL: usize = 2;

pub struct SettingsResult {
    pub cfg: Config,
    pub anthropic: Option<String>,
    pub deepgram: Option<String>,
}

struct Ctl {
    anthropic: HWND,
    deepgram: HWND,
    model: HWND,
    effort: HWND,
    mode: HWND,
    mic: HWND,
    reply: HWND,
    perm: HWND,
    tts: HWND,
    voice: HWND,
    checks: [HWND; 10],
}

struct SettingsState {
    hwnd: HWND,
    ctl: Ctl,
    /// Names behind the items of the microphone list.
    mics: Vec<String>,
    cfg: Config,
    on_save: Box<dyn Fn(SettingsResult)>,
}

struct InputState {
    hwnd: HWND,
    edit: HWND,
    prev: HWND,
}

thread_local! {
    static PENDING_TYPED: RefCell<Option<String>> = const { RefCell::new(None) };
    static ON_TYPED: RefCell<Option<Box<dyn Fn(String)>>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
    static INPUT: RefCell<Option<InputState>> = const { RefCell::new(None) };
}

/// Windows that need IsDialogMessage (Tab/Enter handling) in the message loop.
pub fn dialog_windows() -> Vec<HWND> {
    let mut v = vec![];
    SETTINGS.with(|s| {
        if let Some(s) = s.borrow().as_ref() {
            v.push(s.hwnd)
        }
    });
    INPUT.with(|s| {
        if let Some(s) = s.borrow().as_ref() {
            v.push(s.hwnd)
        }
    });
    v
}

unsafe fn font(hwnd: HWND) -> HFONT {
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let face = wide("Segoe UI");
    CreateFontW(-(15 * dpi / 96), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, pcw(&face))
}

unsafe fn child(parent: HWND, class: &str, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize, f: HFONT) -> HWND {
    let c = wide(class);
    let t = wide(text);
    let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
    let ex = if class == "EDIT" { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) };
    let h = CreateWindowExW(ex, pcw(&c), pcw(&t), WS_CHILD | WS_VISIBLE | style, x, y, w, h, Some(parent), Some(HMENU(id as *mut _)), Some(hinst), None).unwrap_or_default();
    SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
    h
}

unsafe fn text_of(h: HWND) -> String {
    let mut buf = vec![0u16; 512];
    let n = GetWindowTextW(h, &mut buf);
    from_wide(&buf[..n.max(0) as usize])
}

unsafe fn combo(parent: HWND, items: &[&str], sel: usize, x: i32, y: i32, w: i32, s: i32, f: HFONT) -> HWND {
    let h = child(parent, "COMBOBOX", "", WINDOW_STYLE((CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0 | WS_VSCROLL.0), x, y, w, 200 * s / 96, 0, f);
    for it in items {
        let w = wide(it);
        SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(w.as_ptr() as isize)));
    }
    SendMessageW(h, CB_SETCURSEL, Some(WPARAM(sel)), None);
    h
}

unsafe fn sel(h: HWND) -> usize {
    SendMessageW(h, CB_GETCURSEL, None, None).0.max(0) as usize
}

unsafe fn checked(h: HWND) -> bool {
    SendMessageW(h, BM_GETCHECK, None, None).0 == 1
}

fn register(class: &str, proc_: WNDPROC) {
    unsafe {
        let n = wide(class);
        let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc_,
            hInstance: hinst,
            lpszClassName: pcw(&n),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn mask(key: &Option<String>) -> String {
    match key {
        Some(k) if k.len() > 4 => format!("Saved, ends in {}. Leave blank to keep it.", &k[k.len() - 4..]),
        Some(_) => "Saved. Leave blank to keep it.".into(),
        None => "Not set.".into(),
    }
}

pub fn open_settings(cfg: &Config, anthropic: &Option<String>, deepgram: &Option<String>, on_save: Box<dyn Fn(SettingsResult)>) {
    if let Some(h) = SETTINGS.with(|s| s.borrow().as_ref().map(|s| s.hwnd)) {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    register("GlideSettings", Some(settings_proc));
    unsafe {
        let c = wide("GlideSettings");
        let t = wide("Glide by Yune \u{2014} Settings");
        let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let hwnd =
            CreateWindowExW(WS_EX_CONTROLPARENT, pcw(&c), pcw(&t), WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(hinst), None)
                .unwrap_or_default();
        let s = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * s / 96;
        let f = font(hwnd);
        let (lx, fx, fw, row) = (px(20), px(200), px(300), px(31));
        let mut y = px(14);
        // The whole window has to fit a 1366x768 screen, Save button included.
        let label = |text: &str, y: i32| {
            child(hwnd, "STATIC", text, WINDOW_STYLE(0), lx, y + px(4), px(175), px(22), 0, f);
        };
        let hint = |text: &str, y: i32| {
            child(hwnd, "STATIC", text, WINDOW_STYLE(0), fx, y, fw, px(20), 0, f);
        };
        label("Anthropic API key", y);
        let anth = child(hwnd, "EDIT", "", WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32 | WS_TABSTOP.0), fx, y, fw, px(26), 10, f);
        y += px(28);
        hint(&mask(anthropic), y);
        y += px(26);
        label("Deepgram API key", y);
        let dg = child(hwnd, "EDIT", "", WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32 | WS_TABSTOP.0), fx, y, fw, px(26), 11, f);
        y += px(28);
        hint(&mask(deepgram), y);
        y += px(26);
        label("Model", y);
        let model = child(hwnd, "EDIT", &cfg.model, WINDOW_STYLE(ES_AUTOHSCROLL as u32 | WS_TABSTOP.0), fx, y, fw, px(26), 12, f);
        y += row;
        label("Response effort", y);
        let effort_items = ["low", "medium", "high"];
        let effort = combo(hwnd, &effort_items, effort_items.iter().position(|e| *e == cfg.effort).unwrap_or(0), fx, y, fw, s, f);
        y += row;
        label("Listening", y);
        let modes = ["Conversation (hotkey, then follow-ups)", "Push to talk (hold the hotkey)", "Say \u{201C}Glide\u{201D} to talk (mic stays on)", "Always listening (every word)"];
        let mode_sel = match cfg.voice_mode {
            VoiceMode::Conversation => 0,
            VoiceMode::PushToTalk => 1,
            VoiceMode::AlwaysOn if !cfg.wake_word.trim().is_empty() => 2,
            VoiceMode::AlwaysOn => 3,
        };
        let mode = combo(hwnd, &modes, mode_sel, fx, y, fw, s, f);
        y += row;
        label("Microphone", y);
        let known = super::audio::inputs();
        let auto = crate::mic_select::choose(&known, "").map(|i| format!("Automatic: {}", i.name)).unwrap_or_else(|| "Automatic".into());
        let (mut mics, mut mic_items) = (vec![String::new()], vec![auto]);
        for i in &known {
            mics.push(i.name.clone());
            mic_items.push(i.name.clone());
        }
        let wanted = cfg.microphone.trim();
        let mic_sel = match mics.iter().position(|m| m.trim().eq_ignore_ascii_case(wanted)) {
            Some(i) => i,
            None => {
                // Unplugged right now: keep the choice.
                mics.push(wanted.to_string());
                mic_items.push(format!("{wanted} (not connected)"));
                mics.len() - 1
            }
        };
        let mic = combo(hwnd, &mic_items.iter().map(String::as_str).collect::<Vec<_>>(), mic_sel, fx, y, fw, s, f);
        SendMessageW(mic, CB_SETDROPPEDWIDTH, Some(WPARAM(px(420) as usize)), None);
        y += row;
        label("Replies", y);
        let reply_items = ["Written on screen", "Spoken", "Written and spoken"];
        let reply = combo(
            hwnd,
            &reply_items,
            match cfg.reply_style {
                ReplyStyle::OnScreen => 0,
                ReplyStyle::Voice => 1,
                ReplyStyle::Both => 2,
            },
            fx,
            y,
            fw,
            s,
            f,
        );
        y += row;
        label("Ask for permission", y);
        let perm_items = ["Always, before anything risky", "Once for each kind of action", "Never ask (full access)"];
        let perm = combo(hwnd, &perm_items, match cfg.permission_mode { PermissionMode::AlwaysAsk => 0, PermissionMode::AskOnce => 1, PermissionMode::FullAccess => 2 }, fx, y, fw, s, f);
        y += row;
        label("Voice", y);
        let tts_items = ["Deepgram Aura", "Windows voices (offline)", "Off"];
        let tts = combo(
            hwnd,
            &tts_items,
            match cfg.tts {
                TtsProvider::Deepgram => 0,
                TtsProvider::Windows => 1,
                TtsProvider::Off => 2,
            },
            fx,
            y,
            fw,
            s,
            f,
        );
        y += row;
        label("Deepgram voice", y);
        let voice = child(hwnd, "EDIT", &cfg.tts_voice, WINDOW_STYLE(ES_AUTOHSCROLL as u32 | WS_TABSTOP.0), fx, y, fw, px(26), 13, f);
        y += row + px(6);
        let opts = [
            ("Show my words while I talk", cfg.show_transcript),
            ("Show Glide's cursor while it works", cfg.show_agent_cursor),
            ("Hide password fields in screenshots", cfg.redact_password_fields),
            ("Use DXGI desktop duplication when available", cfg.use_desktop_duplication),
            ("Keep a local performance log", cfg.log_metrics),
            ("Experimental: send only changed screen areas", cfg.screenshot_delta != glide_core::delta::DeltaMode::Off),
            ("Experimental: start simple commands while I'm still talking", cfg.incremental_intents),
            ("Run simple commands instantly (open apps, YouTube, Google)", cfg.instant_commands),
            ("Fast speech recognition (Deepgram Flux, always connected)", cfg.stt_engine != glide_core::config::SttEngine::Nova),
            ("Always recognise speech on this PC (English only)", cfg.stt_engine == glide_core::config::SttEngine::Local),
        ];
        let mut checks = [HWND::default(); 10];
        for (i, (t, on)) in opts.iter().enumerate() {
            checks[i] = child(hwnd, "BUTTON", t, WINDOW_STYLE(BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0), lx, y, px(480), px(24), 20 + i, f);
            if *on {
                SendMessageW(checks[i], BM_SETCHECK, Some(WPARAM(1)), None);
            }
            y += px(23);
        }
        y += px(6);
        let keys_note = format!(
            "Keys are stored in Windows Credential Manager. Hotkeys: {} talk, {} stop, {} mute.",
            glide_core::keys::pretty(&cfg.hotkey_talk),
            glide_core::keys::pretty(&cfg.hotkey_stop),
            glide_core::keys::pretty(&cfg.hotkey_mute)
        );
        child(hwnd, "STATIC", &keys_note, WINDOW_STYLE(0), lx, y, px(265), px(58), 0, f);
        y += px(14);
        child(hwnd, "BUTTON", "Save", WINDOW_STYLE(BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0), fx + fw - px(200), y, px(96), px(30), ID_OK, f);
        child(hwnd, "BUTTON", "Cancel", WINDOW_STYLE(BS_PUSHBUTTON as u32 | WS_TABSTOP.0), fx + fw - px(96), y, px(96), px(30), ID_CANCEL, f);
        y += px(50);
        let mut rc = RECT { left: 0, top: 0, right: fx + fw + px(20), bottom: y };
        let _ = AdjustWindowRectEx(&mut rc, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, false, WS_EX_CONTROLPARENT);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        // Windows cascades new windows down the screen: keep Save on it.
        let mut at = RECT::default();
        let _ = GetWindowRect(hwnd, &mut at);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            at.left = at.left.min(mi.rcWork.right - w).max(mi.rcWork.left);
            at.top = at.top.min(mi.rcWork.bottom - h).max(mi.rcWork.top);
        }
        let _ = SetWindowPos(hwnd, None, at.left, at.top, w, h, SWP_NOZORDER);
        SETTINGS.with(|st| {
            *st.borrow_mut() = Some(SettingsState { hwnd, ctl: Ctl { anthropic: anth, deepgram: dg, model, effort, mode, mic, reply, perm, tts, voice, checks }, mics, cfg: cfg.clone(), on_save });
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(anth));
    }
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wp.0 & 0xFFFF;
            if id == ID_OK {
                let res = SETTINGS.with(|s| {
                    let s = s.borrow();
                    let st = s.as_ref()?;
                    let c = &st.ctl;
                    let mut cfg = st.cfg.clone();
                    let m = text_of(c.model);
                    if !m.trim().is_empty() {
                        cfg.model = m.trim().to_string();
                    }
                    cfg.effort = ["low", "medium", "high"][sel(c.effort).min(2)].to_string();
                    let m = sel(c.mode).min(3);
                    cfg.voice_mode = [VoiceMode::Conversation, VoiceMode::PushToTalk, VoiceMode::AlwaysOn, VoiceMode::AlwaysOn][m];
                    match m {
                        3 => cfg.wake_word.clear(),
                        _ if cfg.wake_word.trim().is_empty() => cfg.wake_word = "glide".into(),
                        _ => {}
                    }
                    cfg.microphone = st.mics.get(sel(c.mic)).cloned().unwrap_or_default();
                    cfg.reply_style = [ReplyStyle::OnScreen, ReplyStyle::Voice, ReplyStyle::Both][sel(c.reply).min(2)];
                    cfg.tts = [TtsProvider::Deepgram, TtsProvider::Windows, TtsProvider::Off][sel(c.tts).min(2)];
                    let v = text_of(c.voice);
                    if !v.trim().is_empty() {
                        cfg.tts_voice = v.trim().to_string();
                    }
                    cfg.show_transcript = checked(c.checks[0]);
                    cfg.permission_mode = [PermissionMode::AlwaysAsk, PermissionMode::AskOnce, PermissionMode::FullAccess][sel(c.perm).min(2)];
                    cfg.confirm_risky_actions = cfg.permission_mode != PermissionMode::FullAccess;
                    cfg.show_agent_cursor = checked(c.checks[1]);
                    cfg.redact_password_fields = checked(c.checks[2]);
                    cfg.use_desktop_duplication = checked(c.checks[3]);
                    cfg.log_metrics = checked(c.checks[4]);
                    cfg.screenshot_delta = match (checked(c.checks[5]), cfg.screenshot_delta) {
                        (false, _) => glide_core::delta::DeltaMode::Off,
                        (true, glide_core::delta::DeltaMode::Off) => glide_core::delta::DeltaMode::Masked,
                        (true, m) => m, // keep "crop" if set in config.json
                    };
                    cfg.incremental_intents = checked(c.checks[6]);
                    cfg.instant_commands = checked(c.checks[7]);
                    cfg.stt_engine = if checked(c.checks[9]) { glide_core::config::SttEngine::Local } else if checked(c.checks[8]) { glide_core::config::SttEngine::Flux } else { glide_core::config::SttEngine::Nova };
                    let a = text_of(c.anthropic).trim().to_string();
                    let d = text_of(c.deepgram).trim().to_string();
                    Some(SettingsResult { cfg, anthropic: (!a.is_empty()).then_some(a), deepgram: (!d.is_empty()).then_some(d) })
                });
                if let Some(r) = res {
                    SETTINGS.with(|s| {
                        if let Some(st) = s.borrow().as_ref() {
                            (st.on_save)(r);
                        }
                    });
                }
                let _ = DestroyWindow(hwnd);
            } else if id == ID_CANCEL {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            SETTINGS.with(|s| *s.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Deliver a typed request after its window has closed (called from the
/// message loop).
pub fn flush_typed() {
    if let Some(t) = PENDING_TYPED.with(|p| p.borrow_mut().take()) {
        ON_TYPED.with(|f| {
            if let Some(f) = f.borrow().as_ref() {
                f(t);
            }
        });
    }
}

pub fn open_input(on_send: Box<dyn Fn(String)>) {
    ON_TYPED.with(|f| *f.borrow_mut() = Some(on_send));
    if let Some(h) = INPUT.with(|s| s.borrow().as_ref().map(|s| s.hwnd)) {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    register("GlideInput", Some(input_proc));
    unsafe {
        let c = wide("GlideInput");
        let t = wide("Ask Glide");
        let hinst: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let prev = GetForegroundWindow();
        let hwnd =
            CreateWindowExW(WS_EX_CONTROLPARENT | WS_EX_TOPMOST, pcw(&c), pcw(&t), WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(hinst), None)
                .unwrap_or_default();
        let s = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * s / 96;
        let f = font(hwnd);
        let edit = child(hwnd, "EDIT", "", WINDOW_STYLE(ES_AUTOHSCROLL as u32 | WS_TABSTOP.0), px(16), px(16), px(400), px(28), 10, f);
        child(hwnd, "BUTTON", "Send", WINDOW_STYLE(BS_DEFPUSHBUTTON as u32 | WS_TABSTOP.0), px(424), px(15), px(80), px(30), ID_OK, f);
        let mut rc = RECT { left: 0, top: 0, right: px(520), bottom: px(60) };
        let _ = AdjustWindowRectEx(&mut rc, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, false, WS_EX_CONTROLPARENT);
        let _ = SetWindowPos(hwnd, None, 0, 0, rc.right - rc.left, rc.bottom - rc.top, SWP_NOMOVE | SWP_NOZORDER);
        INPUT.with(|st| *st.borrow_mut() = Some(InputState { hwnd, edit, prev }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
    }
}

unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if (wp.0 & 0xFFFF) == ID_OK => {
            let (text, prev) = INPUT.with(|s| s.borrow().as_ref().map(|st| (text_of(st.edit), st.prev)).unwrap_or_default());
            // Close and hand focus back first, so the request runs against
            // the window the user was working in, not this box.
            let _ = DestroyWindow(hwnd);
            if !prev.0.is_null() {
                let _ = SetForegroundWindow(prev);
            }
            if !text.trim().is_empty() {
                // Delivered by flush_typed() from the message loop.
                PENDING_TYPED.with(|p| *p.borrow_mut() = Some(text));
            }
            LRESULT(0)
        }
        WM_COMMAND if (wp.0 & 0xFFFF) == ID_CANCEL => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            INPUT.with(|s| *s.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens the real window: `cargo test -p glide-app settings_window --
    /// --ignored --nocapture`.
    #[test]
    #[ignore]
    fn settings_window_fits_the_screen_and_keeps_the_microphone() {
        use std::rc::Rc;
        for name in ["", "Microphone (not here)"] {
            let saved = Rc::new(RefCell::new(None));
            let s2 = saved.clone();
            let cfg = Config { microphone: name.into(), ..Default::default() };
            open_settings(&cfg, &None, &None, Box::new(move |r| *s2.borrow_mut() = Some(r.cfg.microphone)));
            unsafe {
                let hwnd = SETTINGS.with(|s| s.borrow().as_ref().unwrap().hwnd);
                let (mut w, mut ok) = (RECT::default(), RECT::default());
                GetWindowRect(hwnd, &mut w).unwrap();
                GetWindowRect(GetDlgItem(Some(hwnd), ID_OK as i32).unwrap(), &mut ok).unwrap();
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                println!("window {w:?}\nsave {ok:?}\nwork area {:?}", mi.rcWork);
                let mic = SETTINGS.with(|s| s.borrow().as_ref().unwrap().ctl.mic);
                println!("microphone: {}", text_of(mic));
                let t = std::time::Instant::now();
                let mut msg = MSG::default();
                while t.elapsed().as_millis() < 3000 {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(w.top >= mi.rcWork.top && w.bottom <= mi.rcWork.bottom, "off the screen");
                assert!(ok.bottom < w.bottom);
                SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(ID_OK)), None);
            }
            assert_eq!(saved.borrow().as_deref(), Some(name));
        }
    }
}

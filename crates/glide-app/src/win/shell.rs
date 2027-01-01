//! Launching apps/URLs and switching windows without visual navigation.

use super::util::{from_wide, pcw, wide};
use glide_core::cancel::CancelToken;
use glide_core::keys::parse_combo;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

fn alias(t: &str) -> Option<&'static str> {
    Some(match t.trim().to_lowercase().as_str() {
        "edge" | "microsoft edge" => "msedge",
        "chrome" | "google chrome" => "chrome",
        "firefox" | "mozilla firefox" => "firefox",
        "word" | "microsoft word" => "winword",
        "excel" | "microsoft excel" => "excel",
        "powerpoint" => "powerpnt",
        "outlook" => "outlook",
        "file explorer" | "explorer" | "files" | "my computer" | "this pc" => "explorer",
        "settings" | "windows settings" => "ms-settings:",
        "calculator" => "calc",
        "paint" => "mspaint",
        "notepad" => "notepad",
        "command prompt" | "cmd" | "terminal" => "cmd",
        "powershell" => "powershell",
        "task manager" => "taskmgr",
        "control panel" => "control",
        "store" | "microsoft store" => "ms-windows-store:",
        "camera" => "microsoft.windows.camera:",
        "snipping tool" => "snippingtool",
        "wordpad" => "write",
        _ => return None,
    })
}

fn shell_open(target: &str) -> bool {
    let op = wide("open");
    let file = wide(target);
    let r = unsafe { ShellExecuteW(None, pcw(&op), pcw(&file), windows::core::PCWSTR::null(), windows::core::PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as isize > 32
}

/// Open an app, file, folder or URL. Falls back to Start-menu search.
pub fn open(target: &str, cancel: &CancelToken) -> Result<String, String> {
    let t = target.trim();
    let looks_like_url = t.contains("://") || t.starts_with("www.") || (t.contains('.') && !t.contains(' ') && !t.contains('\\') && t.split('.').next_back().map(|tld| (2..=6).contains(&tld.len())).unwrap_or(false) && !t.ends_with(".exe"));
    let candidate = if looks_like_url && !t.contains("://") { format!("https://{t}") } else { t.to_string() };
    if shell_open(&candidate) {
        return Ok(format!("Opened {t}."));
    }
    if let Some(a) = alias(t) {
        if shell_open(a) {
            return Ok(format!("Opened {t}."));
        }
    }
    // Start menu search: Win, type, Enter.
    let combo = parse_combo("super").map_err(|e| e)?;
    super::input::press_combo(&combo, 1, cancel)?;
    std::thread::sleep(std::time::Duration::from_millis(450));
    super::input::type_text(t, cancel)?;
    std::thread::sleep(std::time::Duration::from_millis(700));
    super::input::press_combo(&parse_combo("Return").unwrap(), 1, cancel)?;
    Ok(format!("Searched the Start menu for \u{201C}{t}\u{201D} and pressed Enter; check the screen to confirm it opened."))
}

struct Win {
    hwnd: HWND,
    title: String,
}

unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<Win>);
    if !IsWindowVisible(h).as_bool() {
        return BOOL(1);
    }
    let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return BOOL(1);
    }
    let mut cloaked: u32 = 0;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut core::ffi::c_void, 4);
    if cloaked != 0 {
        return BOOL(1);
    }
    let mut buf = [0u16; 256];
    let n = GetWindowTextW(h, &mut buf);
    if n > 0 {
        let title = from_wide(&buf);
        if title != "Program Manager" && !title.starts_with("Glide") {
            v.push(Win { hwnd: h, title });
        }
    }
    BOOL(1)
}

fn windows_list() -> Vec<Win> {
    let mut v: Vec<Win> = vec![];
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// First visible top-level window whose title contains `title`.
pub fn find_window(title: &str) -> Option<HWND> {
    let needle = title.to_lowercase();
    windows_list().into_iter().find(|w| w.title.to_lowercase().contains(&needle)).map(|w| w.hwnd)
}

pub fn list() -> String {
    let v = windows_list();
    if v.is_empty() {
        return "No open windows.".into();
    }
    v.iter().take(25).map(|w| w.title.as_str()).collect::<Vec<_>>().join("\n")
}

pub fn switch(title: &str) -> Result<String, String> {
    let needle = title.to_lowercase();
    let v = windows_list();
    let w = v.iter().find(|w| w.title.to_lowercase().contains(&needle)).ok_or_else(|| format!("No open window matches \u{201C}{title}\u{201D}. Open windows:\n{}", list()))?;
    unsafe {
        if IsIconic(w.hwnd).as_bool() {
            let _ = ShowWindow(w.hwnd, SW_RESTORE);
        }
        // Windows only lets a process take the foreground after input; a
        // lone Alt tap satisfies that rule without side effects.
        let alt = parse_combo("alt").unwrap();
        let _ = super::input::press_combo(&alt, 1, &CancelToken::never());
        let _ = SetForegroundWindow(w.hwnd);
    }
    Ok(format!("Switched to {}.", w.title))
}

/// Executable name of a window's process, lowercase, without ".exe".
fn app_of(h: HWND) -> String {
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 512];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(p);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..n as usize]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
        file.trim_end_matches(".exe").to_string()
    }
}

/// Can the window in front take input? Cheap native signals only, checked
/// right before an action (never while idle):
/// - an error-reporting dialog (WerFault) in front: crashed;
/// - Windows' own hung flag (no messages pumped for ~5 s) or its
///   "(Not Responding)" ghost window: not responding;
/// - no answer to a WM_NULL ping within 50 ms, or the busy cursor: busy
///   (slow or loading; the agent decides from screen changes whether it is
///   really frozen).
pub fn app_health(busy_cursor: bool) -> glide_core::responsive::AppHealth {
    use glide_core::responsive::{AppHealth, AppState};
    use windows::Win32::Foundation::WPARAM;
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return AppHealth { state: AppState::Unknown, app: String::new() };
        }
        let title = title_of(fg);
        let app = app_of(fg);
        let shown = title.trim_end_matches(" (Not Responding)").trim().to_string();
        // "Profiles - Google Chrome" -> "Google Chrome"; else the title.
        let name = shown.rsplit(" - ").next().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&shown).to_string();
        if app == "werfault" || app == "werfaultsecure" {
            return AppHealth { state: AppState::Crashed, app: name };
        }
        if title.ends_with("(Not Responding)") || IsHungAppWindow(fg).as_bool() {
            return AppHealth { state: AppState::NotResponding, app: name };
        }
        // Hosted apps (Store apps in ApplicationFrameHost): the frame can
        // answer while the content window is hung. Check the focused child.
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if tid != 0 && GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndFocus.0.is_null() && gti.hwndFocus != fg && IsHungAppWindow(gti.hwndFocus).as_bool() {
            return AppHealth { state: AppState::NotResponding, app: name };
        }
        // Zero is a timeout (busy), access denied (a higher-integrity window:
        // blocked, never to be bypassed) or another failure (unknown).
        use windows::Win32::Foundation::{GetLastError, SetLastError, ERROR_ACCESS_DENIED, ERROR_TIMEOUT, WIN32_ERROR};
        SetLastError(WIN32_ERROR(0));
        let mut res = 0usize;
        let answered = SendMessageTimeoutW(fg, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 50, Some(&mut res));
        if answered.0 == 0 {
            let e = GetLastError();
            let state = if e == ERROR_TIMEOUT {
                AppState::Busy
            } else if e == ERROR_ACCESS_DENIED {
                AppState::Blocked
            } else {
                AppState::Unknown
            };
            return AppHealth { state, app: name };
        }
        if busy_cursor {
            return AppHealth { state: AppState::Busy, app: name };
        }
        AppHealth { state: AppState::Responsive, app: name }
    }
}

/// Visible top-level windows as identities, front to back.
pub fn windows_info() -> Vec<glide_core::agent::WindowInfo> {
    windows_list().into_iter().map(|w| glide_core::agent::WindowInfo { id: w.hwnd.0 as usize as u64, title: w.title, app: app_of(w.hwnd) }).collect()
}

/// The window in front as an identity.
pub fn foreground_id() -> Option<u64> {
    let h = unsafe { GetForegroundWindow() };
    (!h.0.is_null()).then(|| h.0 as usize as u64)
}

/// Bring a window to the front by handle; checks that it really is.
pub fn focus_id(id: u64) -> Result<(), String> {
    let h = HWND(id as usize as *mut core::ffi::c_void);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return Err("That window has closed.".into());
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    focus(h);
    std::thread::sleep(std::time::Duration::from_millis(60));
    if unsafe { GetForegroundWindow() } == h {
        Ok(())
    } else {
        Err("Windows did not bring that window to the front.".into())
    }
}

pub fn foreground_title() -> Option<String> {
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return None;
        }
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(h, &mut buf);
        (n > 0).then(|| from_wide(&buf))
    }
}

// ------------------------------------------- tracked open + undo (spec) ---

unsafe extern "system" fn all_cb(h: HWND, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<isize>);
    if IsWindowVisible(h).as_bool() {
        v.push(h.0 as isize);
    }
    BOOL(1)
}

fn visible_windows() -> std::collections::HashSet<isize> {
    let mut v: Vec<isize> = vec![];
    unsafe {
        let _ = EnumWindows(Some(all_cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.into_iter().collect()
}

fn title_of(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    if n > 0 {
        from_wide(&buf)
    } else {
        String::new()
    }
}

fn focus(h: HWND) {
    unsafe {
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
            return;
        }
        let alt = parse_combo("alt").unwrap();
        let _ = super::input::press_combo(&alt, 1, &CancelToken::never());
        let _ = SetForegroundWindow(h);
    }
}

/// Open `target` and record what appeared, so a speculative open can be
/// undone if the user corrects themselves.
pub fn open_tracked(target: &str, keyword: &str) -> Result<glide_core::agent::OpenHandle, String> {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    let prev = unsafe { GetForegroundWindow() };
    let before = visible_windows();
    let verb = wide("open");
    let file = wide(target);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: pcw(&verb),
        lpFile: pcw(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut sei) }.is_err() {
        return Err(format!("Windows could not open {target}"));
    }
    let mut pid = 0;
    // Copy out of the (packed on x86) struct before using the handle.
    let hp = sei.hProcess;
    if !hp.is_invalid() && !hp.0.is_null() {
        unsafe {
            pid = windows::Win32::System::Threading::GetProcessId(hp);
            let _ = windows::Win32::Foundation::CloseHandle(hp);
        }
    }
    // Wait (briefly) for the new window to take the foreground.
    let mut new = HWND::default();
    let until = std::time::Instant::now() + std::time::Duration::from_millis(3000);
    while std::time::Instant::now() < until {
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() && fg != prev {
            new = fg;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(glide_core::agent::OpenHandle {
        target: target.into(),
        keyword: keyword.to_lowercase(),
        prev_window: prev.0 as i64,
        new_window: new.0 as i64,
        new_window_existed: !new.0.is_null() && before.contains(&(new.0 as isize)),
        pid,
        is_url: target.starts_with("http"),
        switch: false,
    })
}

pub fn switch_tracked(title: &str) -> Result<glide_core::agent::OpenHandle, String> {
    let prev = unsafe { GetForegroundWindow() };
    switch(title)?;
    Ok(glide_core::agent::OpenHandle { target: title.into(), prev_window: prev.0 as i64, switch: true, ..Default::default() })
}

/// Undo Glide's own speculative open/switch. Only ever touches the window
/// that Glide's open created; anything else is left alone.
pub fn undo(h: &glide_core::agent::OpenHandle) -> Result<String, String> {
    let prev = HWND(h.prev_window as isize as *mut core::ffi::c_void);
    if h.switch {
        focus(prev);
        return Ok("switched back".into());
    }
    if h.new_window == 0 {
        return Err("no new window appeared, so there was nothing to close".into());
    }
    let w = HWND(h.new_window as isize as *mut core::ffi::c_void);
    unsafe {
        if !IsWindow(Some(w)).as_bool() {
            return Ok("it was already closed".into());
        }
        if h.new_window_existed {
            // The app was already running: never close the user's window.
            focus(prev);
            return Ok("went back to the previous window".into());
        }
        let title = title_of(w).to_lowercase();
        let matches_kw = !h.keyword.is_empty() && title.contains(&h.keyword);
        if h.is_url {
            // A new browser window or tab: close the tab only if it is still
            // the one in front and still shows that site.
            if GetForegroundWindow() == w && matches_kw {
                let _ = super::input::press_combo(&parse_combo("ctrl+w").unwrap(), 1, &CancelToken::never());
                std::thread::sleep(std::time::Duration::from_millis(150));
                focus(prev);
                return Ok("closed the tab".into());
            }
            return Err("the tab changed, so Glide left it open".into());
        }
        let mut wpid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut wpid));
        if (h.pid != 0 && wpid == h.pid) || matches_kw {
            let _ = PostMessageW(Some(w), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0));
            focus(prev);
            return Ok("closed it".into());
        }
        Err("the window changed, so Glide left it open".into())
    }
}

//! Windows entry point: wiring, message loop, self-test and reports.

mod audio;
mod canvas;
mod capture;
mod creds;
mod desktop;
mod dxgi;
mod input;
mod sapi;
mod settings;
mod shell;
mod ui;
mod uia;
mod util;

use crate::orchestrator::{Ev, Orchestrator, TTS_RATE};
use crate::platform::{Keys, Services};
use crossbeam_channel::unbounded;
use glide_core::agent::{Desktop, Llm};
use glide_core::config::Config;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use util::{pcw, wide, SendHwnd};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::*;

struct WinServices;

impl Services for WinServices {
    fn desktop(&self, cfg: &Config) -> Box<dyn Desktop + Send> {
        Box::new(desktop::WinDesktop::new(cfg))
    }
    fn llm(&self, cfg: &Config, keys: &Keys) -> Box<dyn Llm + Send> {
        Box::new(glide_net::claude::ClaudeClient::new(cfg.messages_url(), keys.anthropic.clone()))
    }
    fn prewarm(&self, cfg: &Config, keys: &Keys) {
        if !keys.anthropic.is_empty() {
            glide_net::claude::ClaudeClient::new(cfg.messages_url(), keys.anthropic.clone()).prewarm();
        }
        if !keys.deepgram.is_empty() && cfg.tts == glide_core::config::TtsProvider::Deepgram {
            glide_net::tts::prewarm(&glide_net::tts::TtsConfig { api_key: keys.deepgram.clone(), voice: cfg.tts_voice.clone(), sample_rate: TTS_RATE });
        }
    }
    fn now_text(&self) -> String {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let month = MONTHS[(t.wMonth.clamp(1, 12) - 1) as usize];
        format!("It is {} {} {month} {}, {:02}:{:02} local time.", DAYS[(t.wDayOfWeek % 7) as usize], t.wDay, t.wYear, t.wHour, t.wMinute)
    }
    fn warm_cache(&self, cfg: &Config, keys: &Keys, body: &serde_json::Value) -> Option<glide_core::claude::Usage> {
        if keys.anthropic.is_empty() {
            return None;
        }
        glide_net::claude::ClaudeClient::new(cfg.messages_url(), keys.anthropic.clone()).send_once(body).ok()
    }
    fn metrics_path(&self) -> Option<PathBuf> {
        Some(util::local_dir().join("metrics.jsonl"))
    }
    fn speech_dir(&self) -> Option<PathBuf> {
        Some(std::env::current_exe().ok()?.parent()?.join("speech"))
    }
    fn memory_path(&self) -> Option<PathBuf> {
        Some(util::config_dir().join("memory.json"))
    }
}

fn config_path() -> PathBuf {
    util::config_dir().join("config.json")
}

fn load_config() -> Config {
    std::fs::read_to_string(config_path()).map(|s| Config::from_json(&s)).unwrap_or_default()
}

fn save_config(c: &Config) {
    let _ = std::fs::create_dir_all(util::config_dir());
    let _ = std::fs::write(config_path(), c.to_json());
}

fn load_keys() -> Keys {
    Keys {
        anthropic: creds::read("anthropic").or_else(|| std::env::var("ANTHROPIC_API_KEY").ok()).unwrap_or_default(),
        deepgram: creds::read("deepgram").or_else(|| std::env::var("DEEPGRAM_API_KEY").ok()).unwrap_or_default(),
    }
}

fn message_box(text: &str) {
    let t = wide(text);
    let c = wide("Glide by Yune");
    unsafe {
        MessageBoxW(None, pcw(&t), pcw(&c), MB_OK | MB_ICONINFORMATION);
    }
}

/// Process working set (MB), peak (MB), total CPU seconds.
pub fn process_stats() -> (f64, f64, f64) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb);
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        (pmc.WorkingSetSize as f64 / 1048576.0, pmc.PeakWorkingSetSize as f64 / 1048576.0, ft(k) + ft(u))
    }
}

fn cpu_features() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        format!(
            "sse2={} sse3={} ssse3={} sse4.1={} avx={} avx2={}",
            std::arch::is_x86_feature_detected!("sse2"),
            std::arch::is_x86_feature_detected!("sse3"),
            std::arch::is_x86_feature_detected!("ssse3"),
            std::arch::is_x86_feature_detected!("sse4.1"),
            std::arch::is_x86_feature_detected!("avx"),
            std::arch::is_x86_feature_detected!("avx2")
        )
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        String::from("non-x86_64 build")
    }
}

fn pct(mut v: Vec<f64>) -> String {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    format!("p50 {:.2} ms  p95 {:.2} ms  (n={})", glide_core::metrics::percentile(&v, 50.0), glide_core::metrics::percentile(&v, 95.0), v.len())
}

/// `glide --selftest`: measure the local pipeline on this machine. No network,
/// no API usage.
fn selftest() -> String {
    use glide_core::imaging::{downscale_to_rgb, encode_jpeg_adaptive, gray_thumb};
    use glide_core::vad::{EnergyVad, Vad};
    let mut out = String::new();
    let mut line = |s: String| {
        out.push_str(&s);
        out.push('\n');
    };
    line(format!("Glide by Yune {} self-test", env!("CARGO_PKG_VERSION")));
    line(format!("CPU features: {}", cpu_features()));
    let mons = capture::monitors();
    for m in &mons {
        line(format!("monitor {}: {}x{} at ({},{}){}", m.index + 1, m.rect.w, m.rect.h, m.rect.x, m.rect.y, if m.primary { " primary" } else { "" }));
    }
    let mics = audio::inputs();
    let used = crate::mic_select::choose(&mics, &load_config().microphone).map(|i| i.id);
    for i in &mics {
        line(format!("recording device: {}{}{}{}", i.name, if i.is_mic { "" } else { " (not a microphone)" }, if i.default { ", Windows default" } else { "" }, if used == Some(i.id) { ", used by Glide" } else { "" }));
    }
    let m = capture::active_monitor();
    let mut gdi = capture::Gdi::default();
    let mut caps = vec![];
    let mut frame = None;
    for _ in 0..10 {
        let t = Instant::now();
        if let Ok(f) = gdi.capture(m.rect) {
            frame = Some(f);
        }
        caps.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    line(format!("GDI full capture {}x{}: {}", m.rect.w, m.rect.h, pct(caps)));
    match dxgi::Dup::new(m.rect) {
        Ok(mut d) => {
            let mut v = vec![];
            for _ in 0..10 {
                let t = Instant::now();
                let r = d.grab();
                v.push(t.elapsed().as_secs_f64() * 1000.0);
                if let Err(e) = r {
                    line(format!("DXGI grab error: {e}"));
                    break;
                }
            }
            line(format!("DXGI desktop duplication grab: {}", pct(v)));
        }
        Err(e) => line(format!("DXGI desktop duplication unavailable ({e}); GDI will be used")),
    }
    let mut th = vec![];
    for _ in 0..50 {
        let t = Instant::now();
        let _ = gdi.thumbnail(m.rect);
        th.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    line(format!("GDI 160x90 thumbnail (settle sampling): {}", pct(th)));
    if let Some(f) = &frame {
        let mut enc = vec![];
        let mut size = 0;
        for _ in 0..8 {
            let t = Instant::now();
            let (w, h) = glide_core::geometry::fit_within(f.w, f.h, 1280, 720);
            let rgb = downscale_to_rgb(f, w, h);
            let (jpg, _) = encode_jpeg_adaptive(&rgb, w, h, 72, 40, 220_000);
            size = jpg.len();
            enc.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        line(format!("downscale + JPEG encode to <=1280x720: {} ({} KB)", pct(enc), size / 1024));
        let mut tt = vec![];
        for _ in 0..20 {
            let t = Instant::now();
            let _ = gray_thumb(f, 160, 90);
            tt.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        line(format!("software 160x90 thumbnail from frame: {}", pct(tt)));
        // Two scalers on the same still screen should agree. 0.5.7 compared
        // them for freshness and so re-captured almost every time.
        if let Ok(g) = gdi.thumbnail(m.rect) {
            let sw = gray_thumb(f, 160, 90);
            if sw.len() == g.len() {
                let d = glide_core::perception::diff(&sw, &g, 160);
                line(format!(
                    "software vs GDI thumbnail of the same screen: {:.1}% of pixels differ ({}; 0.5.8 compares GDI with GDI only)",
                    d.changed_fraction * 100.0,
                    if glide_core::perception::is_meaningful(&d) { "would count as a change" } else { "below the change threshold" }
                ));
            }
        }
    }
    {
        let t = Instant::now();
        let h = shell::app_health(false);
        line(format!("app in front: {:?} ({}), checked in {:.1} ms", h.state, if h.app.is_empty() { "?" } else { h.app.as_str() }, t.elapsed().as_secs_f64() * 1000.0));
    }
    let mut vad = EnergyVad::default();
    let frame20: Vec<i16> = (0..320).map(|i| ((i as f32 * 0.3).sin() * 3000.0) as i16).collect();
    let t = Instant::now();
    for _ in 0..5000 {
        vad.process(&frame20);
    }
    let per = t.elapsed().as_secs_f64() * 1000.0 / 5000.0;
    line(format!("energy VAD per 20 ms frame: {:.4} ms ({:.3}% of one core when listening)", per, per / 20.0 * 100.0));
    let mut r = glide_hud::HudRenderer::new();
    let (w, h) = glide_hud::hud::canvas_size(1.0, false);
    let mut pm = tiny_skia::Pixmap::new(w, h).unwrap();
    let mut model = glide_hud::HudModel { state: glide_hud::HudState::Listening, caption: "Open my last email from Sam".into(), level: 0.6, ..Default::default() };
    let mut v = vec![];
    for i in 0..120 {
        model.t = i as f32 / 30.0;
        let t = Instant::now();
        r.render(&mut pm, &model, 1.0);
        v.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    line(format!("HUD frame (listening, animating at 30 fps): {}", pct(v)));
    // Observation mode: small-region capture used by label tracking, and
    // rendering of canvas elements.
    let mut rc = vec![];
    for _ in 0..20 {
        let t = Instant::now();
        let r = glide_core::geometry::Rect::new(m.rect.x + 100, m.rect.y + 100, 360, 520);
        if let Ok(f) = gdi.capture(r) {
            let _ = glide_core::tracker::gray_from_bgra(&f.data, f.w, f.h, f.stride, 4);
        }
        rc.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    line(format!("tracking region capture 360x520 + gray: {}", pct(rc)));
    {
        use glide_core::canvas::Canvas;
        let map = glide_core::geometry::CoordMap::identity(1280, 720);
        let mut c = Canvas::default();
        let calls = [
            serde_json::json!({"kind":"text","text":"Yes, I can!","x":640,"y":300,"style":{"font_size":44,"weight":"bold"}}),
            serde_json::json!({"kind":"label","text":"Ryan","anchor":{"type":"object","object":[700,200,800,500]}}),
            serde_json::json!({"kind":"scoreboard","title":"Rock paper scissors","scores":[{"name":"Ryan","score":2},{"name":"Ali","score":1}],"x":1000,"y":40}),
            serde_json::json!({"kind":"arrow","x":100,"y":100,"to_x":300,"to_y":200}),
        ];
        let mut v = vec![];
        for call in &calls {
            let (e, _) = c.apply_draw(call, &map, 0).unwrap();
            let t = Instant::now();
            let _ = glide_hud::canvas::render_element(&e, &r.fonts);
            v.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        line(format!("canvas element render (text, label, scoreboard, arrow): {}", pct(v)));
        // Pen write-on: one 60 fps frame of the reply plus a label, with
        // the real screen-luminance probe.
        let mut a = glide_hud::anim::Animator::new();
        let reply = c.set_reply("Yes, I can hear you", true);
        let (label, _) = c.apply_draw(&serde_json::json!({"kind":"label","text":"Luke 0","x":300,"y":300}), &map, 0).unwrap();
        let t = Instant::now();
        let mut probe = |rr: glide_core::geometry::Rect| capture::luma_under(rr);
        a.apply(glide_core::canvas::CanvasOp::Upsert(Box::new(reply)), 0.0, &r.fonts, &mut probe);
        a.apply(glide_core::canvas::CanvasOp::Upsert(Box::new(label)), 0.0, &r.fonts, &mut probe);
        line(format!("pen animation start (2 elements, incl. luminance probe): {:.2} ms", t.elapsed().as_secs_f64() * 1000.0));
        let mut fv = vec![];
        for i in 1..=40 {
            let t = Instant::now();
            let _ = a.frames(i as f64 / 60.0, &r.fonts);
            fv.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        line(format!("pen animation frame (reply + label writing): {}", pct(fv)));
    }
    let (x, y) = input::cursor_pos();
    let mut u = vec![];
    for _ in 0..5 {
        let t = Instant::now();
        let _ = uia::name_at(x, y);
        u.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    line(format!("UI Automation element lookup: {}", pct(u)));
    let (ws, peak, cpu) = process_stats();
    line(format!("process working set {:.1} MB, peak {:.1} MB, CPU time {:.2} s", ws, peak, cpu));
    if let Some(d) = WinServices.speech_dir() {
        line(glide_net::local::check(&d));
    }
    out
}

fn report(metrics: &glide_core::metrics::Metrics, started: Instant) -> String {
    let recs: Vec<glide_core::metrics::InteractionRecord> =
        std::fs::read_to_string(util::local_dir().join("metrics.jsonl")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let (ws, peak, cpu) = process_stats();
    let up = started.elapsed().as_secs_f64();
    format!(
        "Glide by Yune performance report\n\nThis session: up {:.0} s, CPU time {:.2} s (average {:.2}% of one core), working set {:.1} MB, peak {:.1} MB\nCPU features: {}\n\nThis session's stages:\n{}\nAll logged interactions (metrics.jsonl):\n{}",
        up,
        cpu,
        cpu / up.max(1.0) * 100.0,
        ws,
        peak,
        cpu_features(),
        metrics.table(),
        glide_core::metrics::report(&recs)
    )
}

fn open_text(name: &str, text: &str) {
    let p = util::local_dir().join(name);
    let _ = std::fs::create_dir_all(util::local_dir());
    if std::fs::write(&p, text).is_ok() {
        let op = wide("open");
        let f = wide(&p.to_string_lossy());
        unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(None, pcw(&op), pcw(&f), windows::core::PCWSTR::null(), windows::core::PCWSTR::null(), SW_SHOWNORMAL);
        }
    }
}

pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let cli = args.iter().any(|a| a.starts_with("--"));
    unsafe {
        if cli {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_err() {
            let _ = SetProcessDPIAware();
        }
    }
    if args.iter().any(|a| a == "--version") {
        println!("Glide by Yune {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args.iter().any(|a| a == "--selftest") {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let r = selftest();
        println!("{r}");
        let _ = std::fs::create_dir_all(util::local_dir());
        let _ = std::fs::write(util::local_dir().join("selftest.txt"), &r);
        return 0;
    }
    if let Some(i) = args.iter().position(|a| a == "--report") {
        let path = args.get(i + 1).map(PathBuf::from).unwrap_or_else(|| util::local_dir().join("metrics.jsonl"));
        let recs: Vec<glide_core::metrics::InteractionRecord> = std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        println!("{}", glide_core::metrics::report(&recs));
        return 0;
    }

    // Left over from the eye tracking in 0.6.0.
    let _ = std::fs::remove_file(util::local_dir().join("gaze.json"));

    unsafe {
        let name = wide("Local\\GlideByYune.SingleInstance");
        let _mutex = CreateMutexW(None, true, pcw(&name));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            message_box("Glide is already running. Look for it in the notification area.");
            return 0;
        }
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        run_app()
    }
}

unsafe fn run_app() -> i32 {
    let started = Instant::now();
    let cfg = Rc::new(RefCell::new(load_config()));
    let keys = load_keys();
    ui::register_classes();
    canvas::register_class();
    let hud = ui::create_overlay("GlideHud", "Glide", false);
    ui::HUD_HWND.store(hud.0 as isize, std::sync::atomic::Ordering::SeqCst);
    let cursor = ui::create_overlay("GlideCursor", "Glide cursor", true);
    let (tx, rx) = unbounded::<Ev>();
    let shared = Arc::new(Mutex::new(ui::Shared::default()));
    let level = Arc::new(AtomicU32::new(0));

    // Anchor: saved position if still on a monitor, else bottom-centre of
    // the primary work area.
    let mons = capture::monitors();
    let primary = mons.iter().find(|m| m.primary).copied().or(mons.first().copied());
    // Default: top-centre of the primary screen's work area.
    let default_anchor = primary.map(|m| (m.work.x + m.work.w / 2, m.work.y + 6)).unwrap_or((640, 6));
    let anchor = match (cfg.borrow().hud_anchor_x, cfg.borrow().hud_anchor_y) {
        (Some(x), Some(y)) if mons.iter().any(|m| m.rect.contains(x, y)) => (x, y),
        _ => default_anchor,
    };

    let mut st = ui::UiState::new(hud, cursor, tx.clone(), shared.clone(), level.clone(), anchor);
    if let Some((_, vk)) = ui::parse_hotkey(&cfg.borrow().hotkey_talk) {
        st.talk_vk = vk as u16;
    }
    {
        let cfg = cfg.clone();
        st.on_anchor_moved = Some(Box::new(move |x, y| {
            let mut c = cfg.borrow_mut();
            c.hud_anchor_x = Some(x);
            c.hud_anchor_y = Some(y);
            save_config(&c);
        }));
    }
    let ui_handle = Arc::new(ui::WinUi { hud: SendHwnd::new(hud), shared: shared.clone(), level: level.clone() });
    {
        let mut m = shared.lock().unwrap();
        m.model.idle_hint = format!("{} to talk", glide_core::keys::pretty(&cfg.borrow().hotkey_talk));
    }

    let mic = Arc::new(audio::WinMic::new(tx.clone()));
    let speaker = Arc::new(audio::WinSpeaker::new(TTS_RATE, tx.clone()));
    let local_voice: Option<Arc<dyn crate::platform::LocalVoice>> = sapi::Sapi::new().map(|s| Arc::new(s) as Arc<dyn crate::platform::LocalVoice>);
    let orch = Orchestrator::new(cfg.borrow().clone(), keys.clone(), ui_handle, mic, speaker, local_voice, Arc::new(WinServices), (tx.clone(), rx));
    let metrics = orch.metrics.clone();
    let orch_thread = std::thread::Builder::new().name("glide-orchestrator".into()).spawn(move || orch.run()).expect("orchestrator");

    let keys_cell = Rc::new(RefCell::new(keys));
    let open_settings: Rc<dyn Fn()> = {
        let cfg = cfg.clone();
        let keys_cell = keys_cell.clone();
        let tx = tx.clone();
        Rc::new(move || {
            let k = keys_cell.borrow().clone();
            let cfg2 = cfg.clone();
            let keys2 = keys_cell.clone();
            let tx2 = tx.clone();
            settings::open_settings(
                &cfg.borrow(),
                &(!k.anthropic.is_empty()).then_some(k.anthropic.clone()),
                &(!k.deepgram.is_empty()).then_some(k.deepgram.clone()),
                Box::new(move |r| {
                    let mut keys = keys2.borrow_mut();
                    if let Some(a) = r.anthropic {
                        let _ = creds::write("anthropic", &a);
                        keys.anthropic = a;
                    }
                    if let Some(d) = r.deepgram {
                        let _ = creds::write("deepgram", &d);
                        keys.deepgram = d;
                    }
                    let mut c = r.cfg;
                    {
                        let old = cfg2.borrow();
                        c.hud_anchor_x = old.hud_anchor_x;
                        c.hud_anchor_y = old.hud_anchor_y;
                    }
                    save_config(&c);
                    *cfg2.borrow_mut() = c.clone();
                    let _ = tx2.send(Ev::Config(Box::new(c), keys.clone()));
                }),
            );
        })
    };
    {
        let tx = tx.clone();
        let open_settings = open_settings.clone();
        let metrics = metrics.clone();
        st.on_menu = Some(Box::new(move |id| match id {
            ui::MENU_TALK => {
                let _ = tx.send(Ev::Click(glide_hud::HitTarget::Mark));
            }
            ui::MENU_TYPE => {
                let tx = tx.clone();
                settings::open_input(Box::new(move |t| {
                    let _ = tx.send(Ev::Typed(t));
                }));
            }
            ui::MENU_STOP => {
                let _ = tx.send(Ev::Stop);
            }
            ui::MENU_MUTE => {
                let _ = tx.send(Ev::ToggleMute);
            }
            ui::MENU_CLEAR => {
                let _ = tx.send(Ev::ClearCanvas);
            }
            ui::MENU_FORGET => {
                let _ = tx.send(Ev::ForgetLearned);
            }
            ui::MENU_HISTORY => {
                let _ = tx.send(Ev::Click(glide_hud::HitTarget::History));
            }
            ui::MENU_SETTINGS => open_settings(),
            ui::MENU_REPORT => open_text("report.txt", &report(&metrics, started)),
            ui::MENU_QUIT => PostQuitMessage(0),
            _ => {}
        }));
    }
    ui::STATE.with(|s| *s.borrow_mut() = Some(st));
    let _ = ShowWindow(hud, SW_SHOWNOACTIVATE);
    let _ = PostMessageW(Some(hud), ui::WM_APP_REDRAW, WPARAM(0), LPARAM(0));
    ui::add_tray(hud);

    // Global hotkeys.
    let c = cfg.borrow().clone();
    for (id, s) in [(ui::HK_TALK, &c.hotkey_talk), (ui::HK_STOP, &c.hotkey_stop), (ui::HK_MUTE, &c.hotkey_mute)] {
        if let Some((m, vk)) = ui::parse_hotkey(s) {
            if RegisterHotKey(Some(hud), id, m, vk).is_err() {
                util::log(&format!("hotkey {s} is taken by another app"));
                if id == ui::HK_STOP {
                    // Fallback emergency stop: Pause/Break.
                    let _ = RegisterHotKey(Some(hud), id, windows::Win32::UI::Input::KeyboardAndMouse::MOD_NOREPEAT, 0x13);
                }
            }
        }
    }
    if keys_cell.borrow().anthropic.is_empty() {
        open_settings();
    }

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let mut handled = false;
        for d in settings::dialog_windows() {
            if IsDialogMessageW(d, &msg).as_bool() {
                handled = true;
                break;
            }
        }
        if !handled {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        settings::flush_typed();
    }
    for id in [ui::HK_TALK, ui::HK_STOP, ui::HK_MUTE] {
        let _ = UnregisterHotKey(Some(hud), id);
    }
    ui::remove_tray(hud);
    let _ = tx.send(Ev::Quit);
    let _ = orch_thread.join();
    0
}

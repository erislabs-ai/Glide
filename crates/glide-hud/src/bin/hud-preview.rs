//! Renders every HUD state to PNG over a desktop-like backdrop, for design
//! review on any OS: `cargo run -p glide-hud --features preview --bin hud-preview -- out/`

use glide_hud::cursor::{cursor_canvas, render_cursor};
use glide_hud::hud::canvas_size;
use glide_hud::hud::HudRenderer;
use glide_hud::{HitTarget, HudModel, HudState, Role};
use tiny_skia::{Color, GradientStop, LinearGradient, Paint, Pixmap, PixmapPaint, Point, Rect, SpreadMode, Transform};

fn backdrop(w: u32, h: u32, dark: bool) -> Pixmap {
    let mut pm = Pixmap::new(w, h).unwrap();
    let mut p = Paint::default();
    let (a, b) = if dark { (Color::from_rgba8(38, 42, 48, 255), Color::from_rgba8(18, 20, 24, 255)) } else { (Color::from_rgba8(206, 222, 230, 255), Color::from_rgba8(150, 186, 196, 255)) };
    p.shader = LinearGradient::new(Point::from_xy(0.0, 0.0), Point::from_xy(0.0, h as f32), vec![GradientStop::new(0.0, a), GradientStop::new(1.0, b)], SpreadMode::Pad, Transform::identity()).unwrap();
    pm.fill_rect(Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(), &p, Transform::identity(), None);
    pm
}

fn canvas_scene(out: &str, fonts: &glide_hud::text::Fonts) {
    use glide_core::canvas::Canvas;
    use glide_core::geometry::CoordMap;
    use serde_json::json;
    let (w, h) = (1280u32, 720u32);
    let mut bg = backdrop(w, h, true);
    let rect = |pm: &mut Pixmap, x: f32, y: f32, ww: f32, hh: f32, c: (u8, u8, u8)| {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(c.0, c.1, c.2, 255));
        pm.fill_rect(Rect::from_xywh(x, y, ww, hh).unwrap(), &p, Transform::identity(), None);
    };
    // A diagram window (left) and a camera window (right).
    rect(&mut bg, 40.0, 60.0, 600.0, 520.0, (246, 246, 247));
    for (x, y) in [(90.0, 120.0), (380.0, 120.0), (235.0, 330.0)] {
        rect(&mut bg, x, y, 180.0, 90.0, (214, 226, 240));
    }
    rect(&mut bg, 270.0, 160.0, 110.0, 6.0, (120, 130, 150));
    rect(&mut bg, 320.0, 210.0, 6.0, 120.0, (120, 130, 150));
    rect(&mut bg, 680.0, 60.0, 560.0, 380.0, (34, 40, 46));
    for (x, c) in [(760.0, (180, 150, 120)), (980.0, (120, 100, 90))] {
        rect(&mut bg, x, 190.0, 110.0, 250.0, c);
        rect(&mut bg, x + 25.0, 130.0, 60.0, 70.0, c);
    }
    let map = CoordMap::identity(w, h);
    let mut canvas = Canvas::default();
    let calls = [
        json!({"kind":"text","text":"Yes, I can!","x":640,"y":600,"style":{"font_size":44,"weight":"bold"}}),
        json!({"kind":"arrow","x":560,"y":470,"to_x":420,"to_y":395,"style":{"color":"yellow"}}),
        json!({"kind":"card","title":"Merge step","text":"Both inputs are combined here before the result goes out.","x":470,"y":470,"w":230,"style":{"font_size":14}}),
        json!({"kind":"circle","x":370,"y":105,"w":200,"h":120,"style":{"color":"#ffd60a","stroke_width":4}}),
        json!({"kind":"highlight","x":90,"y":120,"w":180,"h":90}),
        json!({"kind":"label","text":"Ryan","anchor":{"type":"object","object":[760,130,870,440]}}),
        json!({"kind":"label","text":"Ali","anchor":{"type":"object","object":[980,130,1090,440]}}),
        json!({"kind":"scoreboard","id":"score","title":"Rock paper scissors","scores":[{"name":"Ryan","score":2},{"name":"Ali","score":1}],"x":1080,"y":470,"style":{"font_size":16}}),
        json!({"kind":"table","title":"Plan","rows":[["Step","Owner"],["Draft","Sam"],["Review","Ali"]],"x":40,"y":600,"style":{"font_size":13}}),
        json!({"kind":"counter","title":"Push-ups","value":12,"x":890,"y":470,"style":{"font_size":15}}),
        json!({"kind":"path","points":[[700,470],[730,500],[770,480],[800,520],[840,500]],"style":{"color":"white","stroke_width":3}}),
    ];
    let t0 = std::time::Instant::now();
    let mut n = 0;
    for c in &calls {
        let (e, _) = canvas.apply_draw(c, &map, 0).expect("valid draw");
        if let Some(r) = glide_hud::canvas::render_element(&e, fonts) {
            bg.draw_pixmap(r.x, r.y, r.pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            n += 1;
        }
    }
    println!("canvas scene: {n} elements parsed + rendered in {:.1} ms total", t0.elapsed().as_secs_f64() * 1000.0);
    bg.save_png(format!("{out}/12-canvas-scene.png")).unwrap();
    // "Make that text bigger and bold" on an existing element.
    let (e, _) = canvas.apply_draw(&json!({"id":"score","scores":[{"name":"Ryan","score":2},{"name":"Ali","score":2}]}), &map, 0).unwrap();
    let t0 = std::time::Instant::now();
    let r = glide_hud::canvas::render_element(&e, fonts).unwrap();
    println!("scoreboard re-render after a score update: {:.2} ms ({}x{} px)", t0.elapsed().as_secs_f64() * 1000.0, r.pm.width(), r.pm.height());
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "hud-preview".into());
    std::fs::create_dir_all(&out).unwrap();
    let mut r = HudRenderer::new();
    let scale = 2.0;
    let history = vec![
        (Role::User, "Open my last email from Sam".to_string()),
        (Role::Glide, "Opening Outlook. Sam's email from this morning is open.".to_string()),
        (Role::User, "Reply that I can do Thursday at three".to_string()),
        (Role::Glide, "Drafted the reply. Should I send it?".to_string()),
    ];
    let states: Vec<(&str, HudModel)> = vec![
        ("01-idle", HudModel { state: HudState::Idle, ..Default::default() }),
        ("02-idle-hover", HudModel { state: HudState::Idle, hover: Some(HitTarget::Mark), ..Default::default() }),
        ("03-listening", HudModel { state: HudState::Listening, level: 0.7, t: 0.4, caption: "Open my last email from Sam".into(), caption_role: Role::User, ..Default::default() }),
        ("04-thinking", HudModel { state: HudState::Thinking, t: 0.3, caption: "Open my last email from Sam".into(), caption_role: Role::User, ..Default::default() }),
        ("05-acting", HudModel { state: HudState::Acting, chip: "Opening Outlook".into(), t: 0.8, caption: "Opening Outlook.".into(), ..Default::default() }),
        ("06-speaking", HudModel { state: HudState::Speaking, level: 0.55, t: 1.1, caption: "Yes, I can hear you".into(), ..Default::default() }),
        ("07-speaking-long", HudModel { state: HudState::Speaking, level: 0.4, t: 2.0, caption: "Sam says the venue moved to the second floor and asks whether Thursday at three still works for you.".into(), ..Default::default() }),
        ("08-confirm", HudModel { state: HudState::Confirming, caption: "Send the reply to Sam?".into(), ..Default::default() }),
        ("09-muted", HudModel { state: HudState::Muted, ..Default::default() }),
        ("13-watching", HudModel { state: HudState::Listening, watching: Some("keeping score".into()), t: 0.7, ..Default::default() }),
        ("10-history", HudModel { state: HudState::Speaking, level: 0.3, caption: "Drafted the reply. Should I send it?".into(), history: history.clone(), show_history: true, ..Default::default() }),
    ];
    for (name, m) in &states {
        let (w, h) = canvas_size(scale, m.show_history);
        let mut hud = Pixmap::new(w, h).unwrap();
        // Each still is a settled state: let any chip transition finish.
        r.render(&mut hud, m, scale);
        let mut settled = m.clone();
        settled.t += 1.0;
        let t0 = std::time::Instant::now();
        r.render(&mut hud, &settled, scale);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        for dark in [false, true] {
            let mut bg = backdrop(w, h, dark);
            bg.draw_pixmap(0, 0, hud.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            let suffix = if dark { "-dark" } else { "" };
            bg.save_png(format!("{out}/{name}{suffix}.png")).unwrap();
        }
        println!("{name}: {w}x{h} rendered in {ms:.2} ms (2x scale, first render includes glyph cache warm-up)");
    }
    // App icon sizes (the mark alone).
    for size in [16u32, 24, 32, 48, 64, 128, 256] {
        let mut pm = Pixmap::new(size, size).unwrap();
        let sz = size as f32;
        glide_hud::hud::draw_mark(&mut pm, sz / 2.0, sz / 2.0, sz * 0.92, 0.0, 0.0, 1.0, Transform::identity());
        pm.save_png(format!("{out}/icon-{size}.png")).unwrap();
    }
    // Agent cursor
    let (w, h) = cursor_canvas(scale);
    let mut c = Pixmap::new(w, h).unwrap();
    render_cursor(&mut c, &r.fonts, "Clicking Send", 1.0, scale);
    let mut bg = backdrop(w, h, false);
    bg.draw_pixmap(0, 0, c.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    bg.save_png(format!("{out}/11-agent-cursor.png")).unwrap();

    canvas_scene(&out, &r.fonts);

    // Steady-state render cost at 1x (what a 96-DPI screen pays per frame).
    let m = &states[2].1;
    let (w, h) = canvas_size(1.0, false);
    let mut hud = Pixmap::new(w, h).unwrap();
    r.render(&mut hud, m, 1.0);
    let n = 200;
    let t0 = std::time::Instant::now();
    for i in 0..n {
        let mut mm = m.clone();
        mm.t = i as f32 / 30.0;
        r.render(&mut hud, &mm, 1.0);
    }
    let _ = 0; println!("listening frame @1x: {:.3} ms avg over {n} frames (this machine)", t0.elapsed().as_secs_f64() * 1000.0 / n as f64);
}

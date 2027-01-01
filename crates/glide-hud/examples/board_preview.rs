//! Renders canvas panels (grid, table with long cells) to a PNG, to check
//! layout by eye: `cargo run -p glide-hud --features preview --example board_preview -- out.png`
use glide_core::canvas::{Canvas, CanvasOp};
use glide_core::geometry::{CoordMap, Rect};
use glide_hud::canvas::render_element_ex;
use serde_json::json;
use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};

fn main() {
    let fonts = glide_hud::text::Fonts::new();
    let mut c = Canvas::default();
    let m = CoordMap::new(Rect::new(0, 0, 1280, 720), 1280, 720);
    let els = [
        json!({"kind":"grid","x":220,"y":40}),
        json!({"kind":"grid","x":560,"y":40,"rows":[["X","","O"],["","X",""],["O","","X"]]}),
        json!({"kind":"table","x":980,"y":40,"rows":[["Name","Team"],["Mari","Orange"],["Muhammad","Green"]]}),
        json!({"kind":"table","x":640,"y":330,"title":"Fares","rows":[["Rule","Source"],["Free in the morning, one credit after noon","Dated correction, which supersedes both earlier notices"],["Two credits","Operating notice"]]}),
    ];
    let mut out = Pixmap::new(1280, 620).unwrap();
    out.fill(Color::from_rgba8(225, 232, 240, 255));
    for v in els {
        let (e, _) = c.apply_draw(&v, &m, 0).unwrap();
        let _ = CanvasOp::Upsert(Box::new(e.clone()));
        let r = render_element_ex(&e, &fonts, &Default::default()).expect("renders");
        out.draw_pixmap(r.x, r.y, r.pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
    out.save_png(std::env::args().nth(1).unwrap_or("board.png".into())).unwrap();
}

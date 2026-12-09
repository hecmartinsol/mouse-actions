//! Manual check of the gesture overlay: draws a fake gesture on the current display.
//! cargo run --example overlay_demo -- [ok|ko]
use std::{thread, time::Duration};

use mouse_actions::event::Point;
use mouse_actions::overlay::{self, logic::Feedback, Msg};

fn main() {
    env_logger::init();
    let ko = std::env::args().nth(1).as_deref() == Some("ko");
    overlay::spawn();
    thread::sleep(Duration::from_millis(300));
    let (cx, cy, r) = (600.0, 400.0, 120.0);
    let pts: Vec<Point> = (0..=60)
        .map(|i| {
            let a = i as f64 / 60.0 * 5.5;
            Point { x: (cx + r * a.cos()) as i32, y: (cy + r * a.sin()) as i32 }
        })
        .collect();
    overlay::send(Msg::Begin(pts[0]));
    for p in &pts[1..] {
        overlay::send(Msg::Move(*p));
        thread::sleep(Duration::from_millis(8));
    }
    thread::sleep(Duration::from_millis(2500));
    let fb = if ko { Feedback::Unrecognized } else { Feedback::Recognized("Cerrar pestaña".into()) };
    overlay::send(Msg::End(fb, *pts.last().unwrap()));
    thread::sleep(Duration::from_millis(1300));
}

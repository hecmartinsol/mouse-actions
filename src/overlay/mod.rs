//! Visual feedback for shape gestures: a trail while drawing and a popup with the
//! executed gesture. Rendering runs in its own thread; the grab callback only
//! sends messages, so a slow or missing X server never delays the gestures.

use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::thread;

use log::{info, warn};

use crate::event::Point;
use crate::overlay::logic::Feedback;

pub mod logic;
#[cfg(target_os = "linux")]
mod x11;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// shape button pressed at this point
    Begin(Point),
    /// pointer moved while the shape button is pressed
    Move(Point),
    /// shape button released; the point is where the popup goes
    End(Feedback, Point),
}

static SENDER: Mutex<Option<Sender<Msg>>> = Mutex::new(None);

/// Start the overlay thread. Failure (no X11, no compositor…) only disables the overlay.
pub fn spawn() {
    #[cfg(target_os = "linux")]
    {
        let (tx, rx) = channel();
        let res = thread::Builder::new().name("overlay".into()).spawn(move || {
            match x11::Renderer::new() {
                Ok(renderer) => {
                    info!("gesture overlay started");
                    renderer.run(rx)
                }
                Err(e) => warn!("gesture overlay disabled: {e:#}"),
            }
        });
        match res {
            Ok(_) => *SENDER.lock().unwrap() = Some(tx),
            Err(e) => warn!("gesture overlay thread: {e}"),
        }
    }
}

/// Send a message to the overlay; no-op when it is not running.
pub fn send(msg: Msg) {
    if let Some(tx) = SENDER.lock().unwrap().as_ref() {
        let _ = tx.send(msg);
    }
}

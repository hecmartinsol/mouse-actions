//! X11 rendering of the gesture overlay: a fullscreen click-through ARGB window
//! for the trail and a small click-through popup near the cursor.
//! Drawing is done with cairo/pango in memory and pushed with PutImage.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _};
use cairo::{Context, Format, ImageSurface, Operator};
use log::{debug, warn};
use x11rb::connection::Connection;
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux,
    EventMask, ImageFormat, StackMode, VisualClass, Window, WindowClass,
};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;

use crate::event::Point;
use crate::overlay::logic::{bounding_rect, popup_position, segment_rect, Feedback, is_gesture};
use crate::overlay::Msg;

const TRAIL_WIDTH: f64 = 4.0;
const TRAIL_MARGIN: i32 = 4;
const TRAIL_RGBA: (f64, f64, f64, f64) = (0.13, 0.55, 0.95, 0.85);
const TRAIL_ERROR_RGBA: (f64, f64, f64, f64) = (0.90, 0.22, 0.21, 0.90);
const POPUP_FONT: &str = "Sans Bold 11";
const POPUP_PADDING: (i32, i32) = (14, 8);
const POPUP_DURATION: Duration = Duration::from_millis(1000);
const TRAIL_LINGER_OK: Duration = Duration::from_millis(150);
const TRAIL_LINGER_ERROR: Duration = Duration::from_millis(450);
/// keep each PutImage well below the max request size
const MAX_PUT_IMAGE_BYTES: usize = 200_000;

struct Popup {
    window: Window,
    gc: u32,
}

pub struct Renderer {
    conn: RustConnection,
    root: Window,
    screen: (i32, i32),
    visual: u32,
    colormap: u32,
    trail_window: Window,
    trail_gc: u32,
    surface: ImageSurface,
    points: Vec<Point>,
    trail_shown: bool,
    trail_hide_at: Option<Instant>,
    popup: Option<Popup>,
    popup_hide_at: Option<Instant>,
}

impl Renderer {
    pub fn new() -> anyhow::Result<Self> {
        let (conn, screen_num) = RustConnection::connect(None)?;
        let screen = conn.setup().roots[screen_num].clone();
        let root = screen.root;
        let size = (screen.width_in_pixels as i32, screen.height_in_pixels as i32);

        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .ok_or_else(|| anyhow!("no 32-bit ARGB visual (compositor needed)"))?
            .visual_id;

        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        conn.xfixes_query_version(5, 0)?.reply().context("XFixes")?;

        let trail_window = Self::create_overlay_window(&conn, root, visual, colormap, 0, 0, size.0, size.1)?;
        let trail_gc = conn.generate_id()?;
        conn.create_gc(trail_gc, trail_window, &CreateGCAux::new())?;
        conn.flush()?;

        let surface = ImageSurface::create(Format::ARgb32, size.0, size.1)
            .map_err(|e| anyhow!("cairo surface: {e}"))?;

        debug!("overlay ready: screen {size:?}, visual {visual:#x}");
        Ok(Renderer {
            conn,
            root,
            screen: size,
            visual,
            colormap,
            trail_window,
            trail_gc,
            surface,
            points: Vec::new(),
            trail_shown: false,
            trail_hide_at: None,
            popup: None,
            popup_hide_at: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_overlay_window(
        conn: &RustConnection,
        root: Window,
        visual: u32,
        colormap: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> anyhow::Result<Window> {
        let win = conn.generate_id()?;
        conn.create_window(
            32,
            win,
            root,
            x as i16,
            y as i16,
            w.max(1) as u16,
            h.max(1) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(colormap)
                .override_redirect(1)
                .event_mask(EventMask::EXPOSURE),
        )?;
        // empty input region → every click goes through the window
        let region = conn.generate_id()?;
        conn.xfixes_create_region(region, &[])?;
        conn.xfixes_set_window_shape_region(win, SK::INPUT, 0, 0, region)?;
        conn.xfixes_destroy_region(region)?;
        Ok(win)
    }

    pub fn run(mut self, rx: Receiver<Msg>) {
        loop {
            let timeout = self
                .next_deadline()
                .map(|d| d.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::from_millis(500));
            let res = match rx.recv_timeout(timeout) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => Ok(()),
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let res = res.and_then(|_| self.tick()).and_then(|_| self.drain_x_events());
            if let Err(e) = res {
                warn!("overlay error: {e:#}");
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        match (self.trail_hide_at, self.popup_hide_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn handle(&mut self, msg: Msg) -> anyhow::Result<()> {
        match msg {
            Msg::Begin(p) => {
                self.hide_trail()?;
                self.points.push(p);
            }
            Msg::Move(p) => {
                if self.points.is_empty() {
                    return Ok(()); // trail disabled or Begin missed
                }
                self.points.push(p);
                if self.trail_shown {
                    let n = self.points.len();
                    let (a, b) = (self.points[n - 2], self.points[n - 1]);
                    self.draw_polyline(&[a, b], TRAIL_RGBA)?;
                    self.put_trail_rect(segment_rect(a, b, TRAIL_MARGIN, self.screen))?;
                } else if is_gesture(&self.points) {
                    self.show_trail()?;
                }
            }
            Msg::End(feedback, at) => {
                let now = Instant::now();
                match &feedback {
                    Feedback::Hide => self.hide_trail()?,
                    Feedback::Recognized(label) => {
                        self.trail_hide_at = Some(now + TRAIL_LINGER_OK);
                        self.show_popup(&format!("✓  {label}"), at)?;
                    }
                    Feedback::Unrecognized => {
                        if self.trail_shown {
                            self.redraw_trail(TRAIL_ERROR_RGBA)?;
                        }
                        self.trail_hide_at = Some(now + TRAIL_LINGER_ERROR);
                        self.show_popup("✗  Gesto no reconocido", at)?;
                    }
                }
                if !self.trail_shown {
                    self.points.clear();
                }
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    fn tick(&mut self) -> anyhow::Result<()> {
        let now = Instant::now();
        if self.trail_hide_at.is_some_and(|d| d <= now) {
            self.hide_trail()?;
        }
        if self.popup_hide_at.is_some_and(|d| d <= now) {
            self.hide_popup()?;
        }
        self.conn.flush()?;
        Ok(())
    }

    fn drain_x_events(&mut self) -> anyhow::Result<()> {
        while let Some(event) = self.conn.poll_for_event()? {
            if let XEvent::Expose(e) = event {
                if e.window == self.trail_window && self.trail_shown && e.count == 0 {
                    self.redraw_trail(TRAIL_RGBA)?;
                }
            }
        }
        Ok(())
    }

    // ---- trail ----

    fn show_trail(&mut self) -> anyhow::Result<()> {
        self.conn.configure_window(
            self.trail_window,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        )?;
        self.conn.map_window(self.trail_window)?;
        self.trail_shown = true;
        self.redraw_trail(TRAIL_RGBA)
    }

    fn redraw_trail(&mut self, rgba: (f64, f64, f64, f64)) -> anyhow::Result<()> {
        let Some(rect) = bounding_rect(&self.points, TRAIL_MARGIN, self.screen) else { return Ok(()) };
        self.clear_surface_rect(rect)?;
        let points = self.points.clone();
        self.draw_polyline(&points, rgba)?;
        self.put_trail_rect(rect)
    }

    fn hide_trail(&mut self) -> anyhow::Result<()> {
        self.trail_hide_at = None;
        if self.trail_shown {
            self.conn.unmap_window(self.trail_window)?;
            self.trail_shown = false;
        }
        if let Some(rect) = bounding_rect(&self.points, TRAIL_MARGIN, self.screen) {
            self.clear_surface_rect(rect)?;
        }
        self.points.clear();
        Ok(())
    }

    fn clear_surface_rect(&mut self, (x, y, w, h): (i32, i32, i32, i32)) -> anyhow::Result<()> {
        let cr = Context::new(&self.surface)?;
        cr.set_operator(Operator::Clear);
        cr.rectangle(x as f64, y as f64, w as f64, h as f64);
        cr.fill()?;
        Ok(())
    }

    fn draw_polyline(&mut self, points: &[Point], (r, g, b, a): (f64, f64, f64, f64)) -> anyhow::Result<()> {
        if points.is_empty() {
            return Ok(());
        }
        let cr = Context::new(&self.surface)?;
        cr.set_source_rgba(r, g, b, a);
        cr.set_operator(Operator::Source);
        cr.set_line_width(TRAIL_WIDTH);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.move_to(points[0].x as f64 + 0.5, points[0].y as f64 + 0.5);
        for p in &points[1..] {
            cr.line_to(p.x as f64 + 0.5, p.y as f64 + 0.5);
        }
        cr.stroke()?;
        Ok(())
    }

    fn put_trail_rect(&mut self, rect: (i32, i32, i32, i32)) -> anyhow::Result<()> {
        let (window, gc) = (self.trail_window, self.trail_gc);
        put_surface_rect(&self.conn, &mut self.surface, window, gc, rect, (rect.0, rect.1))
    }

    // ---- popup ----

    fn show_popup(&mut self, text: &str, at: Point) -> anyhow::Result<()> {
        self.hide_popup()?;
        let (surface, w, h) = render_popup(text)?;
        let (x, y) = popup_position(at, (w, h), self.screen);
        let window = Self::create_overlay_window(&self.conn, self.root, self.visual, self.colormap, x, y, w, h)?;
        let gc = self.conn.generate_id()?;
        self.conn.create_gc(gc, window, &CreateGCAux::new())?;
        self.conn.map_window(window)?;
        let mut surface = surface;
        put_surface_rect(&self.conn, &mut surface, window, gc, (0, 0, w, h), (0, 0))?;
        self.popup = Some(Popup { window, gc });
        self.popup_hide_at = Some(Instant::now() + POPUP_DURATION);
        Ok(())
    }

    fn hide_popup(&mut self) -> anyhow::Result<()> {
        self.popup_hide_at = None;
        if let Some(popup) = self.popup.take() {
            self.conn.free_gc(popup.gc)?;
            self.conn.destroy_window(popup.window)?;
        }
        Ok(())
    }
}

/// Draw the popup (rounded dark box + text) in a fresh surface sized to the text.
fn render_popup(text: &str) -> anyhow::Result<(ImageSurface, i32, i32)> {
    let font = pango::FontDescription::from_string(POPUP_FONT);
    let measure = ImageSurface::create(Format::ARgb32, 1, 1).map_err(|e| anyhow!("{e}"))?;
    let (tw, th) = {
        let cr = Context::new(&measure)?;
        let layout = pangocairo::create_layout(&cr).ok_or_else(|| anyhow!("pango layout"))?;
        layout.set_font_description(Some(&font));
        layout.set_text(text);
        layout.pixel_size()
    };
    let (w, h) = (tw + 2 * POPUP_PADDING.0, th + 2 * POPUP_PADDING.1);
    let surface = ImageSurface::create(Format::ARgb32, w, h).map_err(|e| anyhow!("{e}"))?;
    {
        let cr = Context::new(&surface)?;
        rounded_rect(&cr, 0.0, 0.0, w as f64, h as f64, 8.0);
        cr.set_source_rgba(0.12, 0.12, 0.14, 0.90);
        cr.fill()?;
        let layout = pangocairo::create_layout(&cr).ok_or_else(|| anyhow!("pango layout"))?;
        layout.set_font_description(Some(&font));
        layout.set_text(text);
        cr.move_to(POPUP_PADDING.0 as f64, POPUP_PADDING.1 as f64);
        cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        pangocairo::show_layout(&cr, &layout);
    }
    Ok((surface, w, h))
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

/// Copy `rect` of the (premultiplied ARGB) surface to `window` at `dst`, in chunks.
fn put_surface_rect(
    conn: &RustConnection,
    surface: &mut ImageSurface,
    window: Window,
    gc: u32,
    (x, y, w, h): (i32, i32, i32, i32),
    dst: (i32, i32),
) -> anyhow::Result<()> {
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| anyhow!("surface data: {e}"))?;
    let row_bytes = w as usize * 4;
    let rows_per_chunk = (MAX_PUT_IMAGE_BYTES / row_bytes).max(1);
    let mut buf = Vec::with_capacity(row_bytes * rows_per_chunk.min(h as usize));
    let mut row = 0usize;
    while row < h as usize {
        let n = rows_per_chunk.min(h as usize - row);
        buf.clear();
        for r in row..row + n {
            let start = (y as usize + r) * stride + x as usize * 4;
            buf.extend_from_slice(&data[start..start + row_bytes]);
        }
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            window,
            gc,
            w as u16,
            n as u16,
            dst.0 as i16,
            (dst.1 as usize + row) as i16,
            0,
            32,
            &buf,
        )?;
        row += n;
    }
    Ok(())
}

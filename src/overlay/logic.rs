//! Pure logic of the gesture overlay (trail + popup): no X11 here, unit-tested.

use serde::{Deserialize, Serialize};

use crate::event::Point;

/// Minimum size (px) of the drawn shape for it to count as a gesture (vs a plain click).
pub const GESTURE_MIN_SIZE: i32 = 20;
/// Distance between the cursor and the popup.
pub const POPUP_OFFSET: i32 = 20;

/// "overlay" section of the config file; every field defaults to true.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct OverlayConfig {
    /// draw the trail of the shape while the shape button is pressed
    pub trail: bool,
    /// show a popup with the executed gesture
    pub popup: bool,
    /// also show a popup when the shape matches no gesture
    pub notify_unrecognized: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        OverlayConfig { trail: true, popup: true, notify_unrecognized: true }
    }
}

/// What the overlay shows when the shape button is released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feedback {
    Hide,
    Recognized(String),
    Unrecognized,
}

/// A shape is a gesture (not a plain click) when its bounding box is big enough.
pub fn is_gesture(points: &[Point]) -> bool {
    let Some(first) = points.first() else { return false };
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (first.x, first.x, first.y, first.y);
    for p in points {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    (max_x - min_x).max(max_y - min_y) >= GESTURE_MIN_SIZE
}

pub fn feedback_for(points: &[Point], matched: Option<String>, config: &OverlayConfig) -> Feedback {
    if !config.popup || !is_gesture(points) {
        return Feedback::Hide;
    }
    match matched {
        Some(label) => Feedback::Recognized(label),
        None if config.notify_unrecognized => Feedback::Unrecognized,
        None => Feedback::Hide,
    }
}

pub fn binding_label(comment: &str, cmd: &[String]) -> String {
    if comment.trim().is_empty() {
        cmd.join(" ")
    } else {
        comment.trim().to_string()
    }
}

/// Top-left corner of the popup: below-right of the cursor, flipped to the other
/// side when it would overflow, then clamped inside the screen.
pub fn popup_position(cursor: Point, size: (i32, i32), screen: (i32, i32)) -> (i32, i32) {
    fn axis(c: i32, len: i32, screen: i32) -> i32 {
        let mut v = c + POPUP_OFFSET;
        if v + len > screen {
            v = c - POPUP_OFFSET - len;
        }
        v.clamp(0, (screen - len).max(0))
    }
    (axis(cursor.x, size.0, screen.0), axis(cursor.y, size.1, screen.1))
}

/// Rect (x, y, w, h) covering the points plus `margin`, clamped to the screen.
pub fn bounding_rect(points: &[Point], margin: i32, screen: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let first = points.first()?;
    let (mut x0, mut x1, mut y0, mut y1) = (first.x, first.x, first.y, first.y);
    for p in points {
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
    }
    let (x0, y0) = ((x0 - margin).max(0), (y0 - margin).max(0));
    let (x1, y1) = ((x1 + margin).min(screen.0), (y1 + margin).min(screen.1));
    Some((x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)))
}

pub fn segment_rect(a: Point, b: Point, margin: i32, screen: (i32, i32)) -> (i32, i32, i32, i32) {
    bounding_rect(&[a, b], margin, screen).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Point;

    fn p(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    fn cfg(trail: bool, popup: bool, notify_unrecognized: bool) -> OverlayConfig {
        OverlayConfig { trail, popup, notify_unrecognized }
    }

    #[test]
    fn plain_click_is_not_a_gesture() {
        assert!(!is_gesture(&[]));
        assert!(!is_gesture(&[p(100, 100)]));
        assert!(!is_gesture(&[p(100, 100), p(103, 98), p(105, 104)]));
    }

    #[test]
    fn a_stroke_longer_than_threshold_is_a_gesture() {
        assert!(is_gesture(&[p(100, 100), p(110, 100), p(140, 100)]));
        assert!(is_gesture(&[p(100, 100), p(100, 60)]));
    }

    #[test]
    fn recognized_gesture_shows_its_label() {
        let pts = [p(0, 0), p(200, 0)];
        assert_eq!(
            feedback_for(&pts, Some("Cerrar".into()), &cfg(true, true, true)),
            Feedback::Recognized("Cerrar".into())
        );
    }

    #[test]
    fn unrecognized_gesture_warns_only_when_enabled() {
        let pts = [p(0, 0), p(200, 0)];
        assert_eq!(feedback_for(&pts, None, &cfg(true, true, true)), Feedback::Unrecognized);
        assert_eq!(feedback_for(&pts, None, &cfg(true, true, false)), Feedback::Hide);
    }

    #[test]
    fn plain_click_never_shows_a_popup() {
        let pts = [p(0, 0)];
        assert_eq!(feedback_for(&pts, None, &cfg(true, true, true)), Feedback::Hide);
        assert_eq!(feedback_for(&pts, Some("x".into()), &cfg(true, true, true)), Feedback::Hide);
    }

    #[test]
    fn popup_disabled_hides_everything() {
        let pts = [p(0, 0), p(200, 0)];
        assert_eq!(feedback_for(&pts, Some("x".into()), &cfg(true, false, true)), Feedback::Hide);
        assert_eq!(feedback_for(&pts, None, &cfg(true, false, true)), Feedback::Hide);
    }

    #[test]
    fn label_uses_comment_or_falls_back_to_command() {
        assert_eq!(binding_label("Cerrar", &["xdotool".into(), "key".into()]), "Cerrar");
        assert_eq!(
            binding_label("  ", &["xdotool".into(), "key".into(), "ctrl+w".into()]),
            "xdotool key ctrl+w"
        );
    }

    #[test]
    fn popup_goes_below_right_of_cursor() {
        assert_eq!(popup_position(p(100, 100), (200, 40), (1920, 1080)), (120, 120));
    }

    #[test]
    fn popup_is_clamped_inside_the_screen() {
        assert_eq!(popup_position(p(1900, 1070), (200, 40), (1920, 1080)), (1680, 1010));
        assert_eq!(popup_position(p(-50, -50), (200, 40), (1920, 1080)), (0, 0));
    }

    #[test]
    fn segment_rect_covers_both_points_plus_stroke_margin() {
        // (x, y, w, h) clamped to the screen
        assert_eq!(segment_rect(p(10, 20), p(30, 5), 4, (100, 100)), (6, 1, 28, 23));
        assert_eq!(segment_rect(p(1, 1), p(2, 2), 4, (100, 100)), (0, 0, 6, 6));
        assert_eq!(segment_rect(p(98, 98), p(99, 99), 4, (100, 100)), (94, 94, 6, 6));
    }

    #[test]
    fn bounding_rect_of_a_trail() {
        assert_eq!(bounding_rect(&[p(10, 20), p(30, 5), p(15, 40)], 4, (100, 100)), Some((6, 1, 28, 43)));
        assert_eq!(bounding_rect(&[], 4, (100, 100)), None);
    }

    #[test]
    fn overlay_config_defaults_to_everything_on() {
        assert_eq!(OverlayConfig::default(), cfg(true, true, true));
    }
}

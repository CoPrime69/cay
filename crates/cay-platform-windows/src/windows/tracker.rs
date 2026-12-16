//! Which `WindowEvent`s a change of the foreground window gives, free of OS calls.

use cay_platform::{Rect, WindowEvent, WindowId};

/// What is known of the foreground window.
#[derive(Debug, Default)]
pub(super) struct Tracker {
    window: Option<WindowId>,
    size: (i32, i32),
    full: bool,
}

pub(super) fn covers(r: Rect, m: Rect) -> bool {
    m.w > 0
        && m.h > 0
        && r.x <= m.x
        && r.y <= m.y
        && r.x + r.w >= m.x + m.w
        && r.y + r.h >= m.y + m.h
}

impl Tracker {
    /// `w` is in the foreground. A repeat of the same window gives nothing.
    pub fn focus(&mut self, w: WindowId, rect: Rect, monitor: Rect) -> Vec<WindowEvent> {
        if self.window == Some(w) {
            return Vec::new();
        }
        self.window = Some(w);
        self.size = (rect.w, rect.h);
        self.full = covers(rect, monitor);
        let mut events = vec![WindowEvent::FocusChanged(w)];
        if self.full {
            events.push(WindowEvent::Fullscreen(w));
        }
        events
    }

    /// The foreground window's rectangle may have changed. A plain move is no event, and
    /// `Fullscreen` fires only on the change to covering the monitor.
    /// A rectangle read from a window other than the tracked one gives nothing: the foreground
    /// moved on, and that window's own focus event is on its way.
    pub fn moved(&mut self, w: WindowId, rect: Rect, monitor: Rect) -> Vec<WindowEvent> {
        if self.window != Some(w) {
            return Vec::new();
        }
        let mut events = Vec::new();
        if (rect.w, rect.h) != self.size {
            self.size = (rect.w, rect.h);
            events.push(WindowEvent::Resized(w));
        }
        let full = covers(rect, monitor);
        if full && !self.full {
            events.push(WindowEvent::Fullscreen(w));
        }
        self.full = full;
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: WindowId = WindowId(1);
    const X: WindowId = WindowId(2);
    const MONITOR: Rect = Rect {
        x: 1920,
        y: 0,
        w: 1000,
        h: 800,
    };
    const SMALL: Rect = Rect {
        x: 2000,
        y: 10,
        w: 300,
        h: 200,
    };

    #[test]
    fn a_new_window_gives_one_focus_change_and_a_repeat_none() {
        let mut t = Tracker::default();
        assert_eq!(t.focus(W, SMALL, MONITOR), [WindowEvent::FocusChanged(W)]);
        assert_eq!(t.focus(W, SMALL, MONITOR), []);
        assert_eq!(t.focus(X, SMALL, MONITOR), [WindowEvent::FocusChanged(X)]);
    }

    #[test]
    fn focusing_a_window_that_covers_its_monitor_is_also_fullscreen() {
        let mut t = Tracker::default();
        assert_eq!(
            t.focus(W, MONITOR, MONITOR),
            [WindowEvent::FocusChanged(W), WindowEvent::Fullscreen(W)]
        );
    }

    #[test]
    fn a_maximized_window_overhanging_the_monitor_covers_it() {
        let over = Rect {
            x: 1912,
            y: -8,
            w: 1016,
            h: 816,
        };
        assert!(covers(over, MONITOR));
        assert!(!covers(SMALL, MONITOR));
        assert!(!covers(over, Rect::default()), "no monitor found");
    }

    #[test]
    fn a_move_is_no_event_and_a_resize_is_one() {
        let mut t = Tracker::default();
        t.focus(W, SMALL, MONITOR);
        assert_eq!(t.moved(W, Rect { x: 2100, ..SMALL }, MONITOR), []);
        assert_eq!(
            t.moved(W, Rect { w: 301, ..SMALL }, MONITOR),
            [WindowEvent::Resized(W)]
        );
    }

    #[test]
    fn growing_to_cover_is_fullscreen_once_and_again_only_after_shrinking() {
        let mut t = Tracker::default();
        t.focus(W, SMALL, MONITOR);
        let grown = [WindowEvent::Resized(W), WindowEvent::Fullscreen(W)];
        assert_eq!(t.moved(W, MONITOR, MONITOR), grown);
        assert_eq!(t.moved(W, MONITOR, MONITOR), []);
        assert_eq!(t.moved(W, SMALL, MONITOR), [WindowEvent::Resized(W)]);
        assert_eq!(t.moved(W, MONITOR, MONITOR), grown);
    }

    #[test]
    fn a_rectangle_of_a_newer_foreground_window_is_not_blamed_on_the_old_one() {
        let mut t = Tracker::default();
        t.focus(W, SMALL, MONITOR);
        assert_eq!(t.moved(X, MONITOR, MONITOR), []);
        assert_eq!(t.focus(X, MONITOR, MONITOR).len(), 2);
    }

    #[test]
    fn nothing_before_the_first_focus() {
        assert_eq!(Tracker::default().moved(W, MONITOR, MONITOR), []);
    }
}

//! The focus ring: where it goes, how far the body scrolls to show its control, and what that scroll
//! means for "the full text has shown".

use cay_platform::ControlId;

use super::super::draw::BUTTON_CORNER;
use super::{GAP, Kind, Layout, Rc, TROUBLE_H};

/// From a control's edge to the ring's outer edge.
const OUT: f32 = 4.0;

/// How far down the body what was in view reaches without a gap. The wheel and the arrow keys go
/// through the text, but Tab goes to the next control, which may be several screens on: its end is
/// then in view and the text before it never was, so that must not count as read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {
    to: f32,
}

impl Seen {
    /// A frame that can be read showed the body at `scroll`.
    pub fn drawn(&mut self, l: &Layout, scroll: f32) {
        self.scrolled(l, scroll, scroll);
    }

    /// The user scrolled the body from one place to another.
    pub fn scrolled(&mut self, l: &Layout, from: f32, to: f32) {
        if from <= self.to + 0.5 {
            self.to = self.to.max(to + l.body_view);
        }
    }

    /// Whether the whole body has been in view once it is scrolled to `scroll`.
    pub fn at_end(&self, l: &Layout, scroll: f32) -> bool {
        l.at_end(scroll) && scroll <= self.to + 0.5
    }
}

impl Layout {
    /// A control's place in its own part, its corner, and whether that part is the body.
    fn find(&self, id: ControlId) -> Option<(Rc, f32, bool)> {
        let fixed = self.header.iter().chain(&self.footer).map(|i| (i, false));
        let body = self.body.iter().map(|i| (i, true));
        fixed.chain(body).find_map(|(i, scrolls)| match i.kind {
            Kind::Button { id: at, .. } | Kind::Option { id: at, .. } if at == id => {
                Some((i.at, BUTTON_CORNER, scrolls))
            }
            Kind::Trouble { id: at, .. } if at == id => Some((i.at, TROUBLE_H / 2.0, scrolls)),
            Kind::Send(at) | Kind::Mic(at) if at == id => Some((i.at, i.at.w / 2.0, scrolls)),
            _ => None,
        })
    }

    /// The scroll nearest to `scroll` that shows this control whole.
    pub fn reveal(&self, id: ControlId, scroll: f32) -> f32 {
        let Some((at, _, true)) = self.find(id) else {
            return scroll;
        };
        let lowest = at.y + at.h + GAP - self.body_view;
        let to = scroll.max(lowest).min((at.y - GAP).max(0.0));
        to.clamp(0.0, self.max_scroll())
    }

    /// The ring around a control: its outer edge, its corner, and the part of the island it may be
    /// drawn in, so one scrolled away draws nothing over the rest.
    pub fn ring(&self, id: ControlId, scroll: f32) -> Option<(Rc, f32, Rc)> {
        let (at, corner, scrolls) = self.find(id)?;
        let down = if scrolls { self.body_top - scroll } else { 0.0 };
        let around = Rc {
            x: at.x - OUT,
            y: at.y + down - OUT,
            w: at.w + 2.0 * OUT,
            h: at.h + 2.0 * OUT,
        };
        let (top, high) = if scrolls {
            (self.body_top - OUT, self.body_view + 2.0 * OUT)
        } else {
            (0.0, self.height)
        };
        let part = Rc {
            x: 0.0,
            y: top,
            w: self.width,
            h: high,
        };
        Some((around, corner + OUT, part))
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::View;

    use super::super::tests::{button, cards, error, of, send_card};
    use super::*;

    fn two_long_cards() -> Layout {
        let mut second = send_card(&"b".repeat(3000));
        second.number = Some(2);
        second.buttons = vec![button(33, "Cancel", false), button(32, "Send it", true)];
        let mut first = send_card(&"a".repeat(3000));
        first.number = Some(1);
        of(cards(vec![first, second]))
    }

    #[test]
    fn tab_to_the_last_button_does_not_count_as_reading_the_text_it_jumped_over() {
        let l = two_long_cards();
        let mut seen = Seen::default();
        seen.drawn(&l, 0.0);
        let to = l.reveal(ControlId(32), 0.0);
        seen.drawn(&l, to);
        assert!(l.at_end(to), "the end is in view");
        assert!(!seen.at_end(&l, to), "and the text before it never was");
        // Nor does moving about down there: only going back and reading on does.
        seen.scrolled(&l, to, to - 48.0);
        seen.scrolled(&l, to - 48.0, l.max_scroll());
        assert!(!seen.at_end(&l, l.max_scroll()));
        let mut at = 0.0;
        while at < l.max_scroll() {
            let next = (at + 48.0).min(l.max_scroll());
            seen.scrolled(&l, at, next);
            at = next;
        }
        assert!(seen.at_end(&l, at));
    }

    #[test]
    fn scrolling_to_the_end_counts_as_before() {
        let l = two_long_cards();
        let mut seen = Seen::default();
        assert!(!seen.at_end(&l, 0.0));
        seen.scrolled(&l, 0.0, l.max_scroll());
        assert!(seen.at_end(&l, l.max_scroll()));
        let short = of(cards(vec![send_card("on my way")]));
        let mut seen = Seen::default();
        seen.drawn(&short, 0.0);
        assert!(seen.at_end(&short, 0.0));
    }

    #[test]
    fn a_control_tab_moves_to_is_whole_in_view() {
        let l = two_long_cards();
        let mut scroll = 0.0;
        for id in [17, 16, 33, 32, 17].map(ControlId) {
            scroll = l.reveal(id, scroll);
            let (at, _, _) = l.find(id).unwrap();
            assert!(
                at.y >= scroll && at.y + at.h <= scroll + l.body_view,
                "{id:?}"
            );
        }
        // One that does not scroll moves nothing.
        let one = of(cards(vec![send_card(&"a".repeat(9000))]));
        assert_eq!(one.reveal(ControlId(16), 70.0), 70.0);
    }

    #[test]
    fn every_control_has_a_ring_inside_the_island() {
        let views: Vec<View> = vec![
            cards(vec![send_card("on my way")]),
            error("That didn't work.", &["Code: timed out"], true),
            View::Typing {
                text: String::new(),
                caret: 0,
                placeholder: "Type".into(),
                send: button(1, "Send", true),
                mic: button(6, "Mic", false),
            },
            View::Mics {
                title: "Choose microphone".into(),
                rows: vec![
                    button(7, "Windows default", false),
                    button(8, "Headset", false),
                ],
                on: 1,
            },
        ];
        for v in views {
            let ids = v.controls();
            let l = of(v);
            assert!(!ids.is_empty());
            for id in ids {
                let (r, _, _) = l.ring(id, 0.0).expect("a ring");
                assert!(r.x >= 0.0 && r.x + r.w <= l.width, "{r:?}");
                assert!(r.y >= 0.0 && r.y + r.h <= l.height, "{r:?}");
            }
        }
    }
}

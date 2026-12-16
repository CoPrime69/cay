//! An error that has details: its sentence beside the companion, the details under it while they are
//! open, and the button that opens and closes them.

use cay_platform::Control;

use super::super::companion::Mood;
use super::{
    BESIDE_RIGHT, BOTTOM, BUTTON_H, CARD_W, GAP, HEIGHT_MAX, INNER, INSET_RIGHT, Ink, Item, LINE,
    Layout, Measure, PAD, ROW, Side, Style, column,
};

pub(super) fn layout(
    line: &str,
    details: &[String],
    toggle: &Control,
    m: &mut dyn Measure,
) -> Layout {
    let top = (ROW - LINE) / 2.0;
    let (body, content) = column(m, |c| {
        c.text_at(
            PAD,
            CARD_W - PAD - BESIDE_RIGHT,
            line,
            Style::Lead,
            Ink::Bad,
        );
        c.y += GAP;
        for d in details {
            c.text_at(PAD, INNER, d, Style::Small, Ink::Meta);
            c.y += GAP / 2.0;
        }
        if !details.is_empty() {
            c.y += GAP / 2.0;
        }
    });
    let (footer, _) = column(m, |c| c.buttons(&[toggle]));
    let fixed = top + GAP + BUTTON_H + BOTTOM;
    let view = content.min(HEIGHT_MAX - fixed);
    Layout {
        width: CARD_W,
        height: fixed + view,
        body,
        footer: footer
            .into_iter()
            .map(|mut i: Item| {
                i.at.y += top + view + GAP;
                i
            })
            .collect(),
        body_top: top,
        body_view: view,
        body_content: content,
        mood: Mood::Oops,
        side: Side::Right { inset: INSET_RIGHT },
        ..Layout::default()
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::ControlId;

    use super::super::Kind;
    use super::super::tests::{error, of};

    #[test]
    fn opening_the_details_makes_room_for_them_above_the_button() {
        let shut = of(error("That didn't work.", &[], true));
        let open = of(error("That didn't work.", &["Step 2", "Code: busy"], true));
        assert!(open.height > shut.height);
        for l in [&shut, &open] {
            assert!(l.at_end(0.0));
            let at = l.footer[0].at;
            assert_eq!(l.hit(at.x + 1.0, at.y + 1.0, 0.0), Some(ControlId(4)));
            assert!(at.y >= l.body_top + l.body_view);
        }
        let shows = |text: &str| {
            open.body
                .iter()
                .any(|i| matches!(&i.kind, Kind::Text { text: t, .. } if t == text))
        };
        assert!(shows("Step 2") && shows("Code: busy"));
    }
}

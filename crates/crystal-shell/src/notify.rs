//! Notification cards, stacked at the top right under the top bar.

use crate::View;
use crate::ui::{self, BODY, Painter, TITLE};
use crystal_renderer::{Rect, Theme};

const WIDTH: u32 = 360;
const CARD: u32 = 76;
const GAP: u32 = 8;
const MARGIN: u32 = 20;
pub const MAX_CARDS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub summary: String,
    pub body: String,
    pub progress: Option<u8>,
}

pub struct Layout {
    pub cards: Vec<Rect>,
    pub size: (u32, u32),
    pub position: (i32, i32),
}

impl Layout {
    pub fn new(view: &View<'_>, count: usize) -> Self {
        let count = count.min(MAX_CARDS);
        let cards = (0..count)
            .map(|index| Rect {
                x: MARGIN as i32,
                y: MARGIN as i32 + index as i32 * (CARD + GAP) as i32,
                width: WIDTH,
                height: CARD,
            })
            .collect::<Vec<_>>();
        let height = (count as u32 * (CARD + GAP)).saturating_sub(GAP) + MARGIN * 2;
        Self {
            cards,
            size: (WIDTH + MARGIN * 2, height.max(1)),
            position: (
                view.output.0 as i32 - WIDTH as i32 - 12 - MARGIN as i32,
                Theme::TOP_BAR_HEIGHT as i32 + 12 - MARGIN as i32,
            ),
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.cards.iter().position(|card| {
            x >= card.x
                && x < card.x + card.width as i32
                && y >= card.y
                && y < card.y + card.height as i32
        })
    }
}

pub fn render(view: &View<'_>, layout: &Layout, notifications: &[Notification]) -> Painter {
    let tokens = view.tokens;
    let mut painter = Painter::new(layout.size.0, layout.size.1);
    for (card, notification) in layout.cards.iter().zip(notifications) {
        painter.shadow(*card, 14, &tokens);
        painter.glass(*card, 14, &tokens, !view.blur);
        painter.app_icon(None, &notification.summary, card.x + 14, card.y + 18, 40);
        let text_x = card.x + 66;
        let text_width = card.width as i32 - 80;
        painter.text(
            text_x,
            card.y + 16,
            &ui::ellipsize(&notification.summary, TITLE, text_width),
            TITLE,
            tokens.text,
        );
        painter.text(
            text_x,
            card.y + 40,
            &ui::ellipsize(&notification.body, BODY, text_width),
            BODY,
            tokens.text_2,
        );
        if let Some(progress) = notification.progress {
            let track = Rect {
                x: text_x,
                y: card.y + card.height as i32 - 12,
                width: text_width as u32,
                height: 4,
            };
            painter.fill(track, 2, tokens.hover);
            painter.fill(
                Rect {
                    width: (track.width * u32::from(progress.min(100)) / 100).max(4),
                    ..track
                },
                2,
                tokens.accent,
            );
        }
    }
    painter
}

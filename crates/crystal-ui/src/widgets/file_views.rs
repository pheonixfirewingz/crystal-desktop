//! Shared navigation and collection widgets for the file manager.
use crate::geom::{Insets, Radii};
use crate::icon::IconName;
use crate::layout::{Align, Column, Grid, PanelBox, PressStyle, Row, Scroll};
use crate::text::{FontWeight, TextStyle};
use crate::theme::{ColorToken, WidgetGlass};
use crate::tree::Node;
use crate::widgets::{Icon, Label};

#[derive(Debug)]
pub struct GridView;
impl GridView {
    pub fn fixed<M>(items: Vec<Node<M>>, columns: usize) -> Node<M> {
        Node::grid(Grid::fixed(columns, items).with_gap(4.0)).fill_width()
    }
}

#[derive(Debug)]
pub struct ListView;
impl ListView {
    pub fn build<M>(items: Vec<Node<M>>) -> Node<M> {
        Node::column(Column::new(items).with_gap(2.0)).fill_width()
    }
}

#[derive(Debug)]
pub struct SubGroup;
impl SubGroup {
    pub fn build<M>(name: &str, count: usize, content: Option<Node<M>>, toggle: M) -> Node<M> {
        let arrow = if content.is_some() { "⌄" } else { "›" };
        let header = Node::row(
            Row::new(vec![
                Node::label(Label::new(arrow).secondary()).width_px(12.0),
                Node::label(
                    Label::new(name)
                        .with_style(TextStyle::caption().with_weight(FontWeight::Semibold)),
                ),
                Node::label(Label::new(format!("({count})")).secondary()),
                Node::panel_box(
                    PanelBox::new(Node::column(Column::new(vec![])))
                        .with_background(ColorToken::Edge),
                )
                .height_px(1.0)
                .grow(1.0),
            ])
            .with_align(Align::Center)
            .with_gap(6.0)
            .with_padding(Insets::all(4.0)),
        )
        .fill_width()
        .height_px(30.0)
        .on_click(toggle);
        let mut rows = vec![header];
        rows.extend(content);
        ListView::build(rows)
    }
}

#[derive(Debug)]
pub struct Breadcrumb;
impl Breadcrumb {
    pub fn build<M>(segments: Vec<(String, M)>) -> Node<M> {
        let mut items = Vec::with_capacity(segments.len() * 2);
        for (name, msg) in segments {
            if !items.is_empty() {
                items.push(Node::icon(
                    Icon::new(IconName::ChevronRight).with_size(10.0),
                ));
            }
            items.push(
                Node::panel_box(
                    PanelBox::new(Node::label(Label::new(name).ellipsis(true)))
                        .with_padding(Insets::new(4.0, 8.0, 4.0, 8.0))
                        .with_radii(Radii::uniform(8.0))
                        .pressable(PressStyle::Hover),
                )
                .on_click(msg),
            );
        }
        Node::panel_box(
            PanelBox::new(Node::scroll(Scroll::horizontal(Node::row(
                Row::new(items).with_align(Align::Center),
            ))))
            .with_glass(WidgetGlass::Panel)
            .with_radii(Radii::uniform(12.0)),
        )
        .height_px(32.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRename {
    pub text: String,
    pub selection: std::ops::Range<usize>,
}

impl InlineRename {
    pub fn new(text: String, stem_len: usize) -> Self {
        Self {
            text,
            selection: 0..stem_len,
        }
    }

    pub fn insert(&mut self, ch: char) {
        self.text
            .replace_range(self.selection.clone(), &ch.to_string());
        let end = self.selection.start + ch.len_utf8();
        self.selection = end..end;
    }

    pub fn backspace(&mut self) {
        if self.selection.is_empty() {
            self.selection.start = self.text[..self.selection.start]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i);
        }
        self.text.replace_range(self.selection.clone(), "");
        self.selection.end = self.selection.start;
    }

    pub fn delete(&mut self) {
        if self.selection.is_empty() {
            self.selection.end += self.text[self.selection.end..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        }
        self.text.replace_range(self.selection.clone(), "");
        self.selection.end = self.selection.start;
    }

    pub fn move_caret(&mut self, end: bool, edge: bool) {
        let caret = match (end, edge, self.selection.is_empty()) {
            (true, true, _) => self.text.len(),
            (false, true, _) => 0,
            (true, false, true) => {
                self.selection.end
                    + self.text[self.selection.end..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8)
            }
            (false, false, true) => self.text[..self.selection.start]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i),
            (true, false, false) => self.selection.end,
            (false, false, false) => self.selection.start,
        };
        self.selection = caret..caret;
    }

    pub fn view<M>(&self) -> Node<M> {
        let text = |text: &str| Node::label(Label::new(text).ellipsis(true));
        let content = if self.selection.is_empty() {
            let mut with_caret = self.text.clone();
            with_caret.insert(self.selection.end, '│');
            text(&with_caret)
        } else {
            let selection = Node::panel_box(
                PanelBox::new(Node::label(
                    Label::new(&self.text[self.selection.clone()])
                        .on_accent()
                        .ellipsis(true),
                ))
                .with_background(ColorToken::Accent),
            );
            Node::row(Row::new(vec![
                text(&self.text[..self.selection.start]),
                selection,
                text(&self.text[self.selection.end..]),
            ]))
        };
        Node::panel_box(
            PanelBox::new(content)
                .with_radii(Radii::uniform(4.0))
                .with_background(ColorToken::WindowRead)
                .with_border(ColorToken::Accent),
        )
        .fill_width()
    }
}

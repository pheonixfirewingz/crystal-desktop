//! Plain-text editing and viewport rendering shared by TextArea and TextField.

use super::{CustomDiff, CustomWidget, Moved, Scrollbar};
use crate::event::{Breakpoint, DOUBLE_CLICK_SLOP_PX, Key, KeyEvent, double_click_duration};
use crate::geom::{Constraints, Point, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::layout::{Align, Stack};
use crate::text::TextEngine;
use crate::theme::{Theme, WidgetGlass, with_alpha_factor};
use crate::tree::{Node, WidgetState};
use crate::{Redraw, UpdateCx};
use crystal_renderer::{Canvas, FontFace, FontMeasure};
use crystal_sys::secret::SecretString;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// The field composed input (`zwp_text_input_v3`) goes to: the one last
/// focused, or the one last typed into. Weak, so a dropped field leaves.
static INPUT_FIELD: Mutex<Option<Weak<Mutex<State>>>> = Mutex::new(None);

thread_local! {
    /// Carets on this thread do not blink: motion is off (see
    /// [`set_steady_caret`]).
    static STEADY_CARET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Stops (or allows) caret blinking for every field on this thread. The
/// runner sets it from the motion policy; a blinking caret stops at once.
pub(crate) fn set_steady_caret(steady: bool) {
    if STEADY_CARET.replace(steady) == steady {
        return;
    }
    if let Some(field) = input_field() {
        let mut state = field.state();
        state.next_blink = None;
        state.visible = state.focused;
    }
}

fn steady_caret() -> bool {
    STEADY_CARET.get()
}

fn input_field_lock() -> std::sync::MutexGuard<'static, Option<Weak<Mutex<State>>>> {
    INPUT_FIELD.lock().expect("input field lock poisoned")
}

/// The text field that has the keyboard, for the runtime's text input.
pub(crate) fn input_field() -> Option<TextArea> {
    let guard = input_field_lock();
    let state = guard.as_ref()?.upgrade()?;
    let focused = state.lock().expect("text field state poisoned").focused;
    focused.then_some(TextArea(state))
}

const HISTORY_STEPS: usize = 100;
const CHECKPOINT_ROWS: usize = 128;
/// Wrapped rows remembered: those from the checkpoint before the visible
/// ones, which every scroll step and frame walks again. A power of two.
const KEPT_ROWS: usize = 256;
// Width alone cannot bound a run of zero-advance characters.
const MAX_ROW_BYTES: usize = 4096;
const MAX_SEARCH_MATCHES: usize = 10_000;
const BLINK: Duration = Duration::from_millis(500);
const MASK: &str = "\u{2022}";

/// Document counts returned by [`TextArea::stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextStats {
    pub lines: usize,
    pub words: usize,
    pub chars: usize,
    pub bytes: usize,
}

/// A text field as the input method sees it ([`TextArea::input_state`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FieldInput {
    pub revision: u64,
    pub selection: (usize, usize),
    pub masked: bool,
    pub multiline: bool,
    pub caret: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EditorPointer {
    Press(Point),
    Drag(Point),
    Scroll(i32),
    /// Scrubbed the overlay scrollbar to a `0.0..=1.0` position.
    ScrollTo(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditResult {
    pub redraw: bool,
    pub changed: bool,
}

impl EditResult {
    pub fn redraw(self) -> Redraw {
        if self.redraw {
            Redraw::View
        } else {
            Redraw::None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Selection {
    anchor: usize,
    caret: usize,
}

impl Selection {
    fn range(self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
}

#[derive(Debug)]
struct Change {
    offset: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
}

impl Change {
    fn bytes(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }
}

#[derive(Debug)]
struct Metrics {
    font: FontMeasure,
    scale: Scale,
    size: u16,
    line_height: i32,
    width: i32,
    height: i32,
    inset: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    start: usize,
    end: usize,
    next: usize,
}

/// The rows after an edit as they were before it.
#[derive(Debug, Default)]
struct RowsBelow {
    /// `(row, start)`, downwards.
    starts: Vec<(usize, usize)>,
    /// The text's last row, if it was reached.
    last: Option<usize>,
}

/// Every place the caret can stand in a line: byte offset and x.
type CaretStops = Vec<(usize, i32)>;

/// A row [`State::line`] worked out before.
#[derive(Clone, Copy, Debug)]
struct KeptRow {
    line: Line,
    /// The row is the same while the text before this offset is.
    read: usize,
    /// The x of its first and last caret stop, once a selection asked.
    ends: Option<(i32, i32)>,
}

impl KeptRow {
    /// Where the row beginning at `start` is kept.
    fn slot(start: usize) -> usize {
        ((start as u32).wrapping_mul(0x9e37_79b1) >> 16) as usize % KEPT_ROWS
    }

    const NONE: Self = Self {
        line: Line {
            start: usize::MAX,
            end: 0,
            next: 0,
        },
        read: 0,
        ends: None,
    };
}

impl Line {
    fn is_last(self, len: usize) -> bool {
        self.next > len
    }
}

#[derive(Debug)]
struct State {
    text: String,
    limit: usize,
    multiline: bool,
    /// Draws a logical line-number gutter on the left (multiline only).
    line_numbers: bool,
    /// Shows every character as a bullet and refuses to copy (passwords).
    masked: bool,
    /// Holds a secret (a password field, shown or not): keeps no undo
    /// history, takes no composed text, and zeroes every buffer it frees.
    secret: bool,
    selection: Selection,
    row_hint: Option<usize>,
    preferred_x: Option<i32>,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
    history_bytes: usize,
    metrics: Option<Metrics>,
    checkpoints: Vec<usize>,
    /// Rows wrapped before, by the hash of their start. Empty until a row of
    /// a multi-line text is wrapped.
    kept_rows: Vec<KeptRow>,
    /// The caret stops of the two lines last asked for, the later one first:
    /// those a selection begins and ends on.
    caret_stops: [Option<(Line, CaretStops)>; 2],
    top: usize,
    left: i32,
    /// `top` and `left` when last painted, which may scroll to the caret.
    painted: (usize, i32),
    revision: u64,
    /// Rows changed since they were last painted; the end is `usize::MAX`
    /// when everything below moved.
    dirty_rows: Option<Range<usize>>,
    caret_rect: Option<Rect>,
    /// The caret in the surface's logical coordinates, for the input
    /// method's popup.
    caret_surface: Option<Rect>,
    /// Composed text the input method shows at the caret, and its cursor
    /// (byte offsets into it). Not part of the document.
    preedit: Option<(String, Option<usize>)>,
    preedit_version: u64,
    focused: bool,
    visible: bool,
    next_blink: Option<Instant>,
    stop_blink: Option<Instant>,
    highlights: Vec<Range<usize>>,
    active_highlight: Option<usize>,
    highlight_version: u64,
    last_press: Option<(Instant, Point)>,
    /// `top` when the overlay scrollbar was last built; a change reveals it.
    bar_top: usize,
    bar_activity: u64,
    /// Total wrapped rows. Counted only when the view scrolls, and kept by
    /// edits that leave it.
    bar_rows: Option<usize>,
    /// `(byte offset, newlines before it)` from the last gutter paint. Edits
    /// shift it, so each paint counts only from here to the first visible
    /// line, not from the start of the document.
    newline_anchor: Option<(usize, usize)>,
}

impl State {
    fn new(text: String, limit: usize, multiline: bool) -> Self {
        assert!(text.len() <= limit);
        Self {
            text,
            limit,
            multiline,
            line_numbers: false,
            masked: false,
            secret: false,
            selection: Selection::default(),
            row_hint: None,
            preferred_x: None,
            undo: VecDeque::new(),
            redo: Vec::new(),
            history_bytes: 0,
            metrics: None,
            checkpoints: vec![0],
            kept_rows: Vec::new(),
            caret_stops: [None, None],
            top: 0,
            left: 0,
            painted: (0, 0),
            revision: 0,
            dirty_rows: None,
            caret_rect: None,
            caret_surface: None,
            preedit: None,
            preedit_version: 0,
            focused: false,
            visible: false,
            next_blink: None,
            stop_blink: None,
            highlights: Vec::new(),
            active_highlight: None,
            highlight_version: 0,
            last_press: None,
            bar_top: 0,
            bar_activity: 0,
            bar_rows: None,
            newline_anchor: None,
        }
    }

    /// Newlines in `text[..offset]`, counted from the cached anchor.
    fn newlines_before(&mut self, offset: usize) -> usize {
        let offset = offset.min(self.text.len());
        let (from, base) = self.newline_anchor.unwrap_or((0, 0));
        let count = |range: &[u8]| range.iter().filter(|&&b| b == b'\n').count();
        let bytes = self.text.as_bytes();
        let n = if offset >= from {
            base + count(&bytes[from..offset])
        } else {
            base - count(&bytes[offset..from])
        };
        self.newline_anchor = Some((offset, n));
        n
    }

    /// Total wrapped rows. Reuses the row checkpoints, so after one walk only
    /// the rows past the last edit are re-wrapped.
    fn total_rows(&mut self) -> usize {
        if let Some(rows) = self.bar_rows {
            return rows;
        }
        let rows = self.row(usize::MAX).0 + 1;
        self.bar_rows = Some(rows);
        rows
    }

    /// The visual row that begins at `start`.
    fn line(&mut self, start: usize) -> Line {
        if !self.multiline {
            return self.last_line(start);
        }
        if self.kept_rows.is_empty() {
            self.kept_rows.resize(KEPT_ROWS, KeptRow::NONE);
        }
        let slot = KeptRow::slot(start);
        let kept = self.kept_rows[slot].line;
        if kept.start == start {
            return kept;
        }
        let (line, read) = self.wrap(start);
        self.kept_rows[slot] = KeptRow {
            line,
            read,
            ends: None,
        };
        line
    }

    fn last_line(&self, start: usize) -> Line {
        Line {
            start,
            end: self.text.len(),
            next: self.text.len() + 1,
        }
    }

    /// The row from `start` and the end of the text it depends on, which is
    /// past the text's end for the last row.
    fn wrap(&self, start: usize) -> (Line, usize) {
        let tail = &self.text[start..];
        if let Some(newline) = ["\n", "\r\n"]
            .into_iter()
            .find(|prefix| tail.starts_with(prefix))
        {
            let next = start + newline.len();
            return (
                Line {
                    start,
                    end: start,
                    next,
                },
                next,
            );
        }
        let mut last_fit = 0;
        let mut word_break = 0;
        if let Some(m) = &self.metrics {
            for (offset, width) in m.font.positions(tail, m.size) {
                let Some(ch) = tail[..offset].chars().next_back() else {
                    continue;
                };
                if ch == '\n' {
                    let next = start + offset;
                    let end = next
                        - if tail[..offset].ends_with("\r\n") {
                            2
                        } else {
                            1
                        };
                    return (Line { start, end, next }, next);
                }
                if (width > m.width || offset > MAX_ROW_BYTES) && last_fit > 0 {
                    let end = start + if word_break > 0 { word_break } else { last_fit };
                    return (
                        Line {
                            start,
                            end,
                            next: end,
                        },
                        start + offset,
                    );
                }
                last_fit = offset;
                if ch.is_whitespace() {
                    word_break = offset;
                }
            }
        }
        (self.last_line(start), usize::MAX)
    }

    /// Forgets every wrapped row: the width or font changed.
    fn rewrap(&mut self) {
        self.checkpoints.truncate(1);
        self.kept_rows.clear();
        self.bar_rows = None;
        self.caret_stops = [None, None];
    }

    fn visit_next(&mut self, row: usize, line: Line) {
        if row.is_multiple_of(CHECKPOINT_ROWS)
            && self.checkpoints.len() == row / CHECKPOINT_ROWS
            && !line.is_last(self.text.len())
        {
            self.checkpoints.push(line.next);
        }
    }

    fn row(&mut self, target: usize) -> (usize, Line) {
        let checkpoint = (target / CHECKPOINT_ROWS).min(self.checkpoints.len() - 1);
        let mut row = checkpoint * CHECKPOINT_ROWS;
        let mut line = self.line(self.checkpoints[checkpoint]);
        while row < target && !line.is_last(self.text.len()) {
            row += 1;
            self.visit_next(row, line);
            line = self.line(line.next);
        }
        (row, line)
    }

    fn caret_line(&mut self) -> (usize, Line) {
        let caret = self.selection.caret;
        if let Some(hint) = self.row_hint {
            let (row, line) = self.row(hint);
            if (line.start..=line.end).contains(&caret) {
                return (row, line);
            }
        }
        self.line_at(caret)
    }

    fn line_at(&mut self, offset: usize) -> (usize, Line) {
        let checkpoint = self.checkpoints.partition_point(|&start| start <= offset) - 1;
        let mut row = checkpoint * CHECKPOINT_ROWS;
        let mut line = self.line(self.checkpoints[checkpoint]);
        while line.next <= offset {
            row += 1;
            self.visit_next(row, line);
            line = self.line(line.next);
        }
        (row, line)
    }

    /// The text of `range` as drawn: bullets when masked.
    fn shown(&self, range: Range<usize>) -> std::borrow::Cow<'_, str> {
        let text = &self.text[range];
        if self.masked {
            MASK.repeat(text.chars().count()).into()
        } else {
            text.into()
        }
    }

    /// `(byte offset into the line, x)` for each caret stop on `line`, from
    /// the shaped, BiDi-ordered line as drawn. Masked text is one bullet a
    /// character.
    fn line_stops(&self, line: Line) -> CaretStops {
        let Some(m) = &self.metrics else {
            return vec![(0, 0)];
        };
        let text = &self.text[line.start..line.end];
        if !self.masked {
            return m.font.caret_stops(text, m.size);
        }
        let bullets = self.shown(line.start..line.end);
        std::iter::once((0, 0))
            .chain(
                text.char_indices()
                    .map(|(i, ch)| i + ch.len_utf8())
                    .zip(m.font.positions(&bullets, m.size).map(|(_, x)| x)),
            )
            .collect()
    }

    /// The x of the stop at or before `offset` (relative to the line).
    fn stop_x(stops: &[(usize, i32)], offset: usize) -> i32 {
        let at = stops.partition_point(|&(o, _)| o <= offset);
        stops.get(at.wrapping_sub(1)).map_or(0, |&(_, x)| x)
    }

    /// The caret's x for `offset` on `line`.
    fn x(&mut self, line: Line, offset: usize) -> i32 {
        let offset = offset.clamp(line.start, line.end) - line.start;
        let known = |kept: &Option<(Line, _)>| kept.as_ref().is_some_and(|kept| kept.0 == line);
        if !known(&self.caret_stops[0]) {
            self.caret_stops.swap(0, 1);
            if !known(&self.caret_stops[0]) {
                self.caret_stops[0] = Some((line, self.line_stops(line)));
            }
        }
        self.caret_stops[0]
            .as_ref()
            .map_or(0, |(_, stops)| Self::stop_x(stops, offset))
    }

    /// The x of both ends of `line`, for a selection that covers it.
    fn line_ends(&mut self, line: Line) -> (i32, i32) {
        let slot = KeptRow::slot(line.start);
        let kept = self.kept_rows.get(slot).filter(|kept| kept.line == line);
        if let Some(ends) = kept.and_then(|kept| kept.ends) {
            return ends;
        }
        let stops = self.line_stops(line);
        let ends = (
            Self::stop_x(&stops, 0),
            Self::stop_x(&stops, line.end - line.start),
        );
        if let Some(kept) = self.kept_rows.get_mut(slot)
            && kept.line == line
        {
            kept.ends = Some(ends);
        }
        ends
    }

    /// The caret stop on `line` nearest to `target`.
    fn offset(&self, line: Line, target: i32) -> usize {
        line.start
            + self
                .line_stops(line)
                .iter()
                .min_by_key(|&&(_, x)| (x - target).abs())
                .map_or(0, |&(o, _)| o)
    }

    fn visible_rows(&self) -> usize {
        self.metrics
            .as_ref()
            .map_or(1, |m| (m.height / m.line_height).max(1) as usize)
    }

    fn reveal(&mut self) {
        if self.metrics.is_none() {
            return;
        }
        let (row, line) = self.caret_line();
        self.top = self
            .top
            .min(row)
            .max((row + 1).saturating_sub(self.visible_rows()));
        if !self.multiline
            && let Some(width) = self.metrics.as_ref().map(|metrics| metrics.width)
        {
            let x = self.x(line, self.selection.caret);
            self.left = self.left.min(x).max(x - width + 1);
        }
    }

    fn select(&mut self, offset: usize, extend: bool, hint: Option<usize>) {
        self.selection.caret = offset;
        if !extend {
            self.selection.anchor = offset;
        }
        self.row_hint = hint;
        self.reveal();
    }

    fn replace(&mut self, range: Range<usize>, inserted: &str) -> bool {
        if &self.text[range.clone()] == inserted
            || self.text.len() - range.len() + inserted.len() > self.limit
        {
            return false;
        }
        let offset = range.start;
        let end = offset + inserted.len();
        let change = Change {
            offset,
            removed: self.text[range].to_owned(),
            inserted: inserted.to_owned(),
            before: self.selection,
            after: Selection {
                anchor: end,
                caret: end,
            },
        };
        for redo in self.redo.drain(..) {
            self.history_bytes -= redo.bytes();
        }
        self.apply(&change, false);
        if self.secret {
            let mut change = change;
            wipe_change(&mut change);
            return true;
        }
        self.history_bytes += change.bytes();
        self.undo.push_back(change);
        // Retain at least the newest edit, including a whole-document replacement.
        while self.undo.len() > HISTORY_STEPS
            || (self.undo.len() > 1 && self.history_bytes > self.limit * 2)
        {
            if let Some(oldest) = self.undo.pop_front() {
                self.history_bytes -= oldest.bytes();
            }
        }
        true
    }

    /// The first rows below `row` that begin at or after `offset`, up to a
    /// screenful.
    fn rows_below(&mut self, mut row: usize, offset: usize) -> RowsBelow {
        let mut below = RowsBelow::default();
        if !self.multiline || self.metrics.is_none() {
            return below;
        }
        let mut line = self.row(row).1;
        for _ in 0..=self.visible_rows().min(KEPT_ROWS / 2) {
            if line.is_last(self.text.len()) {
                below.last = Some(row);
                break;
            }
            row += 1;
            line = self.line(line.next);
            if line.start >= offset {
                below.starts.push((row, line.start));
            }
        }
        below
    }

    /// Wraps on from row `first` after an edit until a row begins where the
    /// same one `below` the edit was `moved` to, or both texts end: from
    /// there on every row is as before.
    fn meets(
        &mut self,
        first: usize,
        below: &RowsBelow,
        moved: impl Fn(usize) -> usize,
    ) -> Option<usize> {
        let last = below.last.or(below.starts.last().map(|&(row, _)| row))?;
        let (mut row, mut line) = self.row(first);
        let mut starts = below.starts.iter().peekable();
        while row <= last {
            if line.is_last(self.text.len()) {
                return (below.last == Some(row)).then_some(row + 1);
            }
            row += 1;
            self.visit_next(row, line);
            line = self.line(line.next);
            while starts.next_if(|&&(old, _)| old < row).is_some() {}
            if starts
                .peek()
                .is_some_and(|&&(old, start)| old == row && moved(start) == line.start)
            {
                return Some(row);
            }
        }
        None
    }

    fn apply(&mut self, change: &Change, reverse: bool) {
        let (removed, inserted, selection) = if reverse {
            (&change.inserted, &change.removed, change.before)
        } else {
            (&change.removed, &change.inserted, change.after)
        };
        let start = change.offset;
        let row = self.line_at(start).0;
        let below = self.rows_below(row, start + removed.len());

        let next_len = self.text.len() - removed.len() + inserted.len();
        if self.text.capacity() < next_len {
            let capacity = (self.text.len().saturating_mul(2))
                .min(self.limit)
                .max(next_len);
            if self.secret {
                // Move to the larger buffer by hand and wipe the old one,
                // rather than letting the allocator copy and free it.
                let mut grown = String::with_capacity(capacity.max(32).min(self.limit));
                grown.push_str(&self.text);
                let mut old = std::mem::replace(&mut self.text, grown);
                crystal_sys::secret::wipe_text(&mut old);
            } else {
                self.text.reserve_exact(capacity - self.text.len());
            }
        }
        self.text
            .replace_range(start..start + removed.len(), inserted);
        if self.secret {
            // A deletion shifts bytes past the end; zero them.
            crystal_sys::secret::wipe_spare_text(&mut self.text);
        }
        // A word may now fit on the preceding visual row.
        let keep = self.checkpoints.partition_point(|&offset| offset < start);
        let later = self.checkpoints.split_off(keep.saturating_sub(1).max(1));
        for row in &mut self.kept_rows {
            if row.read > start {
                *row = KeptRow::NONE;
            }
        }
        self.caret_stops = [None, None];
        let first = row.saturating_sub(1);
        let moved = |offset: usize| offset - removed.len() + inserted.len();
        let end = self.meets(first, &below, moved);
        if end.is_some() {
            // Further down only the offsets changed.
            let known = self.checkpoints.len();
            let first = keep.saturating_sub(1).max(1);
            let later = later.into_iter().skip(known - first);
            self.checkpoints.extend(later.map(moved));
        } else {
            self.bar_rows = None;
        }
        let newlines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
        // The rows below may stay while their line numbers change.
        let end = end.filter(|_| !self.line_numbers || newlines(removed) == newlines(inserted));
        let dirty = first..end.unwrap_or(usize::MAX);
        self.dirty_rows = Some(match self.dirty_rows.take() {
            Some(old) => old.start.min(dirty.start)..old.end.max(dirty.end),
            None => dirty,
        });
        if let Some((at, n)) = self.newline_anchor
            && start < at
        {
            let end = start + removed.len();
            self.newline_anchor = Some(if end <= at {
                (
                    at - removed.len() + inserted.len(),
                    n - newlines(removed) + newlines(inserted),
                )
            } else {
                (start, n - newlines(&removed[..at - start]))
            });
        }
        self.row_hint = None;
        self.preferred_x = None;
        self.selection = selection;
        self.reveal();
    }

    fn history(&mut self, redo: bool) -> bool {
        if redo {
            let Some(change) = self.redo.pop() else {
                return false;
            };
            self.apply(&change, false);
            self.undo.push_back(change);
        } else {
            let Some(change) = self.undo.pop_back() else {
                return false;
            };
            self.apply(&change, true);
            self.redo.push(change);
        }
        true
    }

    fn horizontal(&self, right: bool, word: bool) -> usize {
        let caret = self.selection.caret;
        fn distance(mut chars: impl Iterator<Item = char>, word: bool) -> usize {
            if !word {
                return chars.next().map_or(0, char::len_utf8);
            }
            let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
            let mut chars = chars.peekable();
            let mut bytes = 0;
            while let Some(&ch) = chars.peek() {
                if is_word(ch) {
                    break;
                }
                bytes += ch.len_utf8();
                chars.next();
            }
            while let Some(&ch) = chars.peek() {
                if !is_word(ch) {
                    break;
                }
                bytes += ch.len_utf8();
                chars.next();
            }
            bytes
        }
        let bytes = if right {
            let tail = &self.text[caret..];
            if !word && tail.starts_with("\r\n") {
                2
            } else {
                distance(tail.chars(), word)
            }
        } else {
            let head = &self.text[..caret];
            if !word && head.ends_with("\r\n") {
                2
            } else {
                distance(head.chars().rev(), word)
            }
        };
        if right { caret + bytes } else { caret - bytes }
    }

    fn activity(&mut self, now: Instant) {
        self.visible = self.focused;
        self.next_blink = (self.focused && !steady_caret()).then_some(now + BLINK);
        self.stop_blink = self.next_blink.map(|_| now + Duration::from_secs(10));
    }

    fn finish(&mut self, changed: bool) -> EditResult {
        self.revision = self.revision.wrapping_add(u64::from(changed));
        self.activity(Instant::now());
        EditResult {
            redraw: true,
            changed,
        }
    }
}

/// A retained, soft-wrapping editor. The byte limit bounds document storage
/// and large undo transactions. The node shares the editor's document.
#[derive(Clone)]
pub struct TextArea(Arc<Mutex<State>>);

impl std::fmt::Debug for TextArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("TextArea");
        match self.0.try_lock() {
            Ok(state) => {
                debug.field("masked", &state.masked);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                debug.field("masked", &"<locked>");
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                debug.field("masked", &"<poisoned>");
            }
        }
        debug.finish_non_exhaustive()
    }
}

impl TextArea {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().expect("text field state poisoned")
    }
    pub fn new(text: String, byte_limit: usize) -> Self {
        Self(Arc::new(Mutex::new(State::new(text, byte_limit, true))))
    }

    pub fn with_text<T>(&self, read: impl FnOnce(&str) -> T) -> T {
        read(&self.state().text)
    }

    pub fn revision(&self) -> u64 {
        self.state().revision
    }

    /// 1-based logical `(line, column)` of the caret.
    pub fn cursor_line_col(&self) -> (usize, usize) {
        let state = self.state();
        let caret = state.selection.caret.min(state.text.len());
        let before = &state.text[..caret];
        let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let col = before[line_start..].chars().count() + 1;
        (line, col)
    }

    /// Counts lines, words, characters, and bytes in the document.
    pub fn stats(&self) -> TextStats {
        let state = self.state();
        let text = state.text.as_str();
        let lines = text.bytes().filter(|&b| b == b'\n').count() + 1;
        let words = text.split_whitespace().count();
        let chars = text.chars().count();
        TextStats {
            lines,
            words,
            chars,
            bytes: text.len(),
        }
    }

    pub fn selection_range(&self) -> Range<usize> {
        self.state().selection.range()
    }

    pub fn selected_text(&self) -> String {
        let state = self.state();
        if state.masked {
            return String::new();
        }
        let range = state.selection.range();
        state.text[range].to_owned()
    }

    pub fn set_selection(&self, start: usize, end: usize) -> Redraw {
        let mut state = self.state();
        let len = state.text.len();
        let start = state.text.floor_char_boundary(start.min(len));
        let end = state.text.floor_char_boundary(end.min(len));
        state.selection = Selection {
            anchor: start,
            caret: end,
        };
        state.row_hint = None;
        state.preferred_x = None;
        state.reveal();
        state.finish(false).redraw()
    }

    pub fn insert_text(&self, text: &str) -> EditResult {
        self.paste(text)
    }

    pub fn undo(&self) -> EditResult {
        let mut state = self.state();
        if state.history(false) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    pub fn redo(&self) -> EditResult {
        let mut state = self.state();
        if state.history(true) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.state().undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.state().redo.is_empty()
    }

    /// Finds all non-overlapping matches of `query` in the document, capped at
    /// `MAX_SEARCH_MATCHES` so search stays bounded on large documents.
    pub fn find_all(&self, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
        if query.is_empty() {
            return Vec::new();
        }
        let state = self.state();
        if state.masked || state.secret {
            return Vec::new();
        }
        find_matches_in(&state.text, query, case_sensitive)
    }

    /// Sets search match highlights drawn behind matching text.
    pub fn set_highlights(&self, ranges: Vec<Range<usize>>, active: Option<usize>) {
        let mut state = self.state();
        if state.highlights != ranges || state.active_highlight != active {
            state.highlights = ranges;
            state.active_highlight = active;
            state.highlight_version = state.highlight_version.wrapping_add(1);
        }
    }

    pub fn clear_highlights(&self) {
        self.set_highlights(Vec::new(), None);
    }

    /// Replaces `range` with `replacement` as a single undoable edit.
    pub fn replace_range(&self, range: Range<usize>, replacement: &str) -> EditResult {
        let mut state = self.state();
        let len = state.text.len();
        let start = state.text.floor_char_boundary(range.start.min(len));
        let end = state
            .text
            .floor_char_boundary(range.end.min(len).max(start));
        if state.replace(start..end, replacement) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    /// Replaces all matches of `query` with `replacement` in a single undoable
    /// transaction. Returns `(replacement_count, EditResult)`.
    pub fn replace_all(
        &self,
        query: &str,
        replacement: &str,
        case_sensitive: bool,
    ) -> (usize, EditResult) {
        if query.is_empty() {
            return (0, EditResult::default());
        }
        let mut state = self.state();
        if state.masked || state.secret {
            return (0, EditResult::default());
        }
        let matches = find_matches_in(&state.text, query, case_sensitive);
        let (Some(first_match), Some(last_match)) = (matches.first(), matches.last()) else {
            return (0, EditResult::default());
        };
        let first = first_match.start;
        let last = last_match.end;
        let mut rebuilt = String::new();
        let mut cursor = first;
        for m in &matches {
            rebuilt.push_str(&state.text[cursor..m.start]);
            rebuilt.push_str(replacement);
            cursor = m.end;
        }
        if state.replace(first..last, &rebuilt) {
            (matches.len(), state.finish(true))
        } else {
            (0, EditResult::default())
        }
    }

    pub fn set_line_numbers(&self, enabled: bool) {
        let mut state = self.state();
        if state.line_numbers != enabled {
            state.line_numbers = enabled;
            state.metrics = None;
            state.rewrap();
            state.highlight_version = state.highlight_version.wrapping_add(1);
        }
    }

    pub fn line_numbers(&self) -> bool {
        self.state().line_numbers
    }

    /// Moves the caret to the start of the given 1-based logical line and
    /// reveals it in the viewport.
    pub fn goto_line(&self, line_1_based: usize) -> Redraw {
        let mut state = self.state();
        let target = line_1_based.saturating_sub(1);
        let mut offset = 0;
        let mut current = 0;
        for (idx, b) in state.text.bytes().enumerate() {
            if current == target {
                break;
            }
            if b == b'\n' {
                current += 1;
                offset = idx + 1;
            }
        }
        state.select(offset, false, None);
        state.finish(false).redraw()
    }

    /// Duplicates the current selection, or the current logical line below
    /// itself when nothing is selected (Notepad++ `Ctrl+D`).
    pub fn duplicate_line_or_selection(&self) -> EditResult {
        let mut state = self.state();
        if !state.multiline || state.masked {
            return EditResult::default();
        }
        let range = state.selection.range();
        if !range.is_empty() {
            let copy = state.text[range.clone()].to_owned();
            if state.replace(range.end..range.end, &copy) {
                return state.finish(true);
            }
            return EditResult::default();
        }
        let caret = state.selection.caret.min(state.text.len());
        let line_start = state.text[..caret].rfind('\n').map_or(0, |i| i + 1);
        let line_end = state.text[line_start..]
            .find('\n')
            .map_or(state.text.len(), |i| line_start + i);
        let mut inserted = String::with_capacity(line_end - line_start + 1);
        inserted.push('\n');
        inserted.push_str(&state.text[line_start..line_end]);
        if state.replace(line_end..line_end, &inserted) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    /// Toggles a Markdown task checkbox (`- [ ] ` / `- [x] `) on the current
    /// logical line as an undoable edit.
    pub fn toggle_checkbox_on_current_line(&self) -> EditResult {
        let mut state = self.state();
        if !state.multiline || state.masked {
            return EditResult::default();
        }
        let caret = state.selection.caret.min(state.text.len());
        let line_start = state.text[..caret].rfind('\n').map_or(0, |i| i + 1);
        let line_end = state.text[line_start..]
            .find('\n')
            .map_or(state.text.len(), |i| line_start + i);
        let line = &state.text[line_start..line_end];
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let rest = &line[indent..];
        let prefix_start = line_start + indent;
        let (replace_range, inserted): (Range<usize>, &str) = if rest.starts_with("- [ ] ") {
            (prefix_start..prefix_start + 6, "- [x] ")
        } else if rest.starts_with("- [x] ") || rest.starts_with("- [X] ") {
            (prefix_start..prefix_start + 6, "- [ ] ")
        } else if rest.starts_with("- [ ]") && rest.len() == 5 {
            (prefix_start..prefix_start + 5, "- [x] ")
        } else if (rest.starts_with("- [x]") || rest.starts_with("- [X]")) && rest.len() == 5 {
            (prefix_start..prefix_start + 5, "- [ ] ")
        } else if rest.starts_with("- ") || rest.starts_with("* ") {
            (prefix_start..prefix_start + 2, "- [ ] ")
        } else {
            (prefix_start..prefix_start, "- [ ] ")
        };
        if state.replace(replace_range, inserted) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    pub fn node<Msg: Clone>(
        &self,
        press: fn(Point) -> Msg,
        drag: fn(Point) -> Msg,
        up: Msg,
        down: Msg,
    ) -> Node<Msg> {
        self.paint_node()
            .on_scroll(up, down)
            .on_pointer_down(press)
            .on_pointer_drag(drag)
    }

    fn paint_node<Msg: Clone>(&self) -> Node<Msg> {
        let mut state = self.state();
        let selection = state.selection.range();
        let caret_row = state.caret_line().0;
        let number_row = state.line_numbers.then(|| {
            let before = &state.text.as_bytes()[..state.selection.caret];
            let start = before
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |at| at + 1);
            state.line_at(start).0
        });
        let selection_rows = (!selection.is_empty())
            .then(|| state.line_at(selection.start).0..=state.line_at(selection.end - 1).0);
        Node::custom(Arc::new(EditorPaint {
            editor: self.clone(),
            revision: state.revision,
            highlight_version: state.highlight_version,
            visible: state.visible,
            selection: state.selection,
            selection_rows,
            caret_row,
            number_row,
            viewport: (state.top, state.left),
            preedit_version: state.preedit_version,
        }))
        .fill_width()
        .fill_height()
        .glass(WidgetGlass::Read)
    }

    /// [`Self::node`] with every pointer event wrapped by one message:
    /// presses and drags carry their node-local point, and over a
    /// multi-line editor the wheel scrolls three rows. A single-line
    /// field leaves the wheel to what holds it.
    pub fn node_with<Msg: Clone>(&self, msg: fn(EditorPointer) -> Msg) -> Node<Msg> {
        let multiline = self.state().multiline;
        let node = self.paint_node().on_editor_pointer(msg);
        if multiline {
            node.on_scroll(
                msg(EditorPointer::Scroll(-3)),
                msg(EditorPointer::Scroll(3)),
            )
        } else {
            node
        }
    }

    /// [`Self::node`] with an auto-hiding overlay scrollbar on the trailing
    /// edge. The thumb appears while the view scrolls (wheel, caret, or
    /// scrubbing) and fades out after, so an idle editor costs nothing.
    pub fn scrolling_node<Msg: Clone>(
        &self,
        press: fn(Point) -> Msg,
        drag: fn(Point) -> Msg,
        up: Msg,
        down: Msg,
        scroll_to: fn(f32) -> Msg,
    ) -> Node<Msg> {
        let editor = self.node(press, drag, up.clone(), down.clone());
        let bar = {
            let mut state = self.state();
            if state.multiline && state.metrics.is_some() {
                if state.top != state.bar_top {
                    state.bar_top = state.top;
                    state.bar_activity += 1;
                }
                // A hidden thumb is never painted, so its extent may go
                // stale until the next scroll recounts it.
                let rows = if state.bar_activity > 0 {
                    state.total_rows()
                } else {
                    0
                };
                Scrollbar::vertical(state.top as f32, state.visible_rows() as f32, rows as f32)
                    .activity(state.bar_activity)
            } else {
                Scrollbar::vertical(0.0, 0.0, 0.0)
            }
        };
        let bar = Node::scrollbar(bar.on_scroll_to(scroll_to))
            .align_self(Align::End)
            .fill_height();
        Node::stack(Stack::new(vec![editor, bar]))
            .fill_width()
            .fill_height()
            .on_scroll(up, down)
    }

    pub fn pointer(&self, event: EditorPointer, extend: bool) -> Redraw {
        let mut state = self.state();
        let Some(m) = &state.metrics else {
            return Redraw::None;
        };
        match event {
            EditorPointer::Scroll(rows) if state.multiline => {
                let target = state.top.saturating_add_signed(rows as isize);
                let last_visible = target + state.visible_rows() - 1;
                let (end, _) = state.row(last_visible);
                state.top = target.min((end + 1).saturating_sub(state.visible_rows()));
            }
            EditorPointer::Scroll(_) => return Redraw::None,
            EditorPointer::ScrollTo(fraction) if state.multiline => {
                let max_top = state.total_rows().saturating_sub(state.visible_rows());
                let target = (fraction.clamp(0.0, 1.0) * max_top as f32).round() as usize;
                if target == state.top {
                    return Redraw::None;
                }
                state.top = target;
            }
            EditorPointer::ScrollTo(_) => return Redraw::None,
            EditorPointer::Press(p) | EditorPointer::Drag(p) => {
                let x = m.scale.to_physical_i32(p.x) - m.inset.0 + state.left;
                let y = m.scale.to_physical_i32(p.y) - m.inset.1;
                let row = state
                    .top
                    .saturating_add_signed(y.div_euclid(m.line_height) as isize);
                let (row, line) = state.row(row);
                let offset = state.offset(line, x);
                state.preferred_x = None;
                let is_double = if matches!(event, EditorPointer::Press(_)) && !extend {
                    let now = Instant::now();
                    let matched = state.last_press.is_some_and(|(at, prev)| {
                        now.duration_since(at) <= double_click_duration()
                            && (p.x - prev.x).hypot(p.y - prev.y) <= DOUBLE_CLICK_SLOP_PX
                    });
                    state.last_press = if matched { None } else { Some((now, p)) };
                    matched
                } else {
                    if matches!(event, EditorPointer::Drag(_)) {
                        state.last_press = None;
                    }
                    false
                };
                if is_double && !state.masked {
                    let (start, end) = word_bounds(&state.text, offset);
                    state.selection.anchor = start;
                    state.select(end, true, None);
                } else {
                    state.select(
                        offset,
                        extend || matches!(event, EditorPointer::Drag(_)),
                        Some(row),
                    );
                }
            }
        }
        state.finish(false).redraw()
    }

    pub fn paste(&self, text: &str) -> EditResult {
        let mut state = self.state();
        if text.len() > state.limit {
            return EditResult::default();
        }
        let text = if state.multiline {
            text
        } else {
            text.split(['\r', '\n']).next().unwrap_or_default()
        };
        let range = state.selection.range();
        if state.replace(range, text) {
            state.finish(true)
        } else {
            EditResult::default()
        }
    }

    pub fn key(&self, key: &KeyEvent, cx: &mut UpdateCx) -> EditResult {
        let mut state = self.state();
        if !key.pressed || key.modifiers.alt || key.modifiers.super_key {
            return EditResult::default();
        }
        let ctrl = key.modifiers.ctrl;
        let shift = key.modifiers.shift;
        let range = state.selection.range();
        let caret = state.selection.caret;
        let mut changed = false;
        let mut vertical = false;
        let letter = if ctrl { key.shortcut } else { None };
        match key.key {
            _ if letter == Some('a') => {
                state.selection.anchor = 0;
                let end = state.text.len();
                state.select(end, true, None);
            }
            _ if matches!(letter, Some('c' | 'x')) => {
                if range.is_empty() || state.masked {
                    return EditResult::default();
                }
                cx.set_clipboard(&state.text[range.clone()]);
                if letter == Some('x') {
                    changed = state.replace(range, "");
                }
            }
            _ if letter == Some('v') => cx.request_clipboard(),
            _ if letter == Some('z') => changed = state.history(shift),
            _ if letter == Some('y') => changed = state.history(true),
            Key::Left | Key::Right => {
                let right = key.key == Key::Right;
                let offset = if !shift && !range.is_empty() {
                    if right { range.end } else { range.start }
                } else {
                    state.horizontal(right, ctrl)
                };
                state.select(offset, shift, None);
            }
            Key::Home | Key::End => {
                let (row, line) = state.caret_line();
                let end = key.key == Key::End;
                let offset = match (ctrl, end) {
                    (true, false) => 0,
                    (true, true) => state.text.len(),
                    (false, false) => line.start,
                    (false, true) => line.end,
                };
                state.select(offset, shift, (!ctrl).then_some(row));
            }
            Key::Up | Key::Down | Key::PageUp | Key::PageDown if state.multiline => {
                let (row, line) = state.caret_line();
                let x = state.preferred_x.unwrap_or_else(|| state.x(line, caret));
                let page = state.visible_rows();
                let target = match key.key {
                    Key::Up => row.saturating_sub(1),
                    Key::Down => row + 1,
                    Key::PageUp => row.saturating_sub(page),
                    _ => row + page,
                };
                let (row, line) = state.row(target);
                let offset = state.offset(line, x);
                state.select(offset, shift, Some(row));
                state.preferred_x = Some(x);
                vertical = true;
            }
            Key::Backspace | Key::Delete => {
                let range = if range.is_empty() {
                    let other = state.horizontal(key.key == Key::Delete, ctrl);
                    caret.min(other)..caret.max(other)
                } else {
                    range
                };
                changed = state.replace(range, "");
            }
            _ if !ctrl => {
                let ch = match key.key {
                    Key::Enter if state.multiline => '\n',
                    Key::Tab if state.multiline => '\t',
                    _ => match key.text {
                        Some(ch) if !ch.is_control() => ch,
                        _ => return EditResult::default(),
                    },
                };
                changed = state.replace(range, ch.encode_utf8(&mut [0; 4]));
                if state.focused {
                    *input_field_lock() = Some(Arc::downgrade(&self.0));
                }
            }
            _ => return EditResult::default(),
        }
        if !vertical {
            state.preferred_x = None;
        }
        state.finish(changed)
    }

    pub fn set_focus(&self, focused: bool) {
        {
            let mut field = input_field_lock();
            let this = Arc::downgrade(&self.0);
            if focused {
                *field = Some(this);
            } else if field.as_ref().is_some_and(|f| f.ptr_eq(&this)) {
                *field = None;
            }
        }
        let mut state = self.state();
        if !focused && state.preedit.take().is_some() {
            state.preedit_version += 1;
        }
        if state.focused != focused {
            state.focused = focused;
            state.activity(Instant::now());
        }
    }

    /// What the input method needs to know about this field: a key that
    /// changes with its text, caret, or place, whether it is masked (a
    /// password) or multiline, and the caret in surface coordinates.
    pub(crate) fn input_state(&self) -> FieldInput {
        let state = self.state();
        FieldInput {
            revision: state.revision,
            selection: (state.selection.anchor, state.selection.caret),
            masked: state.masked || state.secret,
            multiline: state.multiline,
            caret: state.caret_surface,
        }
    }

    /// Up to `max` bytes around the caret, with the caret and anchor as
    /// offsets into them.
    pub(crate) fn surrounding(&self, max: usize) -> (String, u32, u32) {
        let state = self.state();
        let text = state.text.as_str();
        let caret = text.floor_char_boundary(state.selection.caret.min(text.len()));
        let anchor = text.floor_char_boundary(state.selection.anchor.min(text.len()));
        let (start, end) = caret_window(text, caret, max);
        let local = |at: usize| (at.clamp(start, end) - start) as u32;
        (text[start..end].to_owned(), local(caret), local(anchor))
    }

    /// The characters in `before` bytes behind the caret and `after`
    /// bytes after it (the input method deletes by bytes, keys by
    /// characters).
    pub(crate) fn chars_around(&self, before: usize, after: usize) -> (usize, usize) {
        let state = self.state();
        let text = state.text.as_str();
        let caret = text.floor_char_boundary(state.selection.caret.min(text.len()));
        let start = text.floor_char_boundary(caret.saturating_sub(before));
        let end = text.ceil_char_boundary((caret + after).min(text.len()));
        (
            text[start..caret].chars().count(),
            text[caret..end].chars().count(),
        )
    }

    /// Shows composed text at the caret (`None` clears it). Returns
    /// whether it changed.
    pub(crate) fn set_preedit(&self, preedit: Option<(String, Option<usize>)>) -> bool {
        let mut state = self.state();
        let preedit =
            preedit.filter(|(text, _)| !text.is_empty() && !state.masked && !state.secret);
        if state.preedit == preedit {
            return false;
        }
        state.preedit = preedit;
        state.preedit_version += 1;
        true
    }

    /// When the caret next blinks. The runner ticks the focused field
    /// itself; apps need not.
    pub fn deadline(&self) -> Option<Instant> {
        self.state().next_blink
    }

    pub fn tick(&self, now: Instant) -> Redraw {
        let mut state = self.state();
        if state.next_blink.is_none_or(|next| now < next) {
            return Redraw::None;
        }
        let was_visible = state.visible;
        if state.stop_blink.is_some_and(|stop| now >= stop) {
            state.next_blink = None;
            state.visible = state.focused;
        } else {
            state.visible = !state.visible;
            state.next_blink = state.stop_blink.map(|stop| (now + BLINK).min(stop));
        }
        if state.visible == was_visible {
            Redraw::None
        } else {
            Redraw::View
        }
    }
}

/// Single-line variant of the shared editing widget.
pub struct TextField(TextArea);

impl std::fmt::Debug for TextField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("TextField");
        match self.0.0.try_lock() {
            Ok(state) => {
                debug.field("masked", &state.masked);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                debug.field("masked", &"<locked>");
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                debug.field("masked", &"<poisoned>");
            }
        }
        debug.finish_non_exhaustive()
    }
}

impl TextField {
    pub fn new(text: String) -> Self {
        let end = text.floor_char_boundary(4096.min(text.len()));
        let text = text[..end]
            .split(['\r', '\n'])
            .next()
            .unwrap_or_default()
            .to_owned();
        Self(TextArea(Arc::new(Mutex::new(State::new(
            text, 4096, false,
        )))))
    }

    /// A field that shows bullets instead of its text and cannot be copied
    /// from. It keeps no undo history and takes no composed text (also
    /// while [shown](Self::set_masked)), and zeroes every buffer it frees:
    /// on edits, on [`take_secret`](Self::take_secret), and when dropped.
    pub fn password() -> Self {
        let field = Self::new(String::new());
        {
            let mut state = field.0.state();
            state.masked = true;
            state.caret_stops = [None, None];
            state.secret = true;
        }
        field
    }

    /// Lowers the byte limit (at most 4096), cutting the text to fit.
    pub fn with_limit(self, byte_limit: usize) -> Self {
        {
            let mut state = self.0.state();
            state.limit = byte_limit.min(state.limit);
            if state.text.len() > state.limit {
                let end = state.text.floor_char_boundary(state.limit);
                state.text.truncate(end);
                if state.secret {
                    crystal_sys::secret::wipe_spare_text(&mut state.text);
                }
                state.selection = Selection::default();
                state.newline_anchor = None;
                state.rewrap();
            }
        }
        self
    }

    /// Toggles bullet masking (for a password show/hide button).
    pub fn set_masked(&self, masked: bool) {
        let mut state = self.0.state();
        if state.masked != masked {
            state.masked = masked;
            state.caret_stops = [None, None];
            state.revision = state.revision.wrapping_add(1);
        }
    }

    /// Whether the field currently masks characters as bullets.
    pub fn is_masked(&self) -> bool {
        self.0.state().masked
    }

    /// Takes the text out, leaving the field empty. For a password field
    /// prefer [`take_secret`](Self::take_secret), which zeroes the text when
    /// it is dropped.
    pub fn take_text(&self) -> String {
        let mut guard = self.0.state();
        let state = &mut *guard;
        if state.masked || state.secret {
            for change in state.undo.iter_mut().chain(state.redo.iter_mut()) {
                wipe_change(change);
            }
        }
        state.undo.clear();
        state.redo.clear();
        state.history_bytes = 0;
        state.selection = Selection::default();
        state.rewrap();
        state.newline_anchor = None;
        state.revision = state.revision.wrapping_add(1);
        std::mem::take(&mut state.text)
    }

    /// Takes the text out as a [`SecretString`] without copying it, leaving
    /// the field empty. The secret zeroes its bytes when dropped.
    pub fn take_secret(&self) -> SecretString {
        SecretString::new(self.take_text())
    }
}

/// Zeroes both texts of an undo step.
fn wipe_change(change: &mut Change) {
    crystal_sys::secret::wipe_text(&mut change.removed);
    crystal_sys::secret::wipe_text(&mut change.inserted);
}

impl Drop for State {
    fn drop(&mut self) {
        if self.masked || self.secret {
            // Overwrite secrets, spare capacity included, before the
            // allocator reuses the memory.
            crystal_sys::secret::wipe_text(&mut self.text);
            for change in self.undo.iter_mut().chain(self.redo.iter_mut()) {
                wipe_change(change);
            }
            if let Some((preedit, _)) = &mut self.preedit {
                crystal_sys::secret::wipe_text(preedit);
            }
        }
    }
}

impl std::ops::Deref for TextField {
    type Target = TextArea;

    fn deref(&self) -> &TextArea {
        &self.0
    }
}

/// What the accessibility export may know about an editor node.
pub(crate) struct EditorSemantics {
    pub multiline: bool,
    pub masked: bool,
    pub focused: bool,
    /// The text, or for text longer than `max` bytes the `max` bytes around
    /// the caret, on character boundaries. Always `None` for masked editors
    /// and when the caller did not ask for it.
    pub value: Option<String>,
    /// The anchor and caret as byte offsets into `value` (clamped to it).
    /// `None` whenever `value` is.
    pub selection: Option<(usize, usize)>,
    /// `value` is not the whole text.
    pub cut: bool,
}

/// Whether `widget` is a masked editor node (a password [`TextField`]).
pub(crate) fn editor_masked(widget: &dyn CustomWidget) -> bool {
    widget
        .as_any()
        .downcast_ref::<EditorPaint>()
        .and_then(|paint| {
            let state = paint.editor.0.lock().ok()?;
            Some(state.masked || state.secret)
        })
        .unwrap_or(false)
}

/// Describes `widget` when it is a [`TextArea`] or [`TextField`] node. The
/// masked flag is read under the same lock as the text, and a masked
/// editor's text is never copied.
/// Whether `widget` paints the text field that has the keyboard: the only
/// editor an accessibility `set_value` may type into.
pub(crate) fn is_input_field(widget: &dyn CustomWidget) -> bool {
    let Some(paint) = widget.as_any().downcast_ref::<EditorPaint>() else {
        return false;
    };
    input_field().is_some_and(|field| Arc::ptr_eq(&field.0, &paint.editor.0))
}

pub(crate) fn editor_semantics(
    widget: &dyn CustomWidget,
    read_value: bool,
    max: usize,
) -> Option<EditorSemantics> {
    let paint = widget.as_any().downcast_ref::<EditorPaint>()?;
    let state = paint.editor.0.lock().ok()?;
    let mut cut = false;
    let mut selection = None;
    let masked = state.masked || state.secret;
    let value = (read_value && !masked).then(|| {
        let text = state.text.as_str();
        let caret = text.floor_char_boundary(state.selection.caret.min(text.len()));
        let anchor = text.floor_char_boundary(state.selection.anchor.min(text.len()));
        let (start, end) = caret_window(text, caret, max);
        cut = end - start < text.len();
        let local = |at: usize| at.clamp(start, end) - start;
        selection = Some((local(anchor), local(caret)));
        text[start..end].to_owned()
    });
    Some(EditorSemantics {
        multiline: state.multiline,
        masked,
        focused: state.focused,
        value,
        selection,
        cut,
    })
}

/// The byte range of at most `max` bytes of `text` around `caret`, on
/// character boundaries: the whole text when it fits, else a window that
/// starts at a line start where one is near, so a reader hears whole lines.
fn caret_window(text: &str, caret: usize, max: usize) -> (usize, usize) {
    if text.len() <= max {
        return (0, text.len());
    }
    let mut start = text.floor_char_boundary(caret.saturating_sub(max / 2));
    if let Some(line) = text[start..caret].find('\n') {
        start += line + 1;
    }
    let mut end = text.floor_char_boundary((start + max).min(text.len()));
    if end == text.len() {
        start = text.ceil_char_boundary(text.len() - max);
        end = text.len();
    }
    (start, end)
}

#[cfg(test)]
#[test]
fn caret_windows_stay_on_boundaries_and_hold_the_caret() {
    assert_eq!(caret_window("short", 2, 10), (0, 5));
    let text = format!("{}\n{}", "a".repeat(30), "é".repeat(30));
    for caret in [0, 10, 31, 40, text.len()] {
        let caret = text.floor_char_boundary(caret);
        let (start, end) = caret_window(&text, caret, 16);
        assert!(
            end - start <= 16 && start <= caret && caret <= end,
            "{caret}"
        );
        assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
    }
    // Near a line start the window begins on it.
    assert_eq!(caret_window(&text, 33, 16).0, 31);
}

#[derive(Debug)]
struct EditorPaint {
    editor: TextArea,
    revision: u64,
    highlight_version: u64,
    visible: bool,
    selection: Selection,
    selection_rows: Option<std::ops::RangeInclusive<usize>>,
    caret_row: usize,
    /// The row with the number of the caret's line, which stands out.
    number_row: Option<usize>,
    viewport: (usize, i32),
    preedit_version: u64,
}

impl CustomWidget for EditorPaint {
    fn tag(&self) -> u64 {
        0x424552594c
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, rect: Rect) -> CustomDiff {
        let Some(next) = next.as_any().downcast_ref::<Self>() else {
            return CustomDiff::Layout;
        };
        let bounds = Rect::new(0.0, 0.0, rect.width, rect.height);
        if !Arc::ptr_eq(&self.editor.0, &next.editor.0)
            || self.highlight_version != next.highlight_version
        {
            return CustomDiff::PaintAll;
        }
        let state = next.editor.state();
        let Some(m) = &state.metrics else {
            return CustomDiff::PaintAll;
        };
        let (top, left) = state.painted;
        if left != next.viewport.1 {
            return CustomDiff::PaintAll;
        }
        let caret_moved =
            self.selection.caret != next.selection.caret || self.caret_row != next.caret_row;
        let mut damage = Vec::new();
        let y = |row: usize| {
            m.scale.to_logical_f32(
                (m.inset.1 + (row as i32 - next.viewport.0 as i32) * m.line_height) as f32,
            )
        };
        let mut damage_rows = |start, end: Option<usize>| {
            let top = y(start);
            let bottom = end.map_or(rect.height, y);
            if let Some(rect) = bounds.intersect(Rect::new(0.0, top, rect.width, bottom - top)) {
                damage.push(rect);
            }
        };
        if self.revision != next.revision {
            let dirty = state.dirty_rows.clone();
            let dirty = dirty.unwrap_or(next.viewport.0..usize::MAX);
            damage_rows(
                dirty.start,
                Some(dirty.end).filter(|&end| end != usize::MAX),
            );
        }
        if self.revision != next.revision
            || self.selection != next.selection
            || self.selection_rows != next.selection_rows
        {
            for rows in [&self.selection_rows, &next.selection_rows]
                .into_iter()
                .flatten()
            {
                damage_rows(*rows.start(), Some(*rows.end() + 1));
            }
        }
        if self.number_row != next.number_row {
            for row in [self.number_row, next.number_row].into_iter().flatten() {
                damage_rows(row, Some(row + 1));
            }
        }
        if caret_moved || self.preedit_version != next.preedit_version {
            damage_rows(self.caret_row, Some(self.caret_row + 1));
            damage_rows(next.caret_row, Some(next.caret_row + 1));
        } else if self.visible != next.visible
            && let Some(caret) = state.caret_rect
        {
            damage.push(caret);
        }
        if top != next.viewport.0 {
            // The rows scrolled.
            let full = m.scale.to_physical_rect(rect);
            let area = crystal_renderer::Rect {
                y: full.y + m.inset.1,
                height: m.height as u32,
                ..full
            };
            let rows = top as i64 - next.viewport.0 as i64;
            let by = rows * i64::from(m.line_height);
            if by.abs() >= i64::from(area.height) {
                return CustomDiff::PaintAll;
            }
            // Some letters reach into the row next to theirs.
            let reach = m.line_height / 2;
            let height = by.unsigned_abs() as i32 + reach;
            let shown = crystal_renderer::Rect {
                y: if by > 0 {
                    area.y
                } else {
                    area.y + area.height as i32 - height
                },
                height: height as u32,
                ..area
            };
            let mut changed = vec![shown];
            changed.extend(damage.iter().map(|part| {
                m.scale.to_physical_rect(Rect::new(
                    rect.x + part.x,
                    rect.y + part.y,
                    part.width,
                    part.height,
                ))
            }));
            return CustomDiff::Moved(Moved {
                area,
                by: (0, by as i32),
                changed,
                damage: bounds,
            });
        }
        if damage.is_empty() {
            CustomDiff::None
        } else {
            CustomDiff::Damage(damage)
        }
    }

    fn measure(
        &self,
        constraints: Constraints,
        _: Scale,
        _: Breakpoint,
        _: &TextEngine,
        _: &Theme,
    ) -> Size {
        constraints.constrain(Size::new(160.0, 34.0))
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _: Breakpoint,
        _: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        _: &mut IconCache,
    ) {
        let mut state = self.editor.state();
        // Coalesced input may change state while the current tree waits for
        // presentation. Build geometry only for the current viewport.
        state.dirty_rows = None;
        let full = scale.to_physical_rect(rect);
        let size = scale.to_physical_u32(13.5 * theme.text_scale()).max(1) as u16;
        let line_height = scale.to_physical_i32(21.6 * theme.text_scale()).max(1);
        let gutter = if state.multiline && state.line_numbers {
            scale.to_physical_i32(46.0 * theme.text_scale().clamp(0.85, 1.4))
        } else {
            0
        };
        let (left_inset, right_inset, top_inset) = if state.multiline {
            if gutter > 0 {
                (
                    gutter + scale.to_physical_i32(14.0),
                    scale.to_physical_i32(20.0),
                    scale.to_physical_i32(16.0),
                )
            } else {
                let h = scale.to_physical_i32(20.0);
                (h, h, scale.to_physical_i32(16.0))
            }
        } else {
            let h = scale.to_physical_i32(8.0);
            (h, h, scale.to_physical_i32(6.0))
        };
        let inset = (left_inset, top_inset);
        let width = (full.width as i32 - left_inset - right_inset).max(1);
        let height = (full.height as i32 - 2 * top_inset).max(1);
        if state.metrics.as_ref().is_none_or(|m| {
            m.width != width
                || m.height != height
                || m.size != size
                || m.scale != scale
                || m.inset != inset
        }) {
            state.metrics = Some(Metrics {
                font: text.font().ui_measure(),
                scale,
                size,
                line_height,
                width,
                height,
                inset,
            });
            state.rewrap();
            state.row_hint = None;
            state.reveal();
        }
        let area = crystal_renderer::Rect {
            x: full.x + inset.0,
            y: full.y + inset.1,
            width: (width + 1) as u32,
            height: height as u32,
        };
        let clip = canvas.clip();
        let paint_bounds = if gutter > 0 {
            crystal_renderer::Rect {
                x: full.x,
                y: full.y,
                width: full.width,
                height: full.height,
            }
        } else {
            area
        };
        let Some(visible_bounds) = clip.intersect(paint_bounds) else {
            return;
        };
        if gutter > 0 {
            canvas.set_clip(visible_bounds);
            canvas.blend(
                crystal_renderer::Rect {
                    x: full.x + gutter,
                    y: full.y,
                    width: 1,
                    height: full.height,
                },
                theme.tokens().edge,
            );
        }
        let caret = state.selection.caret;
        let selection = state.selection.range();
        let (caret_row, caret_line) = state.caret_line();
        let top = state.top;
        state.painted = (top, state.left);
        let x = area.x - state.left;
        let caret_x = x + state.x(caret_line, caret);
        let caret_y = area.y + (caret_row as i32 - top as i32) * line_height;
        let caret_px = crystal_renderer::Rect {
            x: caret_x,
            y: caret_y,
            width: 1,
            height: line_height as u32,
        };
        state.caret_rect = caret_px.intersect(area).map(|r| {
            let logical = |v| scale.to_logical_f32(v as f32);
            Rect::new(
                logical(r.x - full.x),
                logical(r.y - full.y),
                logical(r.width as i32),
                logical(r.height as i32),
            )
        });
        state.caret_surface = state
            .caret_rect
            .map(|r| Rect::new(rect.x + r.x, rect.y + r.y, r.width, r.height));
        let first_y = visible_bounds.y.max(area.y);
        let first = top + ((first_y - area.y) / line_height) as usize;
        let (mut row, mut line) = state.row(first);
        let mut logical_line = if gutter > 0 {
            state.newlines_before(line.start) + 1
        } else {
            1
        };
        let num_size = scale.to_physical_u32(11.5 * theme.text_scale()).max(1) as u16;
        let gutter_pad = scale.to_physical_i32(8.0);
        let text_clip = clip.intersect(area);
        let gutter_clip = (gutter > 0)
            .then(|| {
                clip.intersect(crystal_renderer::Rect {
                    x: full.x,
                    y: area.y,
                    width: gutter as u32,
                    height: area.height,
                })
            })
            .flatten();
        loop {
            let y = area.y + (row - top) as i32 * line_height;
            if y >= visible_bounds.y + visible_bounds.height as i32 {
                break;
            }
            let is_logical_start =
                line.start == 0 || state.text.as_bytes()[line.start - 1] == b'\n';
            if is_logical_start && let Some(gclip) = gutter_clip {
                canvas.set_clip(gclip);
                let num_str = logical_line.to_string();
                let run = text
                    .font()
                    .layout_with_options(&num_str, FontFace::Ui, num_size, true);
                let num_x = (full.x + gutter - gutter_pad - run.width).max(full.x + 2);
                // The caret is on this logical line when no newline lies
                // between them; the scan stops at the first one.
                let caret_here = caret >= line.start
                    && !state.text.as_bytes()[line.start..caret.min(state.text.len())]
                        .contains(&b'\n');
                let color = if caret_here {
                    theme.tokens().text
                } else {
                    theme.tokens().text_3
                };
                text.font_mut().draw_run(
                    canvas,
                    num_x,
                    y + ((line_height - run.line_height) / 2).max(0),
                    &run,
                    color,
                );
            }
            if let Some(tclip) = text_clip {
                canvas.set_clip(tclip);
                if !state.highlights.is_empty() {
                    let first_hl = state.highlights.partition_point(|r| r.end <= line.start);
                    for index in first_hl..state.highlights.len() {
                        let hl = state.highlights[index].clone();
                        if hl.start >= line.next {
                            break;
                        }
                        let (a, b) = (state.x(line, hl.start), state.x(line, hl.end));
                        let (start, end) = (a.min(b), a.max(b));
                        if end > start {
                            let is_active = state.active_highlight == Some(index);
                            let alpha = if is_active { 0.55 } else { 0.25 };
                            canvas.blend(
                                crystal_renderer::Rect {
                                    x: x + start,
                                    y,
                                    width: (end - start) as u32,
                                    height: line_height as u32,
                                },
                                with_alpha_factor(theme.tokens().warn, alpha),
                            );
                        }
                    }
                }
                if selection.start < line.next && selection.end > line.start {
                    let (a, b) = if selection.start <= line.start && selection.end >= line.end {
                        state.line_ends(line)
                    } else {
                        (state.x(line, selection.start), state.x(line, selection.end))
                    };
                    let (start, mut end) = (a.min(b), a.max(b));
                    if line.next > line.end && selection.end > line.end {
                        end += 4;
                    }
                    canvas.blend(
                        crystal_renderer::Rect {
                            x: x + start,
                            y,
                            width: (end - start).max(0) as u32,
                            height: line_height as u32,
                        },
                        with_alpha_factor(theme.tokens().accent, 0.30),
                    );
                }
                let line_text = state.shown(line.start..line.end);
                let line_text = if line_text.contains('\t') {
                    std::borrow::Cow::Owned(line_text.replace('\t', "    "))
                } else {
                    line_text
                };
                let run = text
                    .font()
                    .layout_with_options(&line_text, FontFace::Ui, size, false);
                text.font_mut().draw_run(
                    canvas,
                    x,
                    y + ((line_height - run.line_height) / 2).max(0),
                    &run,
                    theme.tokens().text,
                );
            }
            if line.is_last(state.text.len()) {
                break;
            }
            if gutter > 0 && line.next > line.end {
                logical_line += 1;
            }
            row += 1;
            state.visit_next(row, line);
            line = state.line(line.next);
        }
        let preedit = state.preedit.clone().filter(|_| state.focused);
        if let (Some((composed, cursor)), Some(tclip)) = (preedit, text_clip) {
            // Composed text sits over the line at the caret, underlined,
            // with its own cursor.
            canvas.set_clip(tclip);
            let run = text
                .font()
                .layout_with_options(&composed, FontFace::Ui, size, false);
            canvas.blend(
                crystal_renderer::Rect {
                    x: caret_x,
                    y: caret_y,
                    width: run.width.max(1) as u32,
                    height: line_height as u32,
                },
                theme.tokens().window | 0xff00_0000,
            );
            text.font_mut().draw_run(
                canvas,
                caret_x,
                caret_y + ((line_height - run.line_height) / 2).max(0),
                &run,
                theme.tokens().text,
            );
            let underline = scale.to_physical_i32(1.0).max(1);
            canvas.blend(
                crystal_renderer::Rect {
                    x: caret_x,
                    y: caret_y + line_height - underline,
                    width: run.width.max(1) as u32,
                    height: underline as u32,
                },
                theme.tokens().accent,
            );
            if let Some(cursor) = cursor.filter(|&c| composed.is_char_boundary(c)) {
                let offset = text
                    .font()
                    .layout_with_options(&composed[..cursor], FontFace::Ui, size, false)
                    .width;
                canvas.blend(
                    crystal_renderer::Rect {
                        x: caret_x + offset,
                        ..caret_px
                    },
                    theme.tokens().accent,
                );
            }
        } else if state.visible
            && let Some(tclip) = text_clip
        {
            canvas.set_clip(tclip);
            canvas.blend(caret_px, theme.tokens().accent);
        }
        canvas.set_clip(clip);
    }
}

fn find_matches_in(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    if query.is_empty() || text.is_empty() {
        return matches;
    }
    if case_sensitive {
        let mut start = 0;
        while start < text.len() && matches.len() < MAX_SEARCH_MATCHES {
            let Some(pos) = text[start..].find(query) else {
                break;
            };
            let abs = start + pos;
            let end = abs + query.len();
            matches.push(abs..end);
            start = end;
        }
        return matches;
    }
    if query.is_ascii() {
        let q_bytes = query.as_bytes();
        let t_bytes = text.as_bytes();
        let q_len = q_bytes.len();
        let mut i = 0;
        while i + q_len <= t_bytes.len() && matches.len() < MAX_SEARCH_MATCHES {
            if t_bytes[i..i + q_len].eq_ignore_ascii_case(q_bytes) {
                matches.push(i..i + q_len);
                i += q_len;
            } else {
                i += 1;
            }
        }
        return matches;
    }
    let query_lower: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if query_lower.is_empty() {
        return matches;
    }
    let mut char_iter = text.char_indices().peekable();
    while let Some((start, _)) = char_iter.next() {
        if matches.len() >= MAX_SEARCH_MATCHES {
            break;
        }
        let mut q_idx = 0;
        let mut end = start;
        let mut matched = true;
        for (off, ch) in text[start..].char_indices() {
            for lc in ch.to_lowercase() {
                if q_idx >= query_lower.len() || query_lower[q_idx] != lc {
                    matched = false;
                    break;
                }
                q_idx += 1;
            }
            if !matched {
                break;
            }
            end = start + off + ch.len_utf8();
            if q_idx == query_lower.len() {
                break;
            }
        }
        if matched && q_idx == query_lower.len() && end > start {
            matches.push(start..end);
            while let Some(&(next_off, _)) = char_iter.peek() {
                if next_off < end {
                    char_iter.next();
                } else {
                    break;
                }
            }
        }
    }
    matches
}

fn word_bounds(text: &str, offset: usize) -> (usize, usize) {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut start = offset;
    for (idx, ch) in text[..offset].char_indices().rev() {
        if is_word(ch) {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = offset;
    for (idx, ch) in text[offset..].char_indices() {
        if is_word(ch) {
            end = offset + idx + ch.len_utf8();
        } else {
            break;
        }
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::SurfaceId;
    use crate::event::Modifiers;

    fn press(editor: &TextArea, code: u32, ctrl: bool, shift: bool) -> EditResult {
        editor.key(
            &KeyEvent::new(
                code,
                true,
                Modifiers {
                    ctrl,
                    shift,
                    ..Modifiers::default()
                },
            ),
            &mut UpdateCx::detached(SurfaceId::PRIMARY),
        )
    }

    #[test]
    fn edits_utf8_and_crlf_and_preserves_history_across_selection() {
        let editor = TextArea::new("café\r\nnext".into(), 1024);
        press(&editor, 107, true, false); // Ctrl+End
        press(&editor, 105, true, true); // Select the last word
        assert!(editor.paste("λ").changed);
        assert_eq!(editor.with_text(str::to_owned), "café\r\nλ");
        assert!(press(&editor, 44, true, false).changed); // Undo
        assert_eq!(editor.with_text(str::to_owned), "café\r\nnext");
        assert!(press(&editor, 44, true, true).changed); // Redo
        press(&editor, 105, false, false);
        press(&editor, 14, false, false); // Backspace past CRLF
        assert_eq!(editor.with_text(str::to_owned), "caféλ");
    }

    #[test]
    fn password_fields_draw_bullets_and_map_offsets_back() {
        let field = TextField::password();
        assert!(field.paste("pässwörd").changed);
        {
            let state = field.0.state();
            assert_eq!(state.shown(0..state.text.len()), "\u{2022}".repeat(8));
        }
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut surface = crate::HeadlessSurface::new(200, 40, Scale::ONE, font);
        surface.render_node(field.node(
            EditorPointer::Press,
            EditorPointer::Drag,
            EditorPointer::Scroll(-1),
            EditorPointer::Scroll(1),
        ));
        {
            let mut state = field.0.state();
            let line = state.line(0);
            let end = state.text.len();
            let end = state.x(line, end);
            // Every bullet has the same advance, whatever the character.
            let two = state.x(line, "pä".len());
            assert!(end > 0 && two * 4 == end);
            assert_eq!(state.offset(line, two), "pä".len());
        }
        assert_eq!(field.take_text(), "pässwörd");
        assert_eq!(field.with_text(str::len), 0);
    }

    #[test]
    fn password_fields_keep_no_copies() {
        let field = TextField::password().with_limit(8);
        field.set_masked(false);
        for ch in "secret".chars() {
            assert!(field.paste(&ch.to_string()).changed);
        }
        assert!(!field.paste("toolong").changed, "the limit holds");
        {
            let state = field.0.state();
            assert!(state.undo.is_empty() && state.history_bytes == 0);
            assert!(state.text.capacity() <= 32, "grew by hand, at most once");
        }
        assert!(!field.undo().changed);
        // Shown or not, it takes no composed text and offers none.
        assert!(!field.set_preedit(Some(("ü".into(), None))));
        assert!(field.input_state().masked);
        assert!(field.find_all("sec", true).is_empty());
        // Deleting keeps no undo step either (the bytes shifted past the
        // end are zeroed by `wipe_spare_text`, tested in crystal-sys).
        field.set_selection(0, 3);
        assert!(field.paste("").changed);
        assert_eq!(field.with_text(str::to_owned), "ret");
        assert!(field.0.state().undo.is_empty());
        let secret = field.take_secret();
        assert_eq!(secret.as_str(), "ret");
        assert_eq!(field.with_text(str::len), 0);
    }

    #[test]
    fn gutter_line_anchor_follows_edits() {
        let editor = TextArea::new("a\nb\nc\nd\ne".into(), 1024);
        let count = |editor: &TextArea, at: usize| {
            let truth = editor.state().text.as_bytes()[..at]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
            assert_eq!(editor.state().newlines_before(at), truth);
        };
        count(&editor, 6);
        // An edit wholly before the anchor shifts it.
        assert!(editor.replace_range(0..0, "x\ny\n").changed);
        count(&editor, 10);
        count(&editor, 3);
        // An edit across the anchor pulls it back to the edit's start.
        count(&editor, 8);
        assert!(editor.replace_range(5..9, "").changed);
        let len = editor.state().text.len();
        count(&editor, len);
        count(&editor, 0);
    }

    #[test]
    fn history_retains_the_last_hundred_small_edits() {
        let editor = TextArea::new(String::new(), 1024);
        for _ in 0..105 {
            assert!(editor.paste("x").changed);
        }
        for _ in 0..100 {
            assert!(press(&editor, 44, true, false).changed);
        }
        assert!(!press(&editor, 44, true, false).changed);
        assert_eq!(editor.with_text(str::len), 5);
        for _ in 0..100 {
            assert!(press(&editor, 21, true, false).changed);
        }
        assert_eq!(editor.with_text(str::len), 105);
    }

    #[test]
    fn caret_damage_and_wrapped_navigation() {
        let editor = TextArea::new(
            "Wrap this text with Unicode café and a trailing newline.\n".repeat(12),
            4096,
        );
        let view = || {
            editor.node(
                EditorPointer::Press,
                EditorPointer::Drag,
                EditorPointer::Scroll(-3),
                EditorPointer::Scroll(3),
            )
        };
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut surface = crate::HeadlessSurface::new(200, 150, Scale::ONE, font);
        editor.set_focus(true);
        surface.render_node(view());
        let (first_blink, stop) = {
            let state = editor.0.lock().unwrap();
            (state.next_blink.unwrap(), state.stop_blink.unwrap())
        };
        assert_eq!(editor.tick(first_blink), Redraw::View);
        let frame = surface.render_node(view());
        assert_eq!(frame.damage.len(), 1);
        assert_eq!(frame.damage[0].width, 1);
        editor.tick(stop);
        assert_eq!(editor.deadline(), None);

        press(&editor, 107, true, false);
        surface.render_node(view());
        {
            let mut state = editor.0.lock().unwrap();
            let (row, line) = state.caret_line();
            assert_eq!(line.start, state.text.len());
            assert!(row > 12);
            assert!(row >= state.top && row < state.top + state.visible_rows());
        }
        set_steady_caret(true);
        assert_eq!(editor.deadline(), None);
        press(&editor, 103, false, false);
        assert_eq!(editor.deadline(), None);
        set_steady_caret(false);
        editor.set_focus(false);
        assert_eq!(editor.deadline(), None);
    }

    /// What an edit keeps of the wrapped rows is what wrapping everything
    /// again gives, and rows it does not call dirty look as before.
    #[test]
    fn edits_rewrap_only_what_changed() {
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut seed = 5u32;
        let mut next = move |below: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % below
        };
        let words = [
            "a",
            "wrapped ",
            "\n",
            "\r\n",
            "é",
            " ",
            "longer-word",
            "\n\n",
            "\t",
        ];
        let mut text = String::new();
        while text.len() < 6000 {
            text.push_str(words[next(words.len())]);
        }
        let editor = TextArea::new(text, 1 << 20);
        let mut surface = crate::HeadlessSurface::new(200, 150, Scale::ONE, font);
        surface.render_node(editor.node(
            EditorPointer::Press,
            EditorPointer::Drag,
            EditorPointer::Scroll(-3),
            EditorPointer::Scroll(3),
        ));
        let mut state = editor.0.lock().unwrap();
        let rows = |state: &mut State| {
            let mut line = state.line(0);
            let mut rows = vec![line];
            while !line.is_last(state.text.len()) {
                line = state.line(line.next);
                rows.push(line);
            }
            rows
        };
        let texts = |state: &mut State| -> Vec<String> {
            let rows = rows(state);
            rows.iter()
                .map(|line| state.text[line.start..line.end].to_owned())
                .collect()
        };
        let mut bounded = 0;
        for round in 0..150 {
            state.total_rows();
            let before = texts(&mut state);
            state.dirty_rows = None;
            for _ in 0..1 + round % 2 {
                let boundary = |state: &State, at: usize| state.text.floor_char_boundary(at);
                let len = state.text.len();
                let from = if next(8) == 0 { len } else { next(len + 1) };
                let start = boundary(&state, from);
                let end = boundary(&state, (start + next(3) * next(12)).min(len)).max(start);
                let inserted = words[next(words.len())];
                state.replace(start..end, if next(3) == 0 { "" } else { inserted });
            }
            let known = (state.checkpoints.clone(), state.bar_rows);
            let after = texts(&mut state);
            state.rewrap();
            assert_eq!(after, texts(&mut state), "round {round}");
            let total = state.total_rows();
            assert_eq!(known.1.unwrap_or(total), total, "round {round}");
            assert_eq!(known.0, state.checkpoints[..known.0.len()], "round {round}");
            if let Some(dirty) = state.dirty_rows.clone() {
                assert_eq!(before[..dirty.start], after[..dirty.start], "round {round}");
                if dirty.end != usize::MAX {
                    bounded += 1;
                    assert_eq!(before.len(), after.len(), "round {round}");
                    let end = dirty.end.min(after.len());
                    assert_eq!(before[end..], after[end..], "round {round}");
                }
            }
        }
        assert!(bounded > 30, "{bounded}");
    }

    #[test]
    fn overlay_scrollbar_counts_rows_only_on_scroll_and_scrubs() {
        let editor = TextArea::new("line\n".repeat(200), 4096);
        let view = || {
            editor.scrolling_node(
                EditorPointer::Press,
                EditorPointer::Drag,
                EditorPointer::Scroll(-3),
                EditorPointer::Scroll(3),
                EditorPointer::ScrollTo,
            )
        };
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut surface = crate::HeadlessSurface::new(200, 150, Scale::ONE, font);
        surface.render_node(view());
        surface.render_node(view());
        {
            let state = editor.0.lock().unwrap();
            assert_eq!(state.bar_activity, 0);
            assert_eq!(state.bar_rows, None, "an unscrolled editor counts nothing");
        }

        editor.pointer(EditorPointer::Scroll(3), false);
        surface.render_node(view());
        let (rows, visible) = {
            let mut state = editor.0.lock().unwrap();
            assert_eq!(state.bar_activity, 1);
            assert_eq!(state.top, 3);
            (state.total_rows(), state.visible_rows())
        };
        assert_eq!(rows, 201);

        editor.pointer(EditorPointer::ScrollTo(1.0), false);
        assert_eq!(editor.0.lock().unwrap().top, rows - visible);
        editor.pointer(EditorPointer::ScrollTo(0.0), false);
        assert_eq!(editor.0.lock().unwrap().top, 0);
        surface.render_node(view());
        assert_eq!(editor.0.lock().unwrap().bar_activity, 2);
    }

    #[test]
    fn find_replace_all_stats_and_checkbox_toggle() {
        let editor = TextArea::new("Hello world\nhello CAFÉ\n- item".into(), 4096);
        assert_eq!(
            editor.stats(),
            TextStats {
                lines: 3,
                words: 6,
                chars: 29,
                bytes: 30,
            }
        );
        assert_eq!(editor.find_all("hello", false), vec![0..5, 12..17]);
        assert_eq!(editor.find_all("hello", true), vec![12..17]);
        assert_eq!(editor.find_all("café", false), vec![18..23]);

        let (count, res) = editor.replace_all("hello", "Hi", false);
        assert_eq!(count, 2);
        assert!(res.changed);
        assert_eq!(editor.with_text(str::to_owned), "Hi world\nHi CAFÉ\n- item");
        // Single undo restores all replacements.
        assert!(editor.undo().changed);
        assert_eq!(
            editor.with_text(str::to_owned),
            "Hello world\nhello CAFÉ\n- item"
        );

        // Move to third line (after "Hello world\nhello CAFÉ\n-" = 25 bytes) and toggle checkbox twice.
        editor.set_selection(25, 25);
        assert_eq!(editor.cursor_line_col(), (3, 2));
        assert!(editor.toggle_checkbox_on_current_line().changed);
        assert!(editor.with_text(|t| t.ends_with("- [ ] item")));
        assert!(editor.toggle_checkbox_on_current_line().changed);
        assert!(editor.with_text(|t| t.ends_with("- [x] item")));

        // Go to line 2 and duplicate it.
        editor.goto_line(2);
        assert_eq!(editor.cursor_line_col(), (2, 1));
        assert!(editor.duplicate_line_or_selection().changed);
        assert_eq!(
            editor.with_text(str::to_owned),
            "Hello world\nhello CAFÉ\nhello CAFÉ\n- [x] item"
        );
    }
}

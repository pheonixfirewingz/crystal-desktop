//! Terminal grid [`CustomWidget`] rendered in Geist Mono with the adaptive
//! ANSI palette, accent block cursor, selection, search highlights, and
//! per-row damage tracking.

use crate::terminal::{
    ATTR_BOLD, ATTR_DIM, ATTR_HIDDEN, ATTR_INVERSE, ATTR_ITALIC, ATTR_STRIKE, ATTR_UNDERLINE, Cell,
    CursorShape, SearchMatch, Terminal, VisibleRow, WIDE_SPACER, fold_case, fold_query,
};
use crystal_renderer::{Canvas, FontFace, Rect as RendererRect};
use crystal_ui::event::Breakpoint;
use crystal_ui::geom::{Constraints, Insets, Point, Rect, Scale, Size};
use crystal_ui::icon::IconCache;
use crystal_ui::text::TextEngine;
use crystal_ui::theme::{Theme, with_alpha_factor};
use crystal_ui::tree::WidgetState;
use crystal_ui::widgets::{CustomDiff, CustomText, CustomWidget, Moved};
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Monospace font size in logical pixels.
pub const TERM_FONT_SIZE: f32 = 12.5;
/// Line-height multiplier for terminal cells.
pub const TERM_LINE_HEIGHT_MULT: f32 = 1.5;
/// Minimal edge-to-edge padding around the terminal cell grid.
pub const GRID_PADDING: Insets = Insets::new(4.0, 8.0, 6.0, 8.0);

/// Immutable snapshot of visible terminal state for one frame.
#[derive(Clone, Debug)]
pub struct TerminalGrid {
    pub tab_id: u32,
    pub columns: usize,
    pub rows: usize,
    pub cell_size: Size,
    pub scale: Scale,
    pub visible_rows: Vec<VisibleRow>,
    pub cursor: Option<(usize, usize)>,
    pub cursor_shape: CursorShape,
    pub selection: Option<((u64, usize), (u64, usize))>,
    pub search_query: Option<Arc<str>>,
    pub active_match: Option<SearchMatch>,
}

impl TerminalGrid {
    pub fn from_terminal(
        tab_id: u32,
        terminal: &Terminal,
        cell_size: Size,
        scale: Scale,
        selection: Option<((u64, usize), (u64, usize))>,
        search_query: Option<Arc<str>>,
        active_match: Option<SearchMatch>,
    ) -> Self {
        let (_, visible_rows) = terminal.visible_rows();
        Self {
            tab_id,
            columns: terminal.columns,
            rows: terminal.rows,
            cell_size,
            scale,
            visible_rows,
            cursor: terminal.visible_cursor(),
            cursor_shape: terminal.cursor_shape,
            selection,
            search_query,
            active_match,
        }
    }
}

/// [`CustomWidget::text_content`] for `rows`: each row's text with
/// trailing blanks cut (but kept up to the cursor), blank rows at the end
/// dropped (except the cursor's).
fn screen_text(rows: &[VisibleRow], columns: usize, cursor: Option<(usize, usize)>) -> CustomText {
    let mut lines: Vec<(String, Option<usize>)> = rows
        .iter()
        .enumerate()
        .map(|(row_index, row)| {
            let cursor_col = cursor
                .filter(|&(_, row)| row == row_index)
                .map(|(col, _)| col);
            let mut line = String::new();
            let mut caret = None;
            for col in 0..columns {
                if cursor_col == Some(col) {
                    caret = Some(line.len());
                }
                let cell = row.cells.cell_at(col);
                match cell.character {
                    WIDE_SPACER => {}
                    _ if cell.attrs & ATTR_HIDDEN != 0 => line.push(' '),
                    c if c.is_control() => line.push(' '),
                    c => line.push(c),
                }
            }
            let end = line.trim_end().len().max(caret.unwrap_or(0));
            line.truncate(end);
            (line, caret)
        })
        .collect();
    let keep = lines
        .iter()
        .rposition(|(line, caret)| !line.is_empty() || caret.is_some())
        .map_or(0, |last| last + 1);
    lines.truncate(keep);
    let mut text = String::new();
    let mut caret = None;
    for (index, (line, line_caret)) in lines.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        if let Some(offset) = line_caret {
            caret = Some(text.len() + offset);
        }
        text.push_str(line);
    }
    CustomText { text, caret }
}

impl TerminalGrid {
    /// How many columns from the left hold all that is drawn.
    fn used_columns(&self) -> usize {
        if self.selection.is_some() {
            return self.columns;
        }
        let cursor = self.cursor.map_or(0, |(col, _)| col + 1);
        self.visible_rows.iter().fold(cursor, |used, row| {
            (used..self.columns)
                .rev()
                .find(|&col| row.cells.cell_at(col) != Cell::default())
                .map_or(used, |col| col + 1)
        })
    }

    /// The physical row where the first line of a grid at `rect` starts.
    fn origin_y(&self, rect: Rect) -> i32 {
        let y = self.scale.to_physical_f32(rect.y + GRID_PADDING.top);
        y.round() as i32
    }
}

impl CustomWidget for TerminalGrid {
    fn tag(&self) -> u64 {
        0x4f4e_5958_4752_4944
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, rect: Rect) -> CustomDiff {
        let Some(other) = next.as_any().downcast_ref::<Self>() else {
            return CustomDiff::Layout;
        };
        if self.tab_id != other.tab_id
            || self.columns != other.columns
            || self.rows != other.rows
            || self.cell_size != other.cell_size
            || self.scale != other.scale
            || self.visible_rows.len() != other.visible_rows.len()
        {
            return CustomDiff::PaintAll;
        }
        let row_count = other.visible_rows.len();
        if row_count == 0 {
            return CustomDiff::None;
        }
        let query_changed = self.search_query != other.search_query;
        let active_changed = self.active_match != other.active_match;
        let old_query_lc = self
            .search_query
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(fold_query);
        let new_query_lc = other
            .search_query
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(fold_query);

        // How many rows further down in the output the screen starts.
        let down = other.visible_rows[0].abs_line as i64 - self.visible_rows[0].abs_line as i64;
        if down != 0 && query_changed {
            return CustomDiff::PaintAll;
        }
        let mut dirty_rows = vec![false; row_count];
        for (r, flag) in dirty_rows.iter_mut().enumerate() {
            let new_row = &other.visible_rows[r];
            let old_r = usize::try_from(r as i64 + down).unwrap_or(usize::MAX);
            let Some(old_row) = self.visible_rows.get(old_r) else {
                *flag = true;
                continue;
            };
            let content_dirty =
                old_row.abs_line != new_row.abs_line || old_row.version != new_row.version;
            let old_cursor = self.cursor.filter(|&(_, row)| row == old_r);
            let new_cursor = other.cursor.filter(|&(_, row)| row == r);
            let cursor_dirty = (old_cursor.is_some() || new_cursor.is_some())
                && (old_cursor.map(|(col, _)| col) != new_cursor.map(|(col, _)| col)
                    || self.cursor_shape != other.cursor_shape);
            let sel_dirty = row_selection_span(self.selection, old_row.abs_line, self.columns)
                != row_selection_span(other.selection, new_row.abs_line, other.columns);
            let search_dirty = query_changed
                && (old_query_lc
                    .as_deref()
                    .is_some_and(|q| row_has_query(old_row, self.columns, q))
                    || new_query_lc
                        .as_deref()
                        .is_some_and(|q| row_has_query(new_row, other.columns, q)));
            let active_dirty = active_changed
                && (self
                    .active_match
                    .is_some_and(|m| m.abs_line == old_row.abs_line)
                    || other
                        .active_match
                        .is_some_and(|m| m.abs_line == new_row.abs_line));
            *flag = content_dirty || cursor_dirty || sel_dirty || search_dirty || active_dirty;
        }

        let dirty_count = dirty_rows.iter().filter(|&&d| d).count();
        if dirty_count == 0 && down == 0 {
            return CustomDiff::None;
        }
        if dirty_count == row_count {
            return CustomDiff::PaintAll;
        }

        // Nothing is drawn right of the longest line, before or after.
        let columns = self.used_columns().max(other.used_columns()) + 1;
        let width = GRID_PADDING.left + columns as f32 * other.cell_size.width;
        let width = width.min(rect.width).max(1.0);
        let cell_h = other.cell_size.height.max(1.0);
        let mut bands = Vec::new();
        let mut r = 0usize;
        while r < row_count {
            if !dirty_rows[r] {
                r += 1;
                continue;
            }
            let r0 = r;
            while r < row_count && dirty_rows[r] {
                r += 1;
            }
            let y0 = (GRID_PADDING.top + r0 as f32 * cell_h - 1.0).max(0.0);
            let h = (r - r0) as f32 * cell_h + 2.0;
            bands.push(Rect::new(0.0, y0, width, h));
        }
        if down == 0 {
            return CustomDiff::Damage(bands);
        }
        let cell_h = self.scale.to_physical_i32(self.cell_size.height).max(1);
        let area = RendererRect {
            y: self.origin_y(rect),
            height: (row_count as i32 * cell_h) as u32,
            ..self.scale.to_physical_rect(Rect { width, ..rect })
        };
        let physical = |band: &Rect| {
            self.scale.to_physical_rect(Rect::new(
                rect.x + band.x,
                rect.y + band.y,
                band.width,
                band.height,
            ))
        };
        CustomDiff::Moved(Moved {
            area,
            by: (0, (-down * i64::from(cell_h)) as i32),
            changed: bands.iter().map(physical).collect(),
            damage: Rect::new(0.0, 0.0, width, rect.height),
        })
    }

    /// The visible screen, lines without trailing blanks, for the screen
    /// reader and the AI connection; the caret where the cursor is. Hidden
    /// cells read as spaces.
    fn text_content(&self) -> Option<CustomText> {
        Some(screen_text(&self.visible_rows, self.columns, self.cursor))
    }

    fn measure(
        &self,
        constraints: Constraints,
        _scale: Scale,
        _breakpoint: Breakpoint,
        _text: &TextEngine,
        _theme: &Theme,
    ) -> Size {
        let w = if constraints.max.width.is_finite() {
            constraints.max.width
        } else {
            self.columns as f32 * self.cell_size.width.max(1.0) + GRID_PADDING.horizontal()
        };
        let h = if constraints.max.height.is_finite() {
            constraints.max.height
        } else {
            self.rows as f32 * self.cell_size.height.max(1.0) + GRID_PADDING.vertical()
        };
        constraints.constrain(Size::new(w, h))
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _breakpoint: Breakpoint,
        _state: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        _icons: &mut IconCache,
    ) {
        if rect.is_empty() || self.visible_rows.is_empty() {
            return;
        }
        let clip = canvas.clip();
        if clip.width == 0 || clip.height == 0 {
            return;
        }

        let tokens = theme.tokens();
        let ansi = tokens.ansi_palette();

        let pixel_size = scale
            .to_physical_u32(TERM_FONT_SIZE)
            .clamp(1, u16::MAX as u32) as u16;
        let metrics = text.font().metrics(FontFace::Mono, pixel_size);
        let cell_w_px = text
            .font()
            .measure_face("M", FontFace::Mono, pixel_size)
            .max(1);
        let cell_h_px = metrics
            .line_height
            .max((f32::from(pixel_size) * TERM_LINE_HEIGHT_MULT).round() as i32)
            .max(1);
        // Decoration lines sit on the glyphs' baseline, matching draw_run.
        let line_px = (i32::from(pixel_size) / 12).max(1);
        let baseline_px = (cell_h_px - metrics.line_height) / 2 + metrics.baseline;
        let underline_px = (baseline_px + line_px).min(cell_h_px - line_px);
        let strike_px = baseline_px - metrics.ascender * 3 / 10;
        let block_cursor = self.cursor_shape == CursorShape::Block;

        let origin_x_px = scale.to_physical_f32(rect.x + GRID_PADDING.left).round() as i32;
        let origin_y_px = self.origin_y(rect);

        let clip_top = clip.y;
        let clip_bottom = clip.y + clip.height as i32;
        let row_start = ((clip_top - origin_y_px).max(0) / cell_h_px) as usize;
        let row_end = (((clip_bottom - origin_y_px + cell_h_px - 1).max(0)) / cell_h_px) as usize;
        let row_end = row_end.min(self.visible_rows.len());
        if row_start >= row_end {
            return;
        }

        let query_chars: Option<Vec<char>> = self
            .search_query
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(|q| q.chars().map(fold_case).collect());

        let sel_fill = with_alpha_factor(tokens.accent, 0.32);
        let active_match_fill = with_alpha_factor(tokens.accent, 0.45);
        let match_fill = with_alpha_factor(tokens.warn, 0.35);

        let mut row_chars: Vec<char> = Vec::with_capacity(self.columns);
        let mut match_flags: Vec<u8> = Vec::with_capacity(self.columns);
        let mut glyph_runs: BTreeMap<(u32, bool, bool), Vec<(i32, char)>> = BTreeMap::new();

        for (r, vrow) in self
            .visible_rows
            .iter()
            .enumerate()
            .take(row_end)
            .skip(row_start)
        {
            let row_y_px = origin_y_px + r as i32 * cell_h_px;
            let sel_span = row_selection_span(self.selection, vrow.abs_line, self.columns);

            match_flags.clear();
            match_flags.resize(self.columns, 0);
            if let Some(needle) = query_chars.as_deref() {
                row_chars.clear();
                for col in 0..self.columns {
                    row_chars.push(fold_case(vrow.cells.cell_at(col).character));
                }
                if row_chars.len() >= needle.len() {
                    let mut col = 0usize;
                    while col + needle.len() <= row_chars.len() {
                        if row_chars[col..col + needle.len()] == needle[..] {
                            let is_active = self
                                .active_match
                                .is_some_and(|m| m.abs_line == vrow.abs_line && m.start_col == col);
                            let flag = if is_active { 2 } else { 1 };
                            for item in &mut match_flags[col..col + needle.len()] {
                                *item = flag;
                            }
                            col += needle.len();
                        } else {
                            col += 1;
                        }
                    }
                }
            }

            // Pass 1: backgrounds, selection, search highlights, and accent block cursor.
            let mut bg_span_start = 0usize;
            let mut bg_span_color: Option<u32> = None;
            for col in 0..=self.columns {
                let cell_bg = if col < self.columns {
                    let cell = vrow.cells.cell_at(col);
                    let is_cursor = block_cursor && self.cursor == Some((col, r));
                    let inverse = (cell.attrs & ATTR_INVERSE) != 0;
                    let bg_term = if inverse { cell.fg } else { cell.bg };
                    if is_cursor {
                        Some(tokens.accent)
                    } else if let Some(rgb) = bg_term.resolve(&ansi) {
                        Some(rgb)
                    } else if inverse {
                        Some(tokens.text)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if cell_bg != bg_span_color || col == self.columns {
                    if let Some(color) = bg_span_color
                        && col > bg_span_start
                    {
                        canvas.blend(
                            RendererRect {
                                x: origin_x_px + bg_span_start as i32 * cell_w_px,
                                y: row_y_px,
                                width: ((col - bg_span_start) as i32 * cell_w_px) as u32,
                                height: cell_h_px as u32,
                            },
                            color,
                        );
                    }
                    bg_span_start = col;
                    bg_span_color = cell_bg;
                }
            }

            if !block_cursor
                && let Some((col, cursor_row)) = self.cursor
                && cursor_row == r
            {
                let thickness = (line_px * 2).max(2);
                let (y, width, height) = match self.cursor_shape {
                    CursorShape::Bar => (row_y_px, thickness, cell_h_px),
                    _ => (row_y_px + cell_h_px - thickness, cell_w_px, thickness),
                };
                canvas.blend(
                    RendererRect {
                        x: origin_x_px + col as i32 * cell_w_px,
                        y,
                        width: width as u32,
                        height: height as u32,
                    },
                    tokens.accent,
                );
            }

            if let Some((s0, s1)) = sel_span {
                canvas.blend(
                    RendererRect {
                        x: origin_x_px + s0 as i32 * cell_w_px,
                        y: row_y_px,
                        width: ((s1 - s0 + 1) as i32 * cell_w_px) as u32,
                        height: cell_h_px as u32,
                    },
                    sel_fill,
                );
            }

            for (col, &flag) in match_flags.iter().enumerate() {
                if flag != 0 {
                    let overlay = if flag == 2 {
                        active_match_fill
                    } else {
                        match_fill
                    };
                    canvas.blend(
                        RendererRect {
                            x: origin_x_px + col as i32 * cell_w_px,
                            y: row_y_px,
                            width: cell_w_px as u32,
                            height: cell_h_px as u32,
                        },
                        overlay,
                    );
                }
            }

            // Pass 2: group non-space characters by (foreground, bold, italic) and draw.
            glyph_runs.clear();
            for col in 0..self.columns {
                let cell = vrow.cells.cell_at(col);
                if cell.attrs & ATTR_HIDDEN != 0 {
                    continue;
                }
                let is_link = cell.hyperlink != 0;
                let decorated = (cell.attrs & (ATTR_UNDERLINE | ATTR_STRIKE) != 0) || is_link;
                if !decorated && (cell.character == ' ' || cell.character == WIDE_SPACER) {
                    continue;
                }
                let is_cursor = block_cursor && self.cursor == Some((col, r));
                let inverse = (cell.attrs & ATTR_INVERSE) != 0;
                let bold = (cell.attrs & ATTR_BOLD) != 0;
                let italic = (cell.attrs & ATTR_ITALIC) != 0;
                let dim = (cell.attrs & ATTR_DIM) != 0;
                let fg_term = if inverse { cell.bg } else { cell.fg };
                let mut color = if is_cursor {
                    tokens.on_accent
                } else if let Some(rgb) = fg_term.resolve(&ansi) {
                    rgb
                } else if inverse {
                    tokens.window
                } else {
                    tokens.text
                };
                if dim && !is_cursor {
                    color = with_alpha_factor(color, 0.65);
                }
                for (flag, offset) in [(ATTR_UNDERLINE, underline_px), (ATTR_STRIKE, strike_px)] {
                    if cell.attrs & flag != 0 {
                        canvas.blend(
                            RendererRect {
                                x: origin_x_px + col as i32 * cell_w_px,
                                y: row_y_px + offset,
                                width: cell_w_px as u32,
                                height: line_px as u32,
                            },
                            color,
                        );
                    }
                }
                if is_link && (cell.attrs & ATTR_UNDERLINE) == 0 {
                    let link_color = if is_cursor {
                        tokens.on_accent
                    } else {
                        with_alpha_factor(color, 0.55)
                    };
                    canvas.blend(
                        RendererRect {
                            x: origin_x_px + col as i32 * cell_w_px,
                            y: row_y_px + underline_px,
                            width: cell_w_px as u32,
                            height: line_px as u32,
                        },
                        link_color,
                    );
                }
                if cell.character == ' ' || cell.character == WIDE_SPACER {
                    continue;
                }
                glyph_runs
                    .entry((color, bold, italic))
                    .or_default()
                    .push((col as i32, cell.character));
            }

            for ((color, bold, italic), span) in &glyph_runs {
                let face = if *italic {
                    FontFace::MonoItalic
                } else {
                    FontFace::Mono
                };
                let run = text
                    .font_mut()
                    .layout_mono_grid_face(span, cell_w_px, face, pixel_size);
                let vertical_pad = ((cell_h_px - run.line_height) / 2).max(0);
                text.font_mut().draw_run(
                    canvas,
                    origin_x_px,
                    row_y_px + vertical_pad,
                    &run,
                    *color,
                );
                if *bold {
                    text.font_mut().draw_run(
                        canvas,
                        origin_x_px + 1,
                        row_y_px + vertical_pad,
                        &run,
                        *color,
                    );
                }
            }
        }
    }
}

/// Converts a grid-local logical pointer position into `(column, visible_row)`.
pub fn hit_test_cell(
    local: Point,
    cell_size: Size,
    columns: usize,
    rows: usize,
) -> Option<(usize, usize)> {
    if cell_size.width <= 0.0
        || cell_size.height <= 0.0
        || columns == 0
        || rows == 0
        || !local.x.is_finite()
        || !local.y.is_finite()
    {
        return None;
    }
    let x = local.x - GRID_PADDING.left;
    let y = local.y - GRID_PADDING.top;
    if x < 0.0 || y < 0.0 {
        return None;
    }
    let col = (x / cell_size.width).floor() as usize;
    let row = (y / cell_size.height).floor() as usize;
    (col < columns && row < rows).then_some((col, row))
}

fn row_selection_span(
    selection: Option<((u64, usize), (u64, usize))>,
    abs_line: u64,
    columns: usize,
) -> Option<(usize, usize)> {
    let (a, b) = selection?;
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    if abs_line < start.0 || abs_line > end.0 || columns == 0 {
        return None;
    }
    let c0 = if abs_line == start.0 {
        start.1.min(columns - 1)
    } else {
        0
    };
    let c1 = if abs_line == end.0 {
        end.1.min(columns - 1)
    } else {
        columns - 1
    };
    (c0 <= c1).then_some((c0, c1))
}

fn row_has_query(row: &VisibleRow, columns: usize, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return false;
    }
    let mut text = String::with_capacity(columns);
    for col in 0..columns {
        text.push(fold_case(row.cells.cell_at(col).character));
    }
    text.contains(query_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_rejects_non_finite_coordinates() {
        let cell = Size::new(8.0, 16.0);
        assert_eq!(
            hit_test_cell(Point::new(f32::NAN, 10.0), cell, 80, 24),
            None
        );
        assert_eq!(
            hit_test_cell(Point::new(10.0, f32::INFINITY), cell, 80, 24),
            None
        );
    }

    #[test]
    fn the_screen_reads_as_text_with_the_caret_at_the_cursor() {
        let mut terminal = Terminal::new(20, 4);
        terminal.feed(b"$ echo hi\r\nhi\r\n$ ");
        let grid = TerminalGrid::from_terminal(
            1,
            &terminal,
            Size::new(8.0, 16.0),
            Scale::ONE,
            None,
            None,
            None,
        );
        let content = grid.text_content().unwrap();
        assert_eq!(content.text, "$ echo hi\nhi\n$ ");
        assert_eq!(content.caret, Some(content.text.len()));
        // Hidden text reads as blanks.
        let mut terminal = Terminal::new(20, 2);
        terminal.feed(b"a\x1b[8msecret\x1b[0mb");
        let grid = TerminalGrid::from_terminal(
            1,
            &terminal,
            Size::new(8.0, 16.0),
            Scale::ONE,
            None,
            None,
            None,
        );
        assert_eq!(grid.text_content().unwrap().text, "a      b");
    }
}

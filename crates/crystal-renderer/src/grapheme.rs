//! Approximate extended grapheme cluster boundaries.
//!
//! Enough of UAX #29 for cutting text without splitting what the reader
//! sees as one character: combining and spacing marks, ZWJ sequences,
//! emoji modifiers and tags, variation selectors, regional-indicator
//! pairs, and CR LF stay with their base.

use crate::shaper::is_nonspacing_mark;

const ZWJ: char = '\u{200D}';

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

/// Characters that never start a cluster: they extend the one before.
fn is_extend(ch: char) -> bool {
    is_nonspacing_mark(ch)
        || ch == ZWJ
        || matches!(
            ch as u32,
            // Emoji skin-tone modifiers and tag characters.
            0x1F3FB..=0x1F3FF
                | 0xE0020..=0xE007F
                // Spacing combining marks (Mc) of the common Indic scripts.
                | 0x0903
                | 0x093B
                | 0x093E..=0x0940
                | 0x0949..=0x094C
                | 0x094E..=0x094F
                | 0x0982..=0x0983
                | 0x09BE..=0x09C0
                | 0x09C7..=0x09CC
                | 0x0A3E..=0x0A40
                | 0x0ABE..=0x0AC0
                | 0x0B3E..=0x0B40
                | 0x0BBE..=0x0BC2
                | 0x0BC6..=0x0BCC
                | 0x0C01..=0x0C03
                | 0x0C41..=0x0C44
                | 0x0D02..=0x0D03
                | 0x0D3E..=0x0D40
                | 0x0D46..=0x0D4C
                // Hangul jamo vowels and finals (conjoining).
                | 0x1160..=0x11FF
        )
}

/// Byte offsets where a grapheme cluster starts, plus `text.len()`.
///
/// The first entry is always 0. Allocates one `Vec`; callers that cut once
/// can use [`prev_grapheme_boundary`] instead.
pub fn grapheme_boundaries(text: &str) -> Vec<usize> {
    let mut out = Vec::with_capacity(text.len() / 2 + 2);
    let mut prev: Option<char> = None;
    let mut ri_run = 0usize;
    for (i, ch) in text.char_indices() {
        if !continues_cluster(prev, ch, ri_run) {
            out.push(i);
        }
        ri_run = if is_regional_indicator(ch) {
            ri_run + 1
        } else {
            0
        };
        prev = Some(ch);
    }
    out.push(text.len());
    out
}

fn continues_cluster(prev: Option<char>, ch: char, ri_run: usize) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    if prev == '\r' && ch == '\n' {
        return true;
    }
    if prev.is_control() || ch.is_control() {
        return false;
    }
    if is_extend(ch) {
        return true;
    }
    if prev == ZWJ {
        return true;
    }
    is_regional_indicator(ch) && ri_run % 2 == 1
}

/// The start of the grapheme cluster that ends at or after `index`, i.e. the
/// largest boundary below `index` (0 when there is none).
pub fn prev_grapheme_boundary(text: &str, index: usize) -> usize {
    let index = index.min(text.len());
    grapheme_boundaries(text)
        .into_iter()
        .take_while(|&b| b < index)
        .last()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_zwj_and_flags_stay_whole() {
        assert_eq!(grapheme_boundaries(""), vec![0]);
        assert_eq!(grapheme_boundaries("ab"), vec![0, 1, 2]);
        // e + combining acute.
        assert_eq!(grapheme_boundaries("e\u{301}x"), vec![0, 3, 4]);
        // Family emoji: man ZWJ woman.
        let fam = "\u{1F468}\u{200D}\u{1F469}";
        assert_eq!(grapheme_boundaries(fam), vec![0, fam.len()]);
        // Two flags are two clusters of two indicators each.
        let flags = "\u{1F1E9}\u{1F1EA}\u{1F1EB}\u{1F1F7}";
        assert_eq!(grapheme_boundaries(flags), vec![0, 8, 16]);
        assert_eq!(grapheme_boundaries("\r\n"), vec![0, 2]);
        assert_eq!(prev_grapheme_boundary("e\u{301}x", 3), 0);
        assert_eq!(prev_grapheme_boundary("e\u{301}x", 4), 3);
    }
}

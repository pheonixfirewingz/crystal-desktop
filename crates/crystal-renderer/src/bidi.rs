//! Unicode Bidirectional Algorithm (UAX #9) for RTL and mixed-direction text.
//!
//! Computes paragraph base direction, resolves embedding levels, reorders visual
//! runs, and mirrors paired brackets in RTL runs. Pure-LTR strings take a fast
//! path with no extra work.

/// Requested paragraph base direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BaseDirection {
    /// Determine from the first strong character (UAX #9 rules P2–P3),
    /// defaulting to left-to-right when none is present.
    #[default]
    Auto,
    /// Force left-to-right paragraph embedding level (0).
    Ltr,
    /// Force right-to-left paragraph embedding level (1).
    Rtl,
}

/// One contiguous visual run produced by [`reorder_line`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualRun {
    /// Byte start offset in the input `&str`.
    pub start: usize,
    /// Byte end offset (exclusive) in the input `&str`.
    pub end: usize,
    /// Resolved embedding level (even = LTR, odd = RTL).
    pub level: u8,
}

impl VisualRun {
    pub const fn is_rtl(self) -> bool {
        self.level & 1 == 1
    }
}

/// Result of running UAX #9 on a single line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BidiInfo {
    /// Paragraph embedding level (`0` = LTR, `1` = RTL).
    pub base_level: u8,
    /// Visual runs in left-to-right display order.
    pub runs: Vec<VisualRun>,
}

impl BidiInfo {
    pub const fn is_rtl(&self) -> bool {
        self.base_level & 1 == 1
    }
}

/// Simplified UAX #9 Bidi_Class categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(clippy::upper_case_acronyms, reason = "Unicode bidi class names")]
pub(crate) enum BidiClass {
    L,
    R,
    AL,
    EN,
    ES,
    ET,
    AN,
    CS,
    NSM,
    BN,
    B,
    S,
    WS,
    ON,
    LRE,
    RLE,
    LRO,
    RLO,
    PDF,
    LRI,
    RLI,
    FSI,
    PDI,
}

impl BidiClass {
    const fn is_strong(self) -> bool {
        matches!(self, Self::L | Self::R | Self::AL)
    }

    const fn is_isolate_initiator(self) -> bool {
        matches!(self, Self::LRI | Self::RLI | Self::FSI)
    }

    const fn is_removed_by_x9(self) -> bool {
        matches!(
            self,
            Self::LRE | Self::RLE | Self::LRO | Self::RLO | Self::PDF | Self::BN
        )
    }
}

/// Fast check for whether `text` might contain any RTL characters or explicit
/// BiDi formatting controls.
#[inline]
pub fn has_bidi_characters(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(|ch| {
        let cp = ch as u32;
        matches!(
            cp,
            0x0590..=0x08FF
                | 0x200E..=0x200F
                | 0x202A..=0x202E
                | 0x2066..=0x2069
                | 0xFB1D..=0xFDFF
                | 0xFE70..=0xFEFF
                | 0x10800..=0x10FFF
                | 0x1E800..=0x1EFFF
        )
    })
}

/// Returns the BiDi mirrored counterpart for `ch` (UAX #9 rule L4), or `ch`
/// unchanged if it is not a mirrored character.
pub const fn mirror_char(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '⟨' => '⟩',
        '⟩' => '⟨',
        '⟪' => '⟫',
        '⟫' => '⟪',
        '⁅' => '⁆',
        '⁆' => '⁅',
        '≤' => '≥',
        '≥' => '≤',
        '⊂' => '⊃',
        '⊃' => '⊂',
        '⊆' => '⊇',
        '⊇' => '⊆',
        '「' => '」',
        '」' => '「',
        '『' => '』',
        '』' => '『',
        '【' => '】',
        '】' => '【',
        '（' => '）',
        '）' => '（',
        '［' => '］',
        '］' => '［',
        '｛' => '｝',
        '｝' => '｛',
        _ => ch,
    }
}

/// Returns true for explicit BiDi formatting characters that should not produce
/// visible glyphs or advance width.
pub const fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch as u32,
        0x061C | 0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069
    )
}

/// Returns the paired closing bracket for an opening bracket (UAX #9 N0).
const fn paired_bracket_close(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '⟨' => Some('⟩'),
        '⟪' => Some('⟫'),
        '⁅' => Some('⁆'),
        '「' => Some('」'),
        '『' => Some('』'),
        '【' => Some('】'),
        '（' => Some('）'),
        '［' => Some('］'),
        '｛' => Some('｝'),
        _ => None,
    }
}

const fn is_paired_bracket_close(ch: char) -> bool {
    matches!(
        ch,
        ')' | ']' | '}' | '⟩' | '⟫' | '⁆' | '」' | '』' | '】' | '）' | '］' | '｝'
    )
}

/// Classifies a Unicode scalar value into its UAX #9 `Bidi_Class`.
pub(crate) fn bidi_class(ch: char) -> BidiClass {
    let cp = ch as u32;
    if cp < 0x80 {
        return match ch {
            'A'..='Z' | 'a'..='z' => BidiClass::L,
            '0'..='9' => BidiClass::EN,
            '+' | '-' => BidiClass::ES,
            '#' | '$' | '%' => BidiClass::ET,
            ',' | '.' | '/' | ':' => BidiClass::CS,
            '\n' | '\r' | '\x1c'..='\x1e' => BidiClass::B,
            '\t' | '\x0b' | '\x1f' => BidiClass::S,
            ' ' | '\x0c' => BidiClass::WS,
            '\x00'..='\x08' | '\x0e'..='\x1b' | '\x7f' => BidiClass::BN,
            _ => BidiClass::ON,
        };
    }

    match cp {
        // Explicit formatting controls
        0x200E => BidiClass::L,
        0x200F => BidiClass::R,
        0x061C => BidiClass::AL,
        0x202A => BidiClass::LRE,
        0x202B => BidiClass::RLE,
        0x202C => BidiClass::PDF,
        0x202D => BidiClass::LRO,
        0x202E => BidiClass::RLO,
        0x2066 => BidiClass::LRI,
        0x2067 => BidiClass::RLI,
        0x2068 => BidiClass::FSI,
        0x2069 => BidiClass::PDI,
        0x200B..=0x200D | 0x2060..=0x2064 | 0xFEFF => BidiClass::BN,
        0x00A0 | 0x202F => BidiClass::CS,
        0x00A2..=0x00A5 | 0x00B0..=0x00B1 | 0x20A0..=0x20CF => BidiClass::ET,
        0x2000..=0x200A | 0x205F | 0x3000 => BidiClass::WS,
        0x2028 => BidiClass::WS,
        0x2029 => BidiClass::B,

        // Combining Diacritical Marks & Variation Selectors (NSM)
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0711
        | 0x0730..=0x074A
        | 0x07A6..=0x07B0
        | 0x0816..=0x0819
        | 0x081B..=0x0823
        | 0x0825..=0x0827
        | 0x0829..=0x082D
        | 0x0859..=0x085B
        | 0x08D3..=0x08E1
        | 0x08E3..=0x0902
        | 0x093A
        | 0x093C
        | 0x0941..=0x0948
        | 0x094D
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0E31
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0xE0100..=0xE01EF => BidiClass::NSM,

        // Hebrew (R)
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => BidiClass::R,

        // Arabic numbers & punctuation
        0x0660..=0x0669 | 0x066B..=0x066C => BidiClass::AN,
        0x066A => BidiClass::ET,
        0x06F0..=0x06F9 => BidiClass::EN,
        0x0600..=0x0605 => BidiClass::AN,
        0x0609..=0x060A => BidiClass::ET,
        0x060C => BidiClass::CS,

        // Arabic & Syriac & Thaana (AL)
        0x0600..=0x07BF | 0x0860..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFC => BidiClass::AL,

        // NKo, Samaritan, Mandaic, Adlam, etc. (R)
        0x07C0..=0x085F | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF => BidiClass::R,

        // General punctuation, symbols, emoji (ON)
        0x00A1..=0x00BF
        | 0x2010..=0x2027
        | 0x2030..=0x205E
        | 0x2190..=0x2BFF
        | 0x2E00..=0x2E7F
        | 0x3001..=0x303F
        | 0xFE30..=0xFE6F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65
        | 0x1F000..=0x1FAFF => BidiClass::ON,

        // Everything else (Latin, Greek, Cyrillic, Indic, Thai, CJK, etc.) is L
        _ => BidiClass::L,
    }
}

/// Determines the paragraph embedding level (0 = LTR, 1 = RTL) per UAX #9 P2–P3.
pub fn paragraph_level(text: &str, base: BaseDirection) -> u8 {
    match base {
        BaseDirection::Ltr => 0,
        BaseDirection::Rtl => 1,
        BaseDirection::Auto => first_strong_level(text.chars()),
    }
}

fn first_strong_level(chars: impl Iterator<Item = char>) -> u8 {
    let mut isolate_depth = 0usize;
    for ch in chars {
        match bidi_class(ch) {
            BidiClass::LRI | BidiClass::RLI | BidiClass::FSI => {
                isolate_depth += 1;
            }
            BidiClass::PDI => {
                isolate_depth = isolate_depth.saturating_sub(1);
            }
            BidiClass::L if isolate_depth == 0 => return 0,
            BidiClass::R | BidiClass::AL if isolate_depth == 0 => return 1,
            _ => {}
        }
    }
    0
}

#[derive(Clone, Copy)]
enum OverrideStatus {
    Neutral,
    Ltr,
    Rtl,
}

#[derive(Clone, Copy)]
struct StackEntry {
    level: u8,
    override_status: OverrideStatus,
    is_isolate: bool,
}

const MAX_DEPTH: u8 = 125;

/// Computes visual runs in left-to-right display order for a single line.
pub fn reorder_line(text: &str, base: BaseDirection) -> BidiInfo {
    if text.is_empty() {
        return BidiInfo {
            base_level: match base {
                BaseDirection::Rtl => 1,
                BaseDirection::Auto | BaseDirection::Ltr => 0,
            },
            runs: Vec::new(),
        };
    }

    // Fast path for pure LTR text with no BiDi controls.
    if base != BaseDirection::Rtl && !has_bidi_characters(text) {
        return BidiInfo {
            base_level: 0,
            runs: vec![VisualRun {
                start: 0,
                end: text.len(),
                level: 0,
            }],
        };
    }

    let base_level = paragraph_level(text, base);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();
    let orig_classes: Vec<BidiClass> = chars.iter().map(|&(_, ch)| bidi_class(ch)).collect();
    let mut classes = orig_classes.clone();
    let mut levels = vec![base_level; n];

    // Rules X1–X8: explicit embeddings, overrides, and isolates.
    let mut stack: Vec<StackEntry> = Vec::with_capacity(16);
    stack.push(StackEntry {
        level: base_level,
        override_status: OverrideStatus::Neutral,
        is_isolate: false,
    });
    let mut overflow_isolate_count = 0usize;
    let mut overflow_embedding_count = 0usize;
    let mut valid_isolate_count = 0usize;

    for i in 0..n {
        let cls = orig_classes[i];
        let top = *stack.last().expect("bidi stack keeps its base entry");
        match cls {
            BidiClass::RLE | BidiClass::LRE | BidiClass::RLO | BidiClass::LRO => {
                let is_rtl = matches!(cls, BidiClass::RLE | BidiClass::RLO);
                let next_level = if is_rtl {
                    (top.level + 1) | 1
                } else {
                    (top.level + 2) & !1
                };
                if next_level <= MAX_DEPTH
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    let ov = match cls {
                        BidiClass::RLO => OverrideStatus::Rtl,
                        BidiClass::LRO => OverrideStatus::Ltr,
                        _ => OverrideStatus::Neutral,
                    };
                    stack.push(StackEntry {
                        level: next_level,
                        override_status: ov,
                        is_isolate: false,
                    });
                } else if overflow_isolate_count == 0 {
                    overflow_embedding_count += 1;
                }
                levels[i] = top.level;
            }
            BidiClass::RLI | BidiClass::LRI | BidiClass::FSI => {
                levels[i] = top.level;
                match top.override_status {
                    OverrideStatus::Ltr => classes[i] = BidiClass::L,
                    OverrideStatus::Rtl => classes[i] = BidiClass::R,
                    OverrideStatus::Neutral => {}
                }
                let is_rtl = match cls {
                    BidiClass::RLI => true,
                    BidiClass::LRI => false,
                    BidiClass::FSI => {
                        first_strong_level(chars[i + 1..].iter().map(|&(_, c)| c)) == 1
                    }
                    _ => false,
                };
                let next_level = if is_rtl {
                    (top.level + 1) | 1
                } else {
                    (top.level + 2) & !1
                };
                if next_level <= MAX_DEPTH
                    && overflow_isolate_count == 0
                    && overflow_embedding_count == 0
                {
                    valid_isolate_count += 1;
                    stack.push(StackEntry {
                        level: next_level,
                        override_status: OverrideStatus::Neutral,
                        is_isolate: true,
                    });
                } else {
                    overflow_isolate_count += 1;
                }
            }
            BidiClass::PDI => {
                if overflow_isolate_count > 0 {
                    overflow_isolate_count -= 1;
                } else if valid_isolate_count > 0 {
                    overflow_embedding_count = 0;
                    while stack.len() > 1 && stack.last().is_some_and(|e| !e.is_isolate) {
                        stack.pop();
                    }
                    if stack.len() > 1 {
                        stack.pop();
                    }
                    valid_isolate_count -= 1;
                }
                let cur = *stack.last().expect("bidi stack keeps its base entry");
                levels[i] = cur.level;
                match cur.override_status {
                    OverrideStatus::Ltr => classes[i] = BidiClass::L,
                    OverrideStatus::Rtl => classes[i] = BidiClass::R,
                    OverrideStatus::Neutral => {}
                }
            }
            BidiClass::PDF => {
                if overflow_isolate_count == 0 {
                    if overflow_embedding_count > 0 {
                        overflow_embedding_count -= 1;
                    } else if stack.len() > 1 && stack.last().is_some_and(|e| !e.is_isolate) {
                        stack.pop();
                    }
                }
                levels[i] = stack.last().expect("bidi stack keeps its base entry").level;
            }
            BidiClass::B => {
                levels[i] = base_level;
            }
            BidiClass::BN => {
                levels[i] = top.level;
            }
            _ => {
                levels[i] = top.level;
                match top.override_status {
                    OverrideStatus::Ltr => classes[i] = BidiClass::L,
                    OverrideStatus::Rtl => classes[i] = BidiClass::R,
                    OverrideStatus::Neutral => {}
                }
            }
        }
    }

    // Partition into level runs (skipping X9-removed formatting characters).
    let mut level_runs: Vec<Vec<usize>> = Vec::new();
    for i in 0..n {
        if orig_classes[i].is_removed_by_x9() {
            continue;
        }
        if let Some(last) = level_runs.last_mut()
            && let Some(&prev_idx) = last.last()
            && levels[prev_idx] == levels[i]
            && !orig_classes[prev_idx].is_isolate_initiator()
            && orig_classes[i] != BidiClass::PDI
        {
            last.push(i);
        } else {
            level_runs.push(vec![i]);
        }
    }

    // Resolve weak, neutral, and implicit levels within each level run.
    for run_indices in &level_runs {
        if run_indices.is_empty() {
            continue;
        }
        let run_level = levels[run_indices[0]];
        let sos = dir_for_level(run_level.max(base_level));
        let eos = dir_for_level(run_level.max(base_level));
        resolve_weak(run_indices, &mut classes, sos);
        resolve_brackets(run_indices, &chars, &mut classes, sos, run_level);
        resolve_neutrals(run_indices, &mut classes, sos, eos, run_level);
        resolve_implicit(run_indices, &classes, &mut levels);
    }

    // L1: Reset whitespace and separators preceding end of line or segment separator.
    let mut reset = true;
    for i in (0..n).rev() {
        match orig_classes[i] {
            BidiClass::B | BidiClass::S => {
                levels[i] = base_level;
                reset = true;
            }
            BidiClass::WS | BidiClass::FSI | BidiClass::LRI | BidiClass::RLI | BidiClass::PDI => {
                if reset {
                    levels[i] = base_level;
                }
            }
            c if c.is_removed_by_x9() => {
                if reset {
                    levels[i] = base_level;
                }
            }
            _ => {
                reset = false;
            }
        }
    }

    // Group contiguous characters with the same resolved level into logical runs.
    let mut runs: Vec<VisualRun> = Vec::new();
    for (idx, &(byte_start, ch)) in chars.iter().enumerate() {
        let byte_end = byte_start + ch.len_utf8();
        let level = levels[idx];
        if let Some(last) = runs.last_mut()
            && last.level == level
            && last.end == byte_start
        {
            last.end = byte_end;
        } else {
            runs.push(VisualRun {
                start: byte_start,
                end: byte_end,
                level,
            });
        }
    }

    // L2: Reverse contiguous sequences of runs at level >= L, from max_level down to min_odd.
    let max_level = runs.iter().map(|r| r.level).max().unwrap_or(0);
    let min_odd = runs
        .iter()
        .map(|r| r.level)
        .filter(|&l| l & 1 == 1)
        .min()
        .unwrap_or(max_level + 1);

    if min_odd <= max_level {
        for level in (min_odd..=max_level).rev() {
            let mut i = 0;
            while i < runs.len() {
                if runs[i].level >= level {
                    let start = i;
                    while i < runs.len() && runs[i].level >= level {
                        i += 1;
                    }
                    runs[start..i].reverse();
                } else {
                    i += 1;
                }
            }
        }
    }

    BidiInfo { base_level, runs }
}

const fn dir_for_level(level: u8) -> BidiClass {
    if level & 1 == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    }
}

fn resolve_weak(indices: &[usize], classes: &mut [BidiClass], sos: BidiClass) {
    // W1: NSM takes previous type.
    let mut prev = sos;
    for &i in indices {
        if classes[i] == BidiClass::NSM {
            classes[i] = if prev.is_isolate_initiator() || prev == BidiClass::PDI {
                BidiClass::ON
            } else {
                prev
            };
        }
        prev = classes[i];
    }

    // W2: EN after strong AL becomes AN.
    let mut last_strong = sos;
    for &i in indices {
        match classes[i] {
            BidiClass::L | BidiClass::R | BidiClass::AL => last_strong = classes[i],
            BidiClass::EN if last_strong == BidiClass::AL => classes[i] = BidiClass::AN,
            _ => {}
        }
    }

    // W3: AL becomes R.
    for &i in indices {
        if classes[i] == BidiClass::AL {
            classes[i] = BidiClass::R;
        }
    }

    // W4: Single ES between ENs -> EN; single CS between ENs or ANs -> EN/AN.
    for pos in 1..indices.len().saturating_sub(1) {
        let prev_c = classes[indices[pos - 1]];
        let cur_c = classes[indices[pos]];
        let next_c = classes[indices[pos + 1]];
        if cur_c == BidiClass::ES && prev_c == BidiClass::EN && next_c == BidiClass::EN {
            classes[indices[pos]] = BidiClass::EN;
        } else if cur_c == BidiClass::CS
            && ((prev_c == BidiClass::EN && next_c == BidiClass::EN)
                || (prev_c == BidiClass::AN && next_c == BidiClass::AN))
        {
            classes[indices[pos]] = prev_c;
        }
    }

    // W5: Sequence of ET adjacent to EN becomes EN.
    let mut pos = 0;
    while pos < indices.len() {
        if classes[indices[pos]] == BidiClass::ET {
            let start = pos;
            while pos < indices.len() && classes[indices[pos]] == BidiClass::ET {
                pos += 1;
            }
            let left_en = start > 0 && classes[indices[start - 1]] == BidiClass::EN;
            let right_en = pos < indices.len() && classes[indices[pos]] == BidiClass::EN;
            if left_en || right_en {
                for &idx in &indices[start..pos] {
                    classes[idx] = BidiClass::EN;
                }
            }
        } else {
            pos += 1;
        }
    }

    // W6: Remaining ES, ET, CS become ON.
    for &i in indices {
        if matches!(classes[i], BidiClass::ES | BidiClass::ET | BidiClass::CS) {
            classes[i] = BidiClass::ON;
        }
    }

    // W7: EN after strong L becomes L.
    let mut last_strong = sos;
    for &i in indices {
        match classes[i] {
            BidiClass::L | BidiClass::R => last_strong = classes[i],
            BidiClass::EN if last_strong == BidiClass::L => classes[i] = BidiClass::L,
            _ => {}
        }
    }
}

fn resolve_brackets(
    indices: &[usize],
    chars: &[(usize, char)],
    classes: &mut [BidiClass],
    sos: BidiClass,
    run_level: u8,
) {
    // UAX #9 BD16 / N0: find paired brackets up to depth 63.
    let mut open_stack: Vec<(usize, char)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();

    for (pos, &i) in indices.iter().enumerate() {
        if classes[i] != BidiClass::ON {
            continue;
        }
        let ch = chars[i].1;
        if let Some(close) = paired_bracket_close(ch) {
            if open_stack.len() >= 63 {
                break;
            }
            open_stack.push((pos, close));
        } else if is_paired_bracket_close(ch) {
            for stack_pos in (0..open_stack.len()).rev() {
                if open_stack[stack_pos].1 == ch {
                    let open_pos = open_stack[stack_pos].0;
                    open_stack.truncate(stack_pos);
                    pairs.push((open_pos, pos));
                    break;
                }
            }
        }
    }

    pairs.sort_unstable_by_key(|&(open_pos, _)| open_pos);
    let embed_dir = dir_for_level(run_level);

    for (open_pos, close_pos) in pairs {
        let mut found_embed = false;
        let mut found_opposite = false;
        for &idx in &indices[open_pos + 1..close_pos] {
            let strong = match classes[idx] {
                BidiClass::L => Some(BidiClass::L),
                BidiClass::R | BidiClass::EN | BidiClass::AN => Some(BidiClass::R),
                _ => None,
            };
            if let Some(dir) = strong {
                if dir == embed_dir {
                    found_embed = true;
                    break;
                } else {
                    found_opposite = true;
                }
            }
        }
        let resolved = if found_embed {
            Some(embed_dir)
        } else if found_opposite {
            let mut context_dir = sos;
            for &idx in indices[..open_pos].iter().rev() {
                match classes[idx] {
                    BidiClass::L => {
                        context_dir = BidiClass::L;
                        break;
                    }
                    BidiClass::R | BidiClass::EN | BidiClass::AN => {
                        context_dir = BidiClass::R;
                        break;
                    }
                    _ => {}
                }
            }
            Some(context_dir)
        } else {
            None
        };
        if let Some(dir) = resolved {
            classes[indices[open_pos]] = dir;
            classes[indices[close_pos]] = dir;
        }
    }
}

fn resolve_neutrals(
    indices: &[usize],
    classes: &mut [BidiClass],
    sos: BidiClass,
    eos: BidiClass,
    run_level: u8,
) {
    let embed_dir = dir_for_level(run_level);
    let mut pos = 0;
    while pos < indices.len() {
        let c = classes[indices[pos]];
        if matches!(
            c,
            BidiClass::B
                | BidiClass::S
                | BidiClass::WS
                | BidiClass::ON
                | BidiClass::LRI
                | BidiClass::RLI
                | BidiClass::FSI
                | BidiClass::PDI
        ) {
            let start = pos;
            while pos < indices.len()
                && !classes[indices[pos]].is_strong()
                && !matches!(classes[indices[pos]], BidiClass::EN | BidiClass::AN)
            {
                pos += 1;
            }
            let left = if start == 0 {
                sos
            } else {
                strong_for_neutral(classes[indices[start - 1]])
            };
            let right = if pos >= indices.len() {
                eos
            } else {
                strong_for_neutral(classes[indices[pos]])
            };
            let resolved = if left == right { left } else { embed_dir };
            for &idx in &indices[start..pos] {
                classes[idx] = resolved;
            }
        } else {
            pos += 1;
        }
    }
}

const fn strong_for_neutral(cls: BidiClass) -> BidiClass {
    match cls {
        BidiClass::L => BidiClass::L,
        _ => BidiClass::R,
    }
}

fn resolve_implicit(indices: &[usize], classes: &[BidiClass], levels: &mut [u8]) {
    for &i in indices {
        let lvl = levels[i];
        if lvl & 1 == 0 {
            // I1: even level
            match classes[i] {
                BidiClass::R => levels[i] = lvl + 1,
                BidiClass::AN | BidiClass::EN => levels[i] = lvl + 2,
                _ => {}
            }
        } else {
            // I2: odd level
            if matches!(classes[i], BidiClass::L | BidiClass::EN | BidiClass::AN) {
                levels[i] = lvl + 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_takes_fast_ltr_path() {
        let info = reorder_line("Hello, Crystal 123!", BaseDirection::Auto);
        assert!(!info.is_rtl());
        assert_eq!(info.runs.len(), 1);
        assert_eq!(info.runs[0].start, 0);
        assert_eq!(info.runs[0].end, "Hello, Crystal 123!".len());
        assert!(!info.runs[0].is_rtl());
    }

    #[test]
    fn pure_arabic_detects_rtl_paragraph_direction() {
        let text = "مرحبا بالعالم";
        let info = reorder_line(text, BaseDirection::Auto);
        assert!(info.is_rtl());
        assert_eq!(info.runs.len(), 1);
        assert!(info.runs[0].is_rtl());
        assert_eq!(&text[info.runs[0].start..info.runs[0].end], text);
    }

    #[test]
    fn mixed_ltr_paragraph_with_embedded_arabic_and_numbers() {
        let text = "Hello مرحبا 123 world";
        let info = reorder_line(text, BaseDirection::Auto);
        assert!(!info.is_rtl());
        let slices: Vec<(&str, bool)> = info
            .runs
            .iter()
            .map(|r| (&text[r.start..r.end], r.is_rtl()))
            .collect();
        // In LTR base, "Hello " is LTR, "مرحبا" is RTL, "123" is LTR inside RTL or LTR, " world" is LTR.
        assert_eq!(slices[0], ("Hello ", false));
        assert!(slices.iter().any(|&(s, rtl)| s.contains("مرحبا") && rtl));
        assert!(slices.iter().any(|&(s, rtl)| s.contains("123") && !rtl));
        assert!(slices.last().unwrap().0.contains("world"));
    }

    #[test]
    fn rtl_paragraph_reorders_latin_runs_visually() {
        // Logical: Arabic "مرحبا" + " " + Latin "ABC"
        // Visual (left-to-right): Latin "ABC" on the left, then " ", then Arabic "مرحبا" on the right.
        let text = "مرحبا ABC";
        let info = reorder_line(text, BaseDirection::Auto);
        assert!(info.is_rtl());
        let visual_texts: Vec<&str> = info.runs.iter().map(|r| &text[r.start..r.end]).collect();
        assert_eq!(visual_texts.first().copied(), Some("ABC"));
        assert!(visual_texts.last().unwrap().contains("مرحبا"));
    }

    #[test]
    fn hebrew_with_digits_keeps_digits_ltr() {
        let text = "שלום 42";
        let info = reorder_line(text, BaseDirection::Auto);
        assert!(info.is_rtl());
        assert!(
            info.runs
                .iter()
                .any(|r| &text[r.start..r.end] == "42" && !r.is_rtl())
        );
        assert!(
            info.runs
                .iter()
                .any(|r| text[r.start..r.end].contains("שלום") && r.is_rtl())
        );
    }

    #[test]
    fn mirrors_brackets_for_rtl_runs() {
        assert_eq!(mirror_char('('), ')');
        assert_eq!(mirror_char(')'), '(');
        assert_eq!(mirror_char('['), ']');
        assert_eq!(mirror_char('a'), 'a');
    }
}

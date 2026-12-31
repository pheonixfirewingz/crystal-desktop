//! OpenType GSUB/GPOS/GDEF complex script shaper.
//!
//! Supports Arabic contextual joining (`isol`/`init`/`medi`/`fina`, Lam-Alef
//! ligatures, cursive & mark attachment), Indic syllable reordering (pre-base
//! matras, reph, half-forms, conjuncts), Thai SARA AM / tone mark handling,
//! combining mark positioning (`mark`/`mkmk`), Emoji ZWJ ligatures (`ccmp`/
//! `rlig`/`liga`), tabular figures (`tnum`), and GPOS/legacy kerning.

use ttf_parser::gdef::GlyphClass;
use ttf_parser::gpos::{PairAdjustment, PositioningSubtable, SingleAdjustment, ValueRecord};
use ttf_parser::gsub::{SingleSubstitution, SubstitutionSubtable};
use ttf_parser::opentype_layout::{
    ChainedContextLookup, ContextLookup, Coverage, LayoutTable, Lookup, LookupFlags,
    LookupSubtable, SequenceLookupRecord,
};
use ttf_parser::{Face, GlyphId, LazyArray16, Tag};

/// Coarse Unicode script classification used to select OpenType script tags
/// and script-specific pre-shaping rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Script {
    Common,
    Latin,
    Arabic,
    Hebrew,
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Oriya,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
    Sinhala,
    Thai,
    Lao,
    Myanmar,
    Khmer,
    Other,
}

impl Script {
    /// Classifies `ch` into its shaping script.
    pub fn of(ch: char) -> Self {
        let cp = ch as u32;
        match cp {
            0x0041..=0x005A
            | 0x0061..=0x007A
            | 0x00C0..=0x024F
            | 0x1E00..=0x1EFF
            | 0x2C60..=0x2C7F
            | 0xA720..=0xA7FF => Self::Latin,

            0x0590..=0x05FF | 0xFB1D..=0xFB4F => Self::Hebrew,

            0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF => Self::Arabic,

            0x0900..=0x097F | 0xA8E0..=0xA8FF => Self::Devanagari,
            0x0980..=0x09FF => Self::Bengali,
            0x0A00..=0x0A7F => Self::Gurmukhi,
            0x0A80..=0x0AFF => Self::Gujarati,
            0x0B00..=0x0B7F => Self::Oriya,
            0x0B80..=0x0BFF => Self::Tamil,
            0x0C00..=0x0C7F => Self::Telugu,
            0x0C80..=0x0CFF => Self::Kannada,
            0x0D00..=0x0D7F => Self::Malayalam,
            0x0D80..=0x0DFF => Self::Sinhala,

            0x0E00..=0x0E7F => Self::Thai,
            0x0E80..=0x0EFF => Self::Lao,
            0x1000..=0x109F => Self::Myanmar,
            0x1780..=0x17FF => Self::Khmer,

            0x0000..=0x0040
            | 0x005B..=0x0060
            | 0x007B..=0x00BF
            | 0x0300..=0x036F
            | 0x2000..=0x206F
            | 0xFE00..=0xFE0F => Self::Common,

            _ => Self::Other,
        }
    }

    /// Preferred OpenType script tags in priority order (v2 Indic tags before v1).
    pub fn opentype_tags(self) -> &'static [&'static [u8; 4]] {
        match self {
            Self::Common | Self::Other => &[b"DFLT", b"latn"],
            Self::Latin => &[b"latn", b"DFLT"],
            Self::Arabic => &[b"arab", b"DFLT"],
            Self::Hebrew => &[b"hebr", b"DFLT"],
            Self::Devanagari => &[b"dev2", b"deva", b"DFLT"],
            Self::Bengali => &[b"bng2", b"beng", b"DFLT"],
            Self::Gurmukhi => &[b"gur2", b"guru", b"DFLT"],
            Self::Gujarati => &[b"gjr2", b"gujr", b"DFLT"],
            Self::Oriya => &[b"ory2", b"orya", b"DFLT"],
            Self::Tamil => &[b"tml2", b"taml", b"DFLT"],
            Self::Telugu => &[b"tel2", b"telu", b"DFLT"],
            Self::Kannada => &[b"knd2", b"knda", b"DFLT"],
            Self::Malayalam => &[b"mlm2", b"mlym", b"DFLT"],
            Self::Sinhala => &[b"sinh", b"DFLT"],
            Self::Thai => &[b"thai", b"DFLT"],
            Self::Lao => &[b"lao ", b"DFLT"],
            Self::Myanmar => &[b"mym2", b"mymr", b"DFLT"],
            Self::Khmer => &[b"khmr", b"DFLT"],
        }
    }

    pub const fn is_indic(self) -> bool {
        matches!(
            self,
            Self::Devanagari
                | Self::Bengali
                | Self::Gurmukhi
                | Self::Gujarati
                | Self::Oriya
                | Self::Tamil
                | Self::Telugu
                | Self::Kannada
                | Self::Malayalam
                | Self::Sinhala
        )
    }
}

/// One glyph output from [`shape_run`], in **visual left-to-right order**,
/// with positions and advances in font design units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub glyph_id: GlyphId,
    /// Byte offset of the source character cluster in the run.
    pub cluster: u32,
    /// Horizontal offset from pen position in font design units (+right).
    pub x_offset: i32,
    /// Vertical offset from baseline in font design units (+up).
    pub y_offset: i32,
    /// Horizontal advance in font design units.
    pub x_advance: i32,
}

/// Input character for shaping within a single font face, script, and BiDi direction.
#[derive(Clone, Copy, Debug)]
pub struct ShapeInput {
    pub ch: char,
    pub glyph_id: GlyphId,
    pub cluster: u32,
}

// Per-glyph feature mask bits (for script-specific selective features).
const MASK_GLOBAL: u32 = 1 << 0;
const MASK_ISOL: u32 = 1 << 1;
const MASK_INIT: u32 = 1 << 2;
const MASK_MEDI: u32 = 1 << 3;
const MASK_FINA: u32 = 1 << 4;
const MASK_RPHF: u32 = 1 << 5;
const MASK_HALF: u32 = 1 << 6;
const MASK_PREF: u32 = 1 << 7;
const MASK_BLWF: u32 = 1 << 8;
const MASK_PSTF: u32 = 1 << 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachKind {
    None,
    Mark,
    Cursive,
}

#[derive(Clone, Copy, Debug)]
struct GlyphInfo {
    glyph_id: GlyphId,
    codepoint: char,
    cluster: u32,
    mask: u32,
    x_offset: i32,
    y_offset: i32,
    x_advance: i32,
    attach_kind: AttachKind,
    /// Target glyph index in the buffer for mark or cursive attachment.
    attach_target: Option<usize>,
    /// Anchor delta from target glyph (`target_anchor - self_anchor`) in font units.
    attach_dx: i32,
    attach_dy: i32,
    /// Ligature identifier & component index for MarkToLigature attachment.
    lig_id: u16,
    lig_comp: u8,
    /// True if this glyph was marked as a Reph during Indic pre-shaping.
    is_reph: bool,
}

impl GlyphInfo {
    fn from_input(input: ShapeInput) -> Self {
        Self {
            glyph_id: input.glyph_id,
            codepoint: input.ch,
            cluster: input.cluster,
            mask: MASK_GLOBAL,
            x_offset: 0,
            y_offset: 0,
            x_advance: 0,
            attach_kind: AttachKind::None,
            attach_target: None,
            attach_dx: 0,
            attach_dy: 0,
            lig_id: 0,
            lig_comp: 0,
            is_reph: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableKind {
    Gsub,
    Gpos,
}

/// Lookups to run, in order, each with the glyph mask it needs.
type Lookups = std::rc::Rc<[(u16, u32)]>;

/// What shaping learns about one face and keeps: the lookups each script
/// runs, and which of their subtables can start at a glyph. Fonts carry
/// hundreds of contextual rules and a letter starts few of them, so a run
/// parses only those instead of every rule at every glyph.
#[derive(Default)]
pub struct ShapeCache {
    lookups: Vec<((TableKind, Script, bool), Lookups)>,
    /// `(key, starts)`, one slot per key hash; a collision overwrites.
    /// Allocated on first use.
    starts: Vec<(u32, Starts)>,
}

/// Subtables of one lookup whose first glyph can be a given glyph: one bit
/// each, the last standing for that subtable and all after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Starts(u32);

impl Starts {
    const LAST: u16 = 31;

    fn of<'a, T: LookupSubtable<'a>>(
        lookup: &Lookup<'a>,
        glyph: GlyphId,
        coverage: impl Fn(&T) -> Coverage<'a>,
    ) -> Self {
        let mut starts = 0;
        for (index, subtable) in (0u16..).zip(lookup.subtables.into_iter::<T>()) {
            if coverage(&subtable).contains(glyph) {
                starts |= 1 << index.min(Self::LAST);
            }
        }
        Self(starts)
    }

    fn any(self) -> bool {
        self.0 != 0
    }

    /// The marked subtables, in order.
    fn subtables<'a, T: LookupSubtable<'a>>(self, lookup: &Lookup<'a>) -> impl Iterator<Item = T> {
        let subtables = lookup.subtables;
        let end = if self.0 >> Self::LAST == 0 {
            Self::LAST.min(subtables.len())
        } else {
            subtables.len()
        };
        (0..end)
            .filter(move |&index| self.0 >> index.min(Self::LAST) & 1 != 0)
            .map_while(move |index| subtables.get(index))
    }
}

impl ShapeCache {
    /// Slots of `starts` as a power of two: 16 KiB, room for a script's
    /// letters in every lookup a UI font runs.
    const SLOT_BITS: u32 = 11;
    /// Scripts and styles whose lookups are kept.
    const MAX_LOOKUPS: usize = 16;

    fn lookups(
        &mut self,
        key: (TableKind, Script, bool),
        collect: impl FnOnce() -> Vec<(u16, u32)>,
    ) -> Lookups {
        if let Some((_, lookups)) = self.lookups.iter().find(|(kept, _)| *kept == key) {
            return Lookups::clone(lookups);
        }
        let lookups = Lookups::from(collect());
        if self.lookups.len() == Self::MAX_LOOKUPS {
            self.lookups.clear();
        }
        self.lookups.push((key, Lookups::clone(&lookups)));
        lookups
    }

    fn gsub_starts(&mut self, index: u16, lookup: &Lookup<'_>, glyph: GlyphId) -> Starts {
        self.starts(TableKind::Gsub, index, glyph, || {
            Starts::of(lookup, glyph, SubstitutionSubtable::coverage)
        })
    }

    fn gpos_starts(&mut self, index: u16, lookup: &Lookup<'_>, glyph: GlyphId) -> Starts {
        self.starts(TableKind::Gpos, index, glyph, || {
            Starts::of(lookup, glyph, PositioningSubtable::coverage)
        })
    }

    fn starts(
        &mut self,
        table: TableKind,
        lookup: u16,
        glyph: GlyphId,
        find: impl FnOnce() -> Starts,
    ) -> Starts {
        // No font has this many lookups; one that does goes without.
        if lookup >= 1 << 14 {
            return find();
        }
        // The top bit keeps every key apart from an empty slot's zero.
        let key = 1 << 31
            | u32::from(table == TableKind::Gpos) << 30
            | u32::from(lookup) << 16
            | u32::from(glyph.0);
        if self.starts.is_empty() {
            self.starts = vec![(0, Starts::default()); 1 << Self::SLOT_BITS];
        }
        let slot = key.wrapping_mul(0x9E37_79B1) >> (u32::BITS - Self::SLOT_BITS);
        let slot = &mut self.starts[slot as usize];
        if slot.0 != key {
            *slot = (key, find());
        }
        slot.1
    }
}

/// Lookup applications one `shape_run` may make: a factor of its length,
/// with a floor, like HarfBuzz's `max_ops`. Nested contextual lookups in a
/// hostile font cannot fan out past it; once spent, the remaining lookups
/// leave glyphs as they are.
const MAX_OPS_FACTOR: u32 = 64;
const MAX_OPS_MIN: u32 = 16 * 1024;

thread_local! {
    static OPS_LEFT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Spends one lookup application; false once the run's budget is gone.
fn spend_op() -> bool {
    OPS_LEFT.with(|left| {
        let n = left.get();
        left.set(n.saturating_sub(1));
        n > 0
    })
}

/// Shapes a single-font, single-script, single-direction run of glyphs using
/// OpenType GSUB, GPOS, and GDEF tables, returning glyphs in visual LTR order.
/// `cache` must only ever be used with this one face.
pub fn shape_run(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    inputs: &[ShapeInput],
    script: Script,
    is_rtl: bool,
    tabular: bool,
) -> Vec<ShapedGlyph> {
    if inputs.is_empty() {
        return Vec::new();
    }

    let mut buf: Vec<GlyphInfo> = inputs.iter().copied().map(GlyphInfo::from_input).collect();
    let max_glyphs = (buf.len().saturating_mul(8)).max(64);
    OPS_LEFT.set(
        u32::try_from(buf.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(MAX_OPS_FACTOR)
            .max(MAX_OPS_MIN),
    );
    let mut next_lig_id = 1u16;

    // 1. Script-specific pre-shaping (masks, decomposition, syllable reordering).
    match script {
        Script::Arabic => apply_arabic_joining(&mut buf),
        s if s.is_indic() => pre_shape_indic(&mut buf, s),
        Script::Thai => pre_shape_thai(face, &mut buf),
        _ => {}
    }

    // 2. OpenType GSUB substitutions.
    let mut active_features: Vec<([u8; 4], u32)> = Vec::with_capacity(24);
    active_features.push((*b"ccmp", MASK_GLOBAL));
    active_features.push((*b"locl", MASK_GLOBAL));

    match script {
        Script::Arabic => {
            active_features.extend_from_slice(&[
                (*b"isol", MASK_ISOL),
                (*b"fina", MASK_FINA),
                (*b"medi", MASK_MEDI),
                (*b"init", MASK_INIT),
                (*b"rlig", MASK_GLOBAL),
                (*b"calt", MASK_GLOBAL),
                (*b"liga", MASK_GLOBAL),
                (*b"cswh", MASK_GLOBAL),
                (*b"mset", MASK_GLOBAL),
            ]);
        }
        s if s.is_indic() => {
            active_features.extend_from_slice(&[
                (*b"nukt", MASK_GLOBAL),
                (*b"akhn", MASK_GLOBAL),
                (*b"rphf", MASK_RPHF),
                (*b"rkrf", MASK_GLOBAL),
                (*b"pref", MASK_PREF),
                (*b"blwf", MASK_BLWF),
                (*b"abvf", MASK_GLOBAL),
                (*b"half", MASK_HALF),
                (*b"pstf", MASK_PSTF),
                (*b"vatu", MASK_GLOBAL),
                (*b"cjct", MASK_GLOBAL),
                (*b"pres", MASK_GLOBAL),
                (*b"abvs", MASK_GLOBAL),
                (*b"blws", MASK_GLOBAL),
                (*b"psts", MASK_GLOBAL),
                (*b"haln", MASK_GLOBAL),
                (*b"calt", MASK_GLOBAL),
            ]);
        }
        _ => {
            active_features.extend_from_slice(&[
                (*b"rlig", MASK_GLOBAL),
                (*b"liga", MASK_GLOBAL),
                (*b"calt", MASK_GLOBAL),
            ]);
        }
    }
    if tabular {
        active_features.push((*b"tnum", MASK_GLOBAL));
    }

    if let Some(gsub) = face.tables().gsub {
        let key = (TableKind::Gsub, script, tabular);
        let lookups = cache.lookups(key, || {
            collect_lookups(&gsub, script, &active_features, tabular)
        });
        for &(lookup_idx, req_mask) in lookups.iter() {
            apply_gsub_lookup(
                face,
                cache,
                &gsub,
                lookup_idx,
                req_mask,
                &mut buf,
                &mut next_lig_id,
                max_glyphs,
                0,
            );
        }
    }

    // Post-GSUB Indic reordering: move pre-base matras before base cluster and
    // move substituted Reph to the end of its syllable.
    if script.is_indic() {
        post_shape_indic_reorder(&mut buf, script);
    }

    // 3. Populate default horizontal advances from `hmtx`.
    for g in &mut buf {
        g.x_advance = i32::from(face.glyph_hor_advance(g.glyph_id).unwrap_or(0));
        // Default-ignorable / combining marks with no GPOS shouldn't leave gaps.
        if is_default_ignorable(g.codepoint) && g.glyph_id.0 == 0 {
            g.x_advance = 0;
        }
    }

    // 4. OpenType GPOS positioning (kerning, cursive, mark-to-base, mark-to-ligature, mark-to-mark).
    let mut gpos_used_kern = false;
    if let Some(gpos) = face.tables().gpos {
        let mut gpos_features: Vec<([u8; 4], u32)> = vec![
            (*b"dist", MASK_GLOBAL),
            (*b"abvm", MASK_GLOBAL),
            (*b"blwm", MASK_GLOBAL),
            (*b"curs", MASK_GLOBAL),
            (*b"kern", MASK_GLOBAL),
            (*b"mark", MASK_GLOBAL),
            (*b"mkmk", MASK_GLOBAL),
        ];
        if script == Script::Arabic {
            gpos_features.insert(0, (*b"mset", MASK_GLOBAL));
        }
        let key = (TableKind::Gpos, script, false);
        let lookups = cache.lookups(key, || {
            collect_lookups(&gpos, script, &gpos_features, false)
        });
        for &(lookup_idx, req_mask) in lookups.iter() {
            if apply_gpos_lookup(face, cache, &gpos, lookup_idx, req_mask, &mut buf, 0) {
                gpos_used_kern = true;
            }
        }
    }

    // Fallback to legacy `kern` table when GPOS didn't apply pair kerning.
    if !gpos_used_kern && face.tables().kern.is_some() {
        for i in 0..buf.len().saturating_sub(1) {
            let kern = legacy_kerning(face, buf[i].glyph_id, buf[i + 1].glyph_id);
            buf[i].x_advance += kern;
        }
    }

    // Zero advance on combining marks if the font has no GDEF/GPOS zeroing them.
    for g in &mut buf {
        if is_nonspacing_mark(g.codepoint)
            && g.attach_kind == AttachKind::None
            && let Some(gdef) = face.tables().gdef
            && gdef.glyph_class(g.glyph_id) == Some(GlyphClass::Mark)
        {
            g.x_advance = 0;
        }
    }

    // 5. Convert logical order to visual LTR order (reversing RTL runs and remapping
    //    attachment target indices before computing final offsets).
    if is_rtl && buf.len() > 1 {
        let len = buf.len();
        buf.reverse();
        for g in &mut buf {
            if let Some(target) = g.attach_target {
                g.attach_target = Some(len - 1 - target);
            }
        }
    }

    // 6. Compute visual pen positions and resolve mark & cursive attachments.
    let mut pen_x = Vec::with_capacity(buf.len());
    let mut cur_x = 0i32;
    for g in &buf {
        pen_x.push(cur_x);
        cur_x += g.x_advance;
    }

    // Resolve mark attachments (iteratively up to 4 hops for mark-to-mark chains).
    let mut abs_x: Vec<i32> = buf
        .iter()
        .enumerate()
        .map(|(i, g)| pen_x[i] + g.x_offset)
        .collect();
    let mut abs_y: Vec<i32> = buf.iter().map(|g| g.y_offset).collect();

    for _ in 0..4 {
        let mut changed = false;
        for i in 0..buf.len() {
            if buf[i].attach_kind == AttachKind::Mark
                && let Some(target) = buf[i].attach_target
                && target < buf.len()
                && target != i
            {
                let nx = abs_x[target] + buf[i].attach_dx;
                let ny = abs_y[target] + buf[i].attach_dy;
                if nx != abs_x[i] || ny != abs_y[i] {
                    abs_x[i] = nx;
                    abs_y[i] = ny;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Resolve cursive vertical attachments.
    for _ in 0..4 {
        let mut changed = false;
        for i in 0..buf.len() {
            if buf[i].attach_kind == AttachKind::Cursive
                && let Some(target) = buf[i].attach_target
                && target < buf.len()
                && target != i
            {
                let ny = abs_y[target] + buf[i].attach_dy;
                if ny != abs_y[i] {
                    abs_y[i] = ny;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    buf.iter()
        .enumerate()
        .map(|(i, g)| ShapedGlyph {
            glyph_id: g.glyph_id,
            cluster: g.cluster,
            x_offset: abs_x[i] - pen_x[i],
            y_offset: abs_y[i],
            x_advance: g.x_advance,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// OpenType feature & lookup collection
// ---------------------------------------------------------------------------

fn collect_lookups(
    table: &LayoutTable<'_>,
    script: Script,
    features: &[([u8; 4], u32)],
    fallback_tnum: bool,
) -> Vec<(u16, u32)> {
    // Collect `(lookup_index, mask)` then sort and merge masks so lookups
    // execute in OpenType table order without BTreeMap node allocations.
    let mut lookup_masks: Vec<(u16, u32)> = Vec::new();

    let mut chosen_lang = None;
    for tag_bytes in script.opentype_tags() {
        let tag = Tag::from_bytes(tag_bytes);
        if let Some(script_table) = table.scripts.find(tag)
            && let Some(lang) = script_table.default_language
        {
            chosen_lang = Some(lang);
            break;
        }
    }

    if let Some(lang) = chosen_lang {
        if let Some(req_idx) = lang.required_feature
            && let Some(feat) = table.features.get(req_idx)
        {
            for lookup_idx in feat.lookup_indices {
                lookup_masks.push((lookup_idx, MASK_GLOBAL));
            }
        }
        for feat_idx in lang.feature_indices {
            let Some(feat) = table.features.get(feat_idx) else {
                continue;
            };
            for &(tag_bytes, mask) in features {
                if feat.tag == Tag::from_bytes(&tag_bytes) {
                    for lookup_idx in feat.lookup_indices {
                        lookup_masks.push((lookup_idx, mask));
                    }
                }
            }
        }
    }

    // Preserve `tnum` fallback scan across all features for minimal fonts.
    if fallback_tnum && lookup_masks.is_empty() {
        let tnum = Tag::from_bytes(b"tnum");
        for feat in table.features {
            if feat.tag == tnum {
                for lookup_idx in feat.lookup_indices {
                    lookup_masks.push((lookup_idx, MASK_GLOBAL));
                }
            }
        }
    }

    lookup_masks.sort_unstable_by_key(|&(idx, _)| idx);
    let mut write = 0;
    for read in 0..lookup_masks.len() {
        let (idx, mask) = lookup_masks[read];
        if write > 0 && lookup_masks[write - 1].0 == idx {
            lookup_masks[write - 1].1 |= mask;
        } else {
            lookup_masks[write] = (idx, mask);
            write += 1;
        }
    }
    lookup_masks.truncate(write);
    lookup_masks
}

// ---------------------------------------------------------------------------
// GDEF glyph class & LookupFlags filtering
// ---------------------------------------------------------------------------

fn should_skip(
    face: &Face<'_>,
    glyph: GlyphId,
    flags: LookupFlags,
    filter_set: Option<u16>,
) -> bool {
    // Bit 0 is only the direction: the others name glyphs to skip.
    if flags.0 & !1 == 0 {
        return false;
    }
    let Some(gdef) = face.tables().gdef else {
        return false;
    };
    let cls = gdef.glyph_class(glyph);
    if flags.ignore_base_glyphs() && cls == Some(GlyphClass::Base) {
        return true;
    }
    if flags.ignore_ligatures() && cls == Some(GlyphClass::Ligature) {
        return true;
    }
    if flags.ignore_marks() && cls == Some(GlyphClass::Mark) {
        return true;
    }
    if cls == Some(GlyphClass::Mark) {
        let mat = flags.mark_attachment_type();
        if mat != 0 && gdef.glyph_mark_attachment_class(glyph) != u16::from(mat) {
            return true;
        }
        if flags.use_mark_filtering_set()
            && let Some(set_idx) = filter_set
            && !gdef.is_mark_glyph(glyph, Some(set_idx))
        {
            return true;
        }
    }
    false
}

fn next_non_skipped(
    face: &Face<'_>,
    buf: &[GlyphInfo],
    mut idx: usize,
    flags: LookupFlags,
    filter_set: Option<u16>,
) -> Option<usize> {
    while idx < buf.len() {
        if !should_skip(face, buf[idx].glyph_id, flags, filter_set) {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn prev_non_skipped(
    face: &Face<'_>,
    buf: &[GlyphInfo],
    mut idx: isize,
    flags: LookupFlags,
    filter_set: Option<u16>,
) -> Option<usize> {
    while idx >= 0 {
        let u = idx as usize;
        if !should_skip(face, buf[u].glyph_id, flags, filter_set) {
            return Some(u);
        }
        idx -= 1;
    }
    None
}

// ---------------------------------------------------------------------------
// GSUB Lookup Execution
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_arguments,
    reason = "OpenType GSUB/GPOS lookup evaluator passes face, buffers, and cursor state directly"
)]
fn apply_gsub_lookup(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    gsub: &LayoutTable<'_>,
    lookup_idx: u16,
    req_mask: u32,
    buf: &mut Vec<GlyphInfo>,
    next_lig_id: &mut u16,
    max_glyphs: usize,
    depth: u8,
) {
    if depth > 8 {
        return;
    }
    let Some(lookup) = gsub.lookups.get(lookup_idx) else {
        return;
    };
    // Most lookups touch none of a run's glyphs: only a glyph that starts one
    // can bring in another that does.
    if !buf
        .iter()
        .any(|g| cache.gsub_starts(lookup_idx, &lookup, g.glyph_id).any())
    {
        return;
    }
    let is_reverse = lookup
        .subtables
        .into_iter::<SubstitutionSubtable<'_>>()
        .next()
        .is_some_and(|st| st.is_reverse());

    if is_reverse {
        let mut i = buf.len();
        while i > 0 {
            i -= 1;
            let starts = cache.gsub_starts(lookup_idx, &lookup, buf[i].glyph_id);
            if buf[i].mask & req_mask == 0
                || !starts.any()
                || should_skip(
                    face,
                    buf[i].glyph_id,
                    lookup.flags,
                    lookup.mark_filtering_set,
                )
            {
                continue;
            }
            let _ = apply_gsub_at(
                face,
                cache,
                gsub,
                &lookup,
                starts,
                i,
                req_mask,
                buf,
                next_lig_id,
                max_glyphs,
                depth,
            );
        }
    } else {
        let mut i = 0;
        while i < buf.len() {
            let starts = cache.gsub_starts(lookup_idx, &lookup, buf[i].glyph_id);
            if buf[i].mask & req_mask == 0
                || !starts.any()
                || should_skip(
                    face,
                    buf[i].glyph_id,
                    lookup.flags,
                    lookup.mark_filtering_set,
                )
            {
                i += 1;
                continue;
            }
            let advance = apply_gsub_at(
                face,
                cache,
                gsub,
                &lookup,
                starts,
                i,
                req_mask,
                buf,
                next_lig_id,
                max_glyphs,
                depth,
            );
            i += advance.unwrap_or(1);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "OpenType GSUB/GPOS lookup evaluator passes face, buffers, and cursor state directly"
)]
fn apply_gsub_at(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    gsub: &LayoutTable<'_>,
    lookup: &Lookup<'_>,
    starts: Starts,
    pos: usize,
    req_mask: u32,
    buf: &mut Vec<GlyphInfo>,
    next_lig_id: &mut u16,
    max_glyphs: usize,
    depth: u8,
) -> Option<usize> {
    if !spend_op() {
        return None;
    }
    let flags = lookup.flags;
    let filter_set = lookup.mark_filtering_set;
    for subtable in starts.subtables::<SubstitutionSubtable<'_>>(lookup) {
        match subtable {
            SubstitutionSubtable::Single(single) => {
                let g = buf[pos].glyph_id;
                let sub = match single {
                    SingleSubstitution::Format1 { coverage, delta } => coverage
                        .get(g)
                        .map(|_| GlyphId((i32::from(g.0) + i32::from(delta)) as u16)),
                    SingleSubstitution::Format2 {
                        coverage,
                        substitutes,
                    } => coverage.get(g).and_then(|idx| substitutes.get(idx)),
                };
                if let Some(new_gid) = sub {
                    buf[pos].glyph_id = new_gid;
                    return Some(1);
                }
            }
            SubstitutionSubtable::Multiple(multi) => {
                let g = buf[pos].glyph_id;
                if let Some(idx) = multi.coverage.get(g)
                    && let Some(seq) = multi.sequences.get(idx)
                {
                    let count = seq.substitutes.len() as usize;
                    if count == 0 {
                        buf.remove(pos);
                        return Some(0);
                    }
                    if buf.len() + count - 1 > max_glyphs {
                        return Some(1);
                    }
                    let template = buf[pos];
                    let mut expanded = Vec::with_capacity(count);
                    for sub_gid in seq.substitutes {
                        let mut item = template;
                        item.glyph_id = sub_gid;
                        expanded.push(item);
                    }
                    buf.splice(pos..=pos, expanded);
                    return Some(count);
                }
            }
            SubstitutionSubtable::Alternate(alt) => {
                let g = buf[pos].glyph_id;
                if let Some(idx) = alt.coverage.get(g)
                    && let Some(set) = alt.alternate_sets.get(idx)
                    && let Some(first) = set.alternates.get(0)
                {
                    buf[pos].glyph_id = first;
                    return Some(1);
                }
            }
            SubstitutionSubtable::Ligature(lig_table) => {
                let g = buf[pos].glyph_id;
                if let Some(idx) = lig_table.coverage.get(g)
                    && let Some(lig_set) = lig_table.ligature_sets.get(idx)
                {
                    for lig in lig_set {
                        let mut matched_positions =
                            Vec::with_capacity(lig.components.len() as usize);
                        let mut cursor = pos + 1;
                        let mut all_match = true;
                        for comp_gid in lig.components {
                            if let Some(next_pos) =
                                next_non_skipped(face, buf, cursor, flags, filter_set)
                                && buf[next_pos].glyph_id == comp_gid
                            {
                                matched_positions.push(next_pos);
                                cursor = next_pos + 1;
                            } else {
                                all_match = false;
                                break;
                            }
                        }
                        if all_match {
                            let lig_id = *next_lig_id;
                            *next_lig_id = next_lig_id.wrapping_add(1).max(1);
                            buf[pos].glyph_id = lig.glyph;
                            buf[pos].lig_id = lig_id;
                            buf[pos].lig_comp = 0;

                            // Tag any intervening skipped marks with their ligature component,
                            // then remove matched component positions from back to front.
                            let mut comp_num = 1u8;
                            let mut prev_pos = pos;
                            for &mp in &matched_positions {
                                for between in &mut buf[prev_pos + 1..mp] {
                                    between.lig_id = lig_id;
                                    between.lig_comp = comp_num;
                                }
                                comp_num = comp_num.saturating_add(1);
                                prev_pos = mp;
                            }
                            for &mp in matched_positions.iter().rev() {
                                buf.remove(mp);
                            }
                            return Some(1);
                        }
                    }
                }
            }
            SubstitutionSubtable::Context(ctx) => {
                if let Some((mut matched, records)) =
                    match_context(face, buf, pos, &ctx, flags, filter_set)
                {
                    let len = matched.len().max(1);
                    apply_gsub_nested(
                        face,
                        cache,
                        gsub,
                        matched.as_mut_slice(),
                        records,
                        req_mask,
                        buf,
                        next_lig_id,
                        max_glyphs,
                        depth + 1,
                    );
                    return Some(len);
                }
            }
            SubstitutionSubtable::ChainContext(chain) => {
                if let Some((mut matched, records)) =
                    match_chained_context(face, buf, pos, &chain, flags, filter_set)
                {
                    let len = matched.len().max(1);
                    apply_gsub_nested(
                        face,
                        cache,
                        gsub,
                        matched.as_mut_slice(),
                        records,
                        req_mask,
                        buf,
                        next_lig_id,
                        max_glyphs,
                        depth + 1,
                    );
                    return Some(len);
                }
            }
            SubstitutionSubtable::ReverseChainSingle(rev) => {
                let g = buf[pos].glyph_id;
                if let Some(cov_idx) = rev.coverage.get(g)
                    && match_backtrack(
                        (face, flags, filter_set),
                        buf,
                        pos,
                        rev.backtrack_coverages,
                        covers,
                    )
                    && match_lookahead(
                        (face, flags, filter_set),
                        buf,
                        pos + 1,
                        rev.lookahead_coverages,
                        covers,
                    )
                    && let Some(sub) = rev.substitutes.get(cov_idx)
                {
                    buf[pos].glyph_id = sub;
                    return Some(1);
                }
            }
        }
    }
    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "OpenType GSUB/GPOS lookup evaluator passes face, buffers, and cursor state directly"
)]
fn apply_gsub_nested(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    gsub: &LayoutTable<'_>,
    positions: &mut [usize],
    records: LazyArray16<'_, SequenceLookupRecord>,
    req_mask: u32,
    buf: &mut Vec<GlyphInfo>,
    next_lig_id: &mut u16,
    max_glyphs: usize,
    depth: u8,
) {
    for rec in records {
        let seq_idx = usize::from(rec.sequence_index);
        if seq_idx >= positions.len() {
            continue;
        }
        let target_pos = positions[seq_idx];
        if target_pos >= buf.len() {
            continue;
        }
        let Some(nested_lookup) = gsub.lookups.get(rec.lookup_list_index) else {
            continue;
        };
        let starts = cache.gsub_starts(
            rec.lookup_list_index,
            &nested_lookup,
            buf[target_pos].glyph_id,
        );
        if !starts.any() {
            continue;
        }
        let old_len = buf.len();
        let _ = apply_gsub_at(
            face,
            cache,
            gsub,
            &nested_lookup,
            starts,
            target_pos,
            req_mask,
            buf,
            next_lig_id,
            max_glyphs,
            depth,
        );
        let delta = buf.len() as isize - old_len as isize;
        if delta != 0 {
            for p in &mut positions[seq_idx + 1..] {
                *p = (*p as isize + delta).max(0) as usize;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GPOS Lookup Execution
// ---------------------------------------------------------------------------

fn apply_gpos_lookup(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    gpos: &LayoutTable<'_>,
    lookup_idx: u16,
    req_mask: u32,
    buf: &mut [GlyphInfo],
    depth: u8,
) -> bool {
    if depth > 8 {
        return false;
    }
    let Some(lookup) = gpos.lookups.get(lookup_idx) else {
        return false;
    };
    let mut adjusted_pair = false;
    let mut i = 0;
    while i < buf.len() {
        let starts = cache.gpos_starts(lookup_idx, &lookup, buf[i].glyph_id);
        if buf[i].mask & req_mask == 0
            || !starts.any()
            || should_skip(
                face,
                buf[i].glyph_id,
                lookup.flags,
                lookup.mark_filtering_set,
            )
        {
            i += 1;
            continue;
        }
        let (step, pair) = apply_gpos_at(face, cache, gpos, &lookup, starts, i, buf, depth);
        adjusted_pair |= pair;
        i += step.max(1);
    }
    adjusted_pair
}

fn apply_value_record(g: &mut GlyphInfo, rec: ValueRecord<'_>) {
    g.x_offset += i32::from(rec.x_placement);
    g.y_offset += i32::from(rec.y_placement);
    g.x_advance += i32::from(rec.x_advance);
}

#[expect(
    clippy::too_many_arguments,
    reason = "OpenType GSUB/GPOS lookup evaluator passes face, buffers, and cursor state directly"
)]
fn apply_gpos_at(
    face: &Face<'_>,
    cache: &mut ShapeCache,
    gpos: &LayoutTable<'_>,
    lookup: &Lookup<'_>,
    starts: Starts,
    pos: usize,
    buf: &mut [GlyphInfo],
    depth: u8,
) -> (usize, bool) {
    if depth > 8 || !spend_op() {
        return (0, false);
    }
    let flags = lookup.flags;
    let filter_set = lookup.mark_filtering_set;
    for subtable in starts.subtables::<PositioningSubtable<'_>>(lookup) {
        match subtable {
            PositioningSubtable::Single(single) => {
                let g = buf[pos].glyph_id;
                let rec = match single {
                    SingleAdjustment::Format1 { coverage, value } => coverage.get(g).map(|_| value),
                    SingleAdjustment::Format2 { coverage, values } => {
                        coverage.get(g).and_then(|idx| values.get(idx))
                    }
                };
                if let Some(rec) = rec {
                    apply_value_record(&mut buf[pos], rec);
                    return (1, false);
                }
            }
            PositioningSubtable::Pair(pair) => {
                let Some(next_pos) = next_non_skipped(face, buf, pos + 1, flags, filter_set) else {
                    continue;
                };
                let g1 = buf[pos].glyph_id;
                let g2 = buf[next_pos].glyph_id;
                let recs = match pair {
                    PairAdjustment::Format1 { coverage, sets } => coverage
                        .get(g1)
                        .and_then(|idx| sets.get(idx))
                        .and_then(|set| set.get(g2)),
                    PairAdjustment::Format2 {
                        coverage,
                        classes,
                        matrix,
                    } => coverage.get(g1).and_then(|_| {
                        let c1 = classes.0.get(g1);
                        let c2 = classes.1.get(g2);
                        matrix.get((c1, c2))
                    }),
                };
                if let Some((r1, r2)) = recs {
                    let has_r2 = r2.x_placement != 0 || r2.y_placement != 0 || r2.x_advance != 0;
                    apply_value_record(&mut buf[pos], r1);
                    apply_value_record(&mut buf[next_pos], r2);
                    return (if has_r2 { 2 } else { 1 }, true);
                }
            }
            PositioningSubtable::Cursive(curs) => {
                let Some(next_pos) = next_non_skipped(face, buf, pos + 1, flags, filter_set) else {
                    continue;
                };
                if let Some(idx1) = curs.coverage.get(buf[pos].glyph_id)
                    && let Some(idx2) = curs.coverage.get(buf[next_pos].glyph_id)
                    && let Some(exit) = curs.sets.exit(idx1)
                    && let Some(entry) = curs.sets.entry(idx2)
                {
                    buf[pos].x_advance = i32::from(exit.x) - i32::from(entry.x);
                    buf[next_pos].attach_kind = AttachKind::Cursive;
                    buf[next_pos].attach_target = Some(pos);
                    buf[next_pos].attach_dy = i32::from(exit.y) - i32::from(entry.y);
                    return (1, false);
                }
            }
            PositioningSubtable::MarkToBase(m2b) => {
                let g = buf[pos].glyph_id;
                if let Some(mark_idx) = m2b.mark_coverage.get(g)
                    && let Some((mark_class, mark_anchor)) = m2b.marks.get(mark_idx)
                    && let Some(base_pos) = find_prev_base(face, buf, pos)
                    && let Some(base_idx) = m2b.base_coverage.get(buf[base_pos].glyph_id)
                    && let Some(base_anchor) = m2b.anchors.get(base_idx, mark_class)
                {
                    buf[pos].attach_kind = AttachKind::Mark;
                    buf[pos].attach_target = Some(base_pos);
                    buf[pos].attach_dx = i32::from(base_anchor.x) - i32::from(mark_anchor.x);
                    buf[pos].attach_dy = i32::from(base_anchor.y) - i32::from(mark_anchor.y);
                    buf[pos].x_advance = 0;
                    return (1, false);
                }
            }
            PositioningSubtable::MarkToLigature(m2l) => {
                let g = buf[pos].glyph_id;
                if let Some(mark_idx) = m2l.mark_coverage.get(g)
                    && let Some((mark_class, mark_anchor)) = m2l.marks.get(mark_idx)
                    && let Some(lig_pos) = find_prev_ligature(face, buf, pos)
                    && let Some(lig_idx) = m2l.ligature_coverage.get(buf[lig_pos].glyph_id)
                    && let Some(matrix) = m2l.ligature_array.get(lig_idx)
                {
                    let comp = if buf[pos].lig_id != 0 && buf[pos].lig_id == buf[lig_pos].lig_id {
                        u16::from(buf[pos].lig_comp.saturating_sub(1))
                    } else {
                        0
                    };
                    if let Some(lig_anchor) = matrix.get(comp, mark_class) {
                        buf[pos].attach_kind = AttachKind::Mark;
                        buf[pos].attach_target = Some(lig_pos);
                        buf[pos].attach_dx = i32::from(lig_anchor.x) - i32::from(mark_anchor.x);
                        buf[pos].attach_dy = i32::from(lig_anchor.y) - i32::from(mark_anchor.y);
                        buf[pos].x_advance = 0;
                        return (1, false);
                    }
                }
            }
            PositioningSubtable::MarkToMark(m2m) => {
                let g = buf[pos].glyph_id;
                if let Some(mark1_idx) = m2m.mark1_coverage.get(g)
                    && let Some((mark1_class, mark1_anchor)) = m2m.marks.get(mark1_idx)
                    && pos > 0
                    && let Some(prev_mark) =
                        prev_non_skipped(face, buf, pos as isize - 1, flags, filter_set)
                    && let Some(mark2_idx) = m2m.mark2_coverage.get(buf[prev_mark].glyph_id)
                    && let Some(mark2_anchor) = m2m.mark2_matrix.get(mark2_idx, mark1_class)
                {
                    buf[pos].attach_kind = AttachKind::Mark;
                    buf[pos].attach_target = Some(prev_mark);
                    buf[pos].attach_dx = i32::from(mark2_anchor.x) - i32::from(mark1_anchor.x);
                    buf[pos].attach_dy = i32::from(mark2_anchor.y) - i32::from(mark1_anchor.y);
                    buf[pos].x_advance = 0;
                    return (1, false);
                }
            }
            PositioningSubtable::Context(ctx) => {
                if let Some((matched, records)) =
                    match_context(face, buf, pos, &ctx, flags, filter_set)
                {
                    let mut pair = false;
                    for rec in records {
                        let seq_idx = usize::from(rec.sequence_index);
                        if let Some(&target_pos) = matched.as_slice().get(seq_idx)
                            && let Some(nested) = gpos.lookups.get(rec.lookup_list_index)
                        {
                            let starts = cache.gpos_starts(
                                rec.lookup_list_index,
                                &nested,
                                buf[target_pos].glyph_id,
                            );
                            let (_, p) = apply_gpos_at(
                                face,
                                cache,
                                gpos,
                                &nested,
                                starts,
                                target_pos,
                                buf,
                                depth + 1,
                            );
                            pair |= p;
                        }
                    }
                    return (matched.len().max(1), pair);
                }
            }
            PositioningSubtable::ChainContext(chain) => {
                if let Some((matched, records)) =
                    match_chained_context(face, buf, pos, &chain, flags, filter_set)
                {
                    let mut pair = false;
                    for rec in records {
                        let seq_idx = usize::from(rec.sequence_index);
                        if let Some(&target_pos) = matched.as_slice().get(seq_idx)
                            && let Some(nested) = gpos.lookups.get(rec.lookup_list_index)
                        {
                            let starts = cache.gpos_starts(
                                rec.lookup_list_index,
                                &nested,
                                buf[target_pos].glyph_id,
                            );
                            let (_, p) = apply_gpos_at(
                                face,
                                cache,
                                gpos,
                                &nested,
                                starts,
                                target_pos,
                                buf,
                                depth + 1,
                            );
                            pair |= p;
                        }
                    }
                    return (matched.len().max(1), pair);
                }
            }
        }
    }
    (0, false)
}

fn find_prev_base(face: &Face<'_>, buf: &[GlyphInfo], pos: usize) -> Option<usize> {
    let gdef = face.tables().gdef;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        let is_mark = gdef
            .and_then(|g| g.glyph_class(buf[i].glyph_id))
            .map_or_else(
                || is_nonspacing_mark(buf[i].codepoint),
                |c| c == GlyphClass::Mark,
            );
        if !is_mark {
            return Some(i);
        }
    }
    None
}

fn find_prev_ligature(face: &Face<'_>, buf: &[GlyphInfo], pos: usize) -> Option<usize> {
    let gdef = face.tables().gdef;
    let mut i = pos;
    while i > 0 {
        i -= 1;
        let cls = gdef.and_then(|g| g.glyph_class(buf[i].glyph_id));
        if cls == Some(GlyphClass::Ligature) || buf[i].lig_id != 0 {
            return Some(i);
        }
        if cls != Some(GlyphClass::Mark) && !is_nonspacing_mark(buf[i].codepoint) {
            return None;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Context & ChainedContext Matching (shared by GSUB and GPOS)
// ---------------------------------------------------------------------------

/// Small-buffer sequence of matched glyph positions for contextual lookups:
/// stores up to 16 positions inline so non-matching candidate rules perform
/// zero heap allocations, spilling to a `Vec` only for longer rules.
enum MatchedPositions {
    Inline { buf: [usize; 16], len: usize },
    Heap(Vec<usize>),
}

impl MatchedPositions {
    fn with_first(first: usize) -> Self {
        let mut buf = [0; 16];
        buf[0] = first;
        Self::Inline { buf, len: 1 }
    }

    fn push(&mut self, pos: usize) {
        match self {
            Self::Inline { buf, len } if *len < buf.len() => {
                buf[*len] = pos;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut vec = Vec::with_capacity(*len + 1);
                vec.extend_from_slice(&buf[..*len]);
                vec.push(pos);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(pos),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Heap(vec) => vec.len(),
        }
    }

    fn as_slice(&self) -> &[usize] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [usize] {
        match self {
            Self::Inline { buf, len } => &mut buf[..*len],
            Self::Heap(vec) => vec.as_mut_slice(),
        }
    }
}

type ContextMatch<'a> = (MatchedPositions, LazyArray16<'a, SequenceLookupRecord>);

fn match_context<'a>(
    face: &Face<'_>,
    buf: &[GlyphInfo],
    pos: usize,
    ctx: &ContextLookup<'a>,
    flags: LookupFlags,
    filter_set: Option<u16>,
) -> Option<ContextMatch<'a>> {
    let skip = (face, flags, filter_set);
    match ctx {
        ContextLookup::Format1 { coverage, sets } => {
            let set = sets.get(coverage.get(buf[pos].glyph_id)?)?;
            set.into_iter().find_map(|rule| {
                let (matched, _) = match_input(skip, buf, pos, rule.input, same_glyph)?;
                Some((matched, rule.lookups))
            })
        }
        ContextLookup::Format2 {
            coverage,
            classes,
            sets,
        } => {
            coverage.get(buf[pos].glyph_id)?;
            let set = sets.get(classes.get(buf[pos].glyph_id))?;
            let in_class = |glyph: GlyphId, class: u16| classes.get(glyph) == class;
            set.into_iter().find_map(|rule| {
                let (matched, _) = match_input(skip, buf, pos, rule.input, in_class)?;
                Some((matched, rule.lookups))
            })
        }
        ContextLookup::Format3 {
            coverage,
            coverages,
            lookups,
        } => {
            coverage.get(buf[pos].glyph_id)?;
            let (matched, _) = match_input(skip, buf, pos, *coverages, covers)?;
            Some((matched, *lookups))
        }
    }
}

fn match_chained_context<'a>(
    face: &Face<'_>,
    buf: &[GlyphInfo],
    pos: usize,
    chain: &ChainedContextLookup<'a>,
    flags: LookupFlags,
    filter_set: Option<u16>,
) -> Option<ContextMatch<'a>> {
    let skip = (face, flags, filter_set);
    match chain {
        ChainedContextLookup::Format1 { coverage, sets } => {
            let set = sets.get(coverage.get(buf[pos].glyph_id)?)?;
            set.into_iter().find_map(|rule| {
                let (matched, cursor) = match_input(skip, buf, pos, rule.input, same_glyph)?;
                (match_backtrack(skip, buf, pos, rule.backtrack, same_glyph)
                    && match_lookahead(skip, buf, cursor, rule.lookahead, same_glyph))
                .then_some((matched, rule.lookups))
            })
        }
        ChainedContextLookup::Format2 {
            coverage,
            backtrack_classes,
            input_classes,
            lookahead_classes,
            sets,
        } => {
            coverage.get(buf[pos].glyph_id)?;
            let set = sets.get(input_classes.get(buf[pos].glyph_id))?;
            let in_input = |glyph: GlyphId, class: u16| input_classes.get(glyph) == class;
            let in_backtrack = |glyph: GlyphId, class: u16| backtrack_classes.get(glyph) == class;
            let in_lookahead = |glyph: GlyphId, class: u16| lookahead_classes.get(glyph) == class;
            set.into_iter().find_map(|rule| {
                let (matched, cursor) = match_input(skip, buf, pos, rule.input, in_input)?;
                (match_backtrack(skip, buf, pos, rule.backtrack, in_backtrack)
                    && match_lookahead(skip, buf, cursor, rule.lookahead, in_lookahead))
                .then_some((matched, rule.lookups))
            })
        }
        ChainedContextLookup::Format3 {
            coverage,
            backtrack_coverages,
            input_coverages,
            lookahead_coverages,
            lookups,
        } => {
            // `coverage` is the first input glyph; `input_coverages` the rest.
            coverage.get(buf[pos].glyph_id)?;
            let (matched, cursor) = match_input(skip, buf, pos, *input_coverages, covers)?;
            (match_backtrack(skip, buf, pos, *backtrack_coverages, covers)
                && match_lookahead(skip, buf, cursor, *lookahead_coverages, covers))
            .then_some((matched, *lookups))
        }
    }
}

/// What decides which glyphs a lookup skips: the face (for GDEF classes),
/// the lookup flags and the mark filtering set.
type Skip<'f, 'd> = (&'f Face<'d>, LookupFlags, Option<u16>);

fn same_glyph(glyph: GlyphId, expected: u16) -> bool {
    glyph.0 == expected
}

fn covers(glyph: GlyphId, coverage: Coverage<'_>) -> bool {
    coverage.get(glyph).is_some()
}

/// Matches `items` against the glyphs after `pos`, skipping those the
/// lookup ignores. Returns the matched positions (`pos` first) and the
/// position after the last one.
fn match_input<T>(
    (face, flags, filter_set): Skip<'_, '_>,
    buf: &[GlyphInfo],
    pos: usize,
    items: impl IntoIterator<Item = T>,
    matches: impl Fn(GlyphId, T) -> bool,
) -> Option<(MatchedPositions, usize)> {
    let mut matched = MatchedPositions::with_first(pos);
    let mut cursor = pos + 1;
    for item in items {
        let next_pos = next_non_skipped(face, buf, cursor, flags, filter_set)?;
        if !matches(buf[next_pos].glyph_id, item) {
            return None;
        }
        matched.push(next_pos);
        cursor = next_pos + 1;
    }
    Some((matched, cursor))
}

/// Matches `items` against the glyphs before `pos`, nearest first.
fn match_backtrack<T>(
    (face, flags, filter_set): Skip<'_, '_>,
    buf: &[GlyphInfo],
    pos: usize,
    items: impl IntoIterator<Item = T>,
    matches: impl Fn(GlyphId, T) -> bool,
) -> bool {
    let mut b_cursor = pos as isize - 1;
    for item in items {
        match prev_non_skipped(face, buf, b_cursor, flags, filter_set) {
            Some(prev_pos) if matches(buf[prev_pos].glyph_id, item) => {
                b_cursor = prev_pos as isize - 1;
            }
            _ => return false,
        }
    }
    true
}

/// Matches `items` against the glyphs from `start` on.
fn match_lookahead<T>(
    (face, flags, filter_set): Skip<'_, '_>,
    buf: &[GlyphInfo],
    start: usize,
    items: impl IntoIterator<Item = T>,
    matches: impl Fn(GlyphId, T) -> bool,
) -> bool {
    let mut l_cursor = start;
    for item in items {
        match next_non_skipped(face, buf, l_cursor, flags, filter_set) {
            Some(next_pos) if matches(buf[next_pos].glyph_id, item) => {
                l_cursor = next_pos + 1;
            }
            _ => return false,
        }
    }
    true
}

fn legacy_kerning(face: &Face<'_>, left: GlyphId, right: GlyphId) -> i32 {
    face.tables()
        .kern
        .into_iter()
        .flat_map(|table| table.subtables)
        .filter(|table| table.horizontal && !table.variable && !table.has_cross_stream)
        .find_map(|table| table.glyphs_kerning(left, right))
        .map_or(0, i32::from)
}

// ---------------------------------------------------------------------------
// Script-specific shaping: Arabic Joining
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum JoiningType {
    /// Non-joining (spaces, punctuation, Hamza, ZWNJ)
    U,
    /// Transparent (combining marks / harakat)
    T,
    /// Join-causing (Tatweel U+0640, ZWJ U+200D)
    C,
    /// Right-joining (joins to previous only: Alef, Dal, Reh, Waw, Teh Marbuta...)
    R,
    /// Dual-joining (joins to both previous and next: Beh, Seen, Lam, Meem, Yeh...)
    D,
}

impl JoiningType {
    const fn joins_left(self) -> bool {
        matches!(self, Self::D | Self::C)
    }

    const fn joins_right(self) -> bool {
        matches!(self, Self::D | Self::R | Self::C)
    }
}

fn arabic_joining_type(ch: char) -> JoiningType {
    let cp = ch as u32;
    if is_nonspacing_mark(ch) {
        return JoiningType::T;
    }
    match cp {
        0x200D | 0x0640 => JoiningType::C,
        0x200C => JoiningType::U,
        // Right-joining Arabic letters (Alef family, Teh Marbuta, Dal/Thal, Reh/Zain, Waw, Alef Maksura...)
        0x0622..=0x0625
        | 0x0627
        | 0x0629
        | 0x062F..=0x0632
        | 0x0648
        | 0x0671..=0x0673
        | 0x0675..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C3..=0x06CB
        | 0x06CD
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF
        | 0x0759..=0x075B
        | 0x076B..=0x076C
        | 0x0771
        | 0x0773..=0x0774
        | 0x0778..=0x0779 => JoiningType::R,
        // Dual-joining Arabic letters
        0x0626
        | 0x0628
        | 0x062A..=0x062E
        | 0x0633..=0x063F
        | 0x0641..=0x0647
        | 0x0649..=0x064A
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1..=0x06C2
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF
        | 0x0750..=0x0758
        | 0x075C..=0x076A
        | 0x076D..=0x0770
        | 0x0772
        | 0x0775..=0x0777
        | 0x077A..=0x077F => JoiningType::D,
        _ => JoiningType::U,
    }
}

fn apply_arabic_joining(buf: &mut [GlyphInfo]) {
    let types: Vec<JoiningType> = buf
        .iter()
        .map(|g| arabic_joining_type(g.codepoint))
        .collect();
    for i in 0..buf.len() {
        let cur = types[i];
        if matches!(cur, JoiningType::U | JoiningType::T | JoiningType::C) {
            continue;
        }
        let prev_joins = (0..i)
            .rev()
            .find(|&j| types[j] != JoiningType::T)
            .is_some_and(|j| types[j].joins_left());
        let next_joins = (i + 1..buf.len())
            .find(|&j| types[j] != JoiningType::T)
            .is_some_and(|j| types[j].joins_right());

        let form_mask = match (
            prev_joins && cur.joins_right(),
            next_joins && cur.joins_left(),
        ) {
            (false, false) => MASK_ISOL,
            (false, true) => MASK_INIT,
            (true, true) => MASK_MEDI,
            (true, false) => MASK_FINA,
        };
        buf[i].mask |= form_mask;
    }
}

// ---------------------------------------------------------------------------
// Script-specific shaping: Indic (Devanagari, Bengali, Tamil, etc.)
// ---------------------------------------------------------------------------

fn indic_virama(script: Script) -> char {
    match script {
        Script::Devanagari => '\u{094D}',
        Script::Bengali => '\u{09CD}',
        Script::Gurmukhi => '\u{0A4D}',
        Script::Gujarati => '\u{0ACD}',
        Script::Oriya => '\u{0B4D}',
        Script::Tamil => '\u{0BCD}',
        Script::Telugu => '\u{0C4D}',
        Script::Kannada => '\u{0CCD}',
        Script::Malayalam => '\u{0D4D}',
        Script::Sinhala => '\u{0DCA}',
        _ => '\0',
    }
}

fn indic_ra(script: Script) -> char {
    match script {
        Script::Devanagari => '\u{0930}',
        Script::Bengali => '\u{09B0}',
        Script::Gujarati => '\u{0AB0}',
        Script::Oriya => '\u{0B30}',
        Script::Telugu => '\u{0C30}',
        Script::Kannada => '\u{0CB0}',
        Script::Malayalam => '\u{0D30}',
        _ => '\0',
    }
}

fn is_indic_consonant(ch: char, script: Script) -> bool {
    let cp = ch as u32;
    match script {
        Script::Devanagari => matches!(cp, 0x0915..=0x0939 | 0x0958..=0x095F),
        Script::Bengali => matches!(cp, 0x0995..=0x09B9 | 0x09DC..=0x09DF | 0x09F0..=0x09F1),
        Script::Gurmukhi => matches!(cp, 0x0A15..=0x0A39 | 0x0A59..=0x0A5E),
        Script::Gujarati => matches!(cp, 0x0A95..=0x0AB9),
        Script::Oriya => matches!(cp, 0x0B15..=0x0B39 | 0x0B5C..=0x0B5F),
        Script::Tamil => matches!(cp, 0x0B95..=0x0BB9),
        Script::Telugu => matches!(cp, 0x0C15..=0x0C39),
        Script::Kannada => matches!(cp, 0x0C95..=0x0CB9),
        Script::Malayalam => matches!(cp, 0x0D15..=0x0D3A),
        Script::Sinhala => matches!(cp, 0x0D9A..=0x0DC6),
        _ => false,
    }
}

fn is_indic_pre_base_matra(ch: char) -> bool {
    matches!(
        ch as u32,
        0x093F // Devanagari vowel sign I
        | 0x094E // Devanagari prishthamatra E
        | 0x09BF // Bengali I
        | 0x09C7 // Bengali E
        | 0x09C8 // Bengali AI
        | 0x0A3F // Gurmukhi I
        | 0x0ABF // Gujarati I
        | 0x0B47 // Oriya E
        | 0x0BC6 // Tamil E
        | 0x0BC7 // Tamil EE
        | 0x0BC8 // Tamil AI
        | 0x0D46 // Malayalam E
        | 0x0D47 // Malayalam EE
        | 0x0D48 // Malayalam AI
        | 0x0DD9 // Sinhala kombuva
        | 0x0DDA
        | 0x0DDB
    )
}

fn pre_shape_indic(buf: &mut [GlyphInfo], script: Script) {
    let virama = indic_virama(script);
    let ra = indic_ra(script);
    if virama == '\0' {
        return;
    }

    let mut i = 0;
    while i < buf.len() {
        // Detect syllable: optional (Ra + Virama) reph, then consonant(s) joined by Virama.
        if !is_indic_consonant(buf[i].codepoint, script) {
            i += 1;
            continue;
        }
        let mut syl_start = i;
        // Reph: Ra + Virama followed by another consonant.
        if buf[i].codepoint == ra
            && i + 2 < buf.len()
            && buf[i + 1].codepoint == virama
            && is_indic_consonant(buf[i + 2].codepoint, script)
        {
            buf[i].mask |= MASK_RPHF;
            buf[i + 1].mask |= MASK_RPHF;
            buf[i].is_reph = true;
            syl_start = i + 2;
        }

        // Find the last consonant in the consonant+virama chain (the base consonant).
        let mut cur = syl_start;
        let mut last_cons = syl_start;
        while cur + 2 < buf.len()
            && buf[cur + 1].codepoint == virama
            && is_indic_consonant(buf[cur + 2].codepoint, script)
        {
            // Preceding consonant+virama gets `half` (and `blwf`/`pstf`/`pref` for post-base).
            buf[cur].mask |= MASK_HALF;
            buf[cur + 1].mask |= MASK_HALF | MASK_BLWF | MASK_PSTF | MASK_PREF;
            buf[cur + 2].mask |= MASK_BLWF | MASK_PSTF | MASK_PREF;
            cur += 2;
            last_cons = cur;
        }
        i = last_cons + 1;
    }
}

fn post_shape_indic_reorder(buf: &mut [GlyphInfo], script: Script) {
    // 1. Move pre-base matra (e.g., Devanagari ि U+093F) before its base consonant cluster.
    let mut i = 1;
    while i < buf.len() {
        if is_indic_pre_base_matra(buf[i].codepoint) {
            // Walk back over the base consonant cluster (all glyphs sharing or immediately preceding).
            let mut target = i;
            while target > 0 {
                let prev = target - 1;
                if is_indic_consonant(buf[prev].codepoint, script)
                    || buf[prev].codepoint == indic_virama(script)
                    || buf[prev].mask & MASK_HALF != 0
                {
                    target = prev;
                    if prev > 0
                        && buf[prev - 1].codepoint != indic_virama(script)
                        && buf[prev - 1].mask & MASK_HALF == 0
                    {
                        break;
                    }
                } else {
                    break;
                }
            }
            if target < i {
                let matra = buf[i];
                for j in (target..i).rev() {
                    buf[j + 1] = buf[j];
                }
                buf[target] = matra;
            }
        }
        i += 1;
    }

    // 2. Move substituted Reph glyph after its base consonant (and any following matra).
    let mut j = 0;
    while j + 1 < buf.len() {
        if buf[j].is_reph {
            let mut dest = j + 1;
            while dest + 1 < buf.len()
                && !is_indic_consonant(buf[dest + 1].codepoint, script)
                && !buf[dest + 1].codepoint.is_whitespace()
            {
                dest += 1;
            }
            let reph = buf[j];
            for k in j..dest {
                buf[k] = buf[k + 1];
            }
            buf[dest] = reph;
            buf[dest].is_reph = false;
            j = dest + 1;
        } else {
            j += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Script-specific shaping: Thai SARA AM decomposition
// ---------------------------------------------------------------------------

fn pre_shape_thai(face: &Face<'_>, buf: &mut Vec<GlyphInfo>) {
    // Thai SARA AM (U+0E33) preceded by a tone mark (U+0E48..=U+0E4B) decomposes
    // into NIKHAHIT (U+0E4D) + tone mark + SARA AA (U+0E32) so the tone mark
    // attaches above the nikhahit and sara aa follows on the right.
    let Some(nikhahit_gid) = face.glyph_index('\u{0E4D}') else {
        return;
    };
    let Some(sara_aa_gid) = face.glyph_index('\u{0E32}') else {
        return;
    };
    let mut i = 0;
    while i < buf.len() {
        if buf[i].codepoint == '\u{0E33}'
            && i > 0
            && matches!(buf[i - 1].codepoint, '\u{0E48}'..='\u{0E4B}')
        {
            let tone = buf[i - 1];
            let am = buf[i];
            let mut nik = am;
            nik.codepoint = '\u{0E4D}';
            nik.glyph_id = nikhahit_gid;
            let mut aa = am;
            aa.codepoint = '\u{0E32}';
            aa.glyph_id = sara_aa_gid;
            buf[i - 1] = nik;
            buf[i] = tone;
            buf.insert(i + 1, aa);
            i += 2;
        } else {
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Unicode helper predicates
// ---------------------------------------------------------------------------

/// Nonspacing combining marks (`Mn`) and variation selectors: the one
/// table behind mark positioning, Arabic joining (transparent) and the
/// BiDi `NSM` class.
pub(crate) fn is_nonspacing_mark(ch: char) -> bool {
    matches!(
        ch as u32,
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
            | 0xE0100..=0xE01EF
    )
}

pub(crate) fn is_default_ignorable(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_font::{Bytes, TestFont};

    #[test]
    fn arabic_joining_assigns_init_medi_fina_and_isol_around_right_joiners() {
        // "مرحبا" = Meem(D) + Reh(R) + Hah(D) + Beh(D) + Alef(R)
        // Expected: Meem=init, Reh=fina, Hah=init, Beh=medi, Alef=fina
        let chars: Vec<char> = "مرحبا".chars().collect();
        let mut buf: Vec<GlyphInfo> = chars
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                GlyphInfo::from_input(ShapeInput {
                    ch,
                    glyph_id: GlyphId(i as u16 + 1),
                    cluster: i as u32,
                })
            })
            .collect();
        apply_arabic_joining(&mut buf);
        assert_ne!(buf[0].mask & MASK_INIT, 0, "Meem should be initial");
        assert_ne!(buf[1].mask & MASK_FINA, 0, "Reh should be final");
        assert_ne!(
            buf[2].mask & MASK_INIT,
            0,
            "Hah after Reh should be initial"
        );
        assert_ne!(buf[3].mask & MASK_MEDI, 0, "Beh should be medial");
        assert_ne!(buf[4].mask & MASK_FINA, 0, "Alef should be final");

        // Transparent harakat are skipped: Beh(D) + Fatha(T) + Alef(R) -> Beh=init, Fatha=transparent, Alef=fina.
        let chars = ['\u{0628}', '\u{064E}', '\u{0627}'];
        let mut buf: Vec<GlyphInfo> = chars
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                GlyphInfo::from_input(ShapeInput {
                    ch,
                    glyph_id: GlyphId(i as u16 + 1),
                    cluster: i as u32,
                })
            })
            .collect();
        apply_arabic_joining(&mut buf);
        assert_ne!(buf[0].mask & MASK_INIT, 0);
        assert_eq!(
            buf[1].mask & (MASK_ISOL | MASK_INIT | MASK_MEDI | MASK_FINA),
            0
        );
        assert_ne!(buf[2].mask & MASK_FINA, 0);
    }

    #[test]
    fn indic_reorders_pre_base_matra_before_base_consonant() {
        // Devanagari "कि" = Ka (U+0915) + Matra I (U+093F)
        let mut buf = vec![
            GlyphInfo::from_input(ShapeInput {
                ch: '\u{0915}',
                glyph_id: GlyphId(10),
                cluster: 0,
            }),
            GlyphInfo::from_input(ShapeInput {
                ch: '\u{093F}',
                glyph_id: GlyphId(20),
                cluster: 3,
            }),
        ];
        pre_shape_indic(&mut buf, Script::Devanagari);
        post_shape_indic_reorder(&mut buf, Script::Devanagari);
        assert_eq!(
            buf[0].codepoint, '\u{093F}',
            "Matra I should reorder before Ka"
        );
        assert_eq!(buf[1].codepoint, '\u{0915}');
    }

    /// A `calt` GSUB of one coverage-based contextual rule: glyph 1 before
    /// glyph 2 becomes glyph 4 (`chained`: only when glyph 3 follows).
    fn contextual_gsub(chained: bool) -> Vec<u8> {
        let mut coverages = Vec::new();
        for glyph in [1, 2, 3] {
            coverages.push(1u16); // Format 1, one glyph.
            coverages.extend([1, glyph]);
        }
        let mut rule: Vec<u16> = if chained {
            // Format, no backtrack, two inputs, one lookahead, one record.
            let at = 2 * 10;
            vec![3, 0, 2, at, at + 6, 1, at + 12, 1, 0, 1]
        } else {
            let at = 2 * 7;
            vec![3, 2, 1, at, at + 6, 0, 1]
        };
        rule.extend(coverages);
        let kind = if chained { 6 } else { 5 };
        let second = 6 + 8 + 2 * rule.len() as u16;
        let mut table = Bytes::new();
        table.u16(1).u16(0).u16(10).u16(30).u16(44);
        // Scripts: DFLT, with one feature.
        table.u16(1).bytes(b"DFLT").u16(8);
        table.u16(4).u16(0).u16(0).u16(0xffff).u16(1).u16(0);
        // Features: calt, with lookup 0.
        table.u16(1).bytes(b"calt").u16(8).u16(0).u16(1).u16(0);
        // Lookups: the rule, and the substitution it applies.
        table.u16(2).u16(6).u16(second);
        table.u16(kind).u16(0).u16(1).u16(8);
        for value in rule {
            table.u16(value);
        }
        table.u16(1).u16(0).u16(1).u16(8);
        // Adds 3 to glyphs 1 and 2, so a rule applied at the wrong one shows.
        table.u16(1).u16(6).u16(3).u16(1).u16(2).u16(1).u16(2);
        table.0
    }

    #[test]
    fn coverage_rules_match_their_first_glyph_and_what_follows() {
        for chained in [false, true] {
            let font = TestFont::new(&[(0x61, 1), (0x62, 2), (0x63, 3)], &[500; 6])
                .with_table(*b"GSUB", contextual_gsub(chained))
                .build();
            let face = Face::parse(&font, 0).unwrap();
            let shape = |text: &str| -> Vec<u16> {
                let inputs: Vec<ShapeInput> = text
                    .char_indices()
                    .map(|(i, ch)| ShapeInput {
                        ch,
                        glyph_id: face.glyph_index(ch).unwrap(),
                        cluster: i as u32,
                    })
                    .collect();
                shape_run(
                    &face,
                    &mut ShapeCache::default(),
                    &inputs,
                    Script::Common,
                    false,
                    false,
                )
                .iter()
                .map(|glyph| glyph.glyph_id.0)
                .collect()
            };
            assert_eq!(shape("abc"), [4, 2, 3], "chained {chained}");
            assert_eq!(shape("cabc"), [3, 4, 2, 3], "chained {chained}");
            // The second glyph matches but the first does not.
            assert_eq!(shape("bbc"), [2, 2, 3], "chained {chained}");
            let without = if chained { [1, 2, 2] } else { [4, 2, 2] };
            assert_eq!(shape("abb"), without, "chained {chained}");
        }
    }
}

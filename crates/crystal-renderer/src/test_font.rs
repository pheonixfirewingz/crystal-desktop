//! Minimal TrueType fonts built in memory, for tests that need exact
//! glyph ids, advances and lookups without a system font. Built only for
//! this crate's tests and for crates that enable the `test-fixtures`
//! feature in their dev-dependencies.

/// A big-endian byte writer for font tables.
#[derive(Clone, Debug, Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }

    fn pad4(&mut self) {
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0);
        }
    }
}

/// A TrueType font with a 1000-unit em, ascender 800 and descender -200.
#[derive(Clone, Debug)]
pub struct TestFont {
    cmap: Vec<(u16, u16)>,
    advances: Vec<u16>,
    outlines: Vec<Vec<u8>>,
    tables: Vec<([u8; 4], Vec<u8>)>,
}

impl TestFont {
    /// A font mapping each `(code point, glyph)` of `cmap` (BMP only), with
    /// one advance per glyph; glyph 0 is `.notdef`. Glyphs have no
    /// outline until [`Self::with_outline`].
    pub fn new(cmap: &[(u16, u16)], advances: &[u16]) -> Self {
        Self {
            cmap: cmap.to_vec(),
            advances: advances.to_vec(),
            outlines: vec![Vec::new(); advances.len()],
            tables: Vec::new(),
        }
    }

    /// Gives `glyph` a `glyf` outline (see [`rect_outline`]).
    pub fn with_outline(mut self, glyph: u16, outline: Vec<u8>) -> Self {
        self.outlines[usize::from(glyph)] = outline;
        self
    }

    /// Adds a table (`GSUB`, `COLR`, `CPAL`, ...) as is.
    pub fn with_table(mut self, tag: [u8; 4], data: Vec<u8>) -> Self {
        self.tables.push((tag, data));
        self
    }

    /// The font file.
    pub fn build(&self) -> Vec<u8> {
        let glyphs = self.advances.len() as u16;
        let max_advance = self.advances.iter().copied().max().unwrap_or(0);

        let mut cmap = Bytes::new();
        cmap.u16(0).u16(1).u16(3).u16(1).u32(12);
        let mut codes = self.cmap.clone();
        codes.push((0xFFFF, 0));
        let seg_count = codes.len() as u16;
        let entry_selector = 15 - seg_count.leading_zeros() as u16;
        let search_range = 2 << entry_selector;
        cmap.u16(4)
            .u16(16 + seg_count * 8)
            .u16(0)
            .u16(seg_count * 2)
            .u16(search_range)
            .u16(entry_selector)
            .u16(seg_count * 2 - search_range);
        for &(cp, _) in &codes {
            cmap.u16(cp);
        }
        cmap.u16(0);
        for &(cp, _) in &codes {
            cmap.u16(cp);
        }
        for &(cp, gid) in &codes {
            let delta = if cp == 0xFFFF {
                1
            } else {
                (i32::from(gid) - i32::from(cp)) as i16
            };
            cmap.i16(delta);
        }
        for _ in &codes {
            cmap.u16(0);
        }

        let mut head = Bytes::new();
        head.u16(1)
            .u16(0)
            .u32(0x0001_0000)
            .u32(0)
            .u32(0x5F0F_3CF5)
            .u16(0x0003)
            .u16(1000)
            .bytes(&[0; 16])
            .i16(0)
            .i16(0)
            .i16(max_advance as i16)
            .i16(800)
            .u16(0)
            .u16(8)
            .i16(2)
            .i16(1) // indexToLocFormat: long offsets
            .i16(0);

        let mut hhea = Bytes::new();
        hhea.u16(1)
            .u16(0)
            .i16(800)
            .i16(-200)
            .i16(0)
            .u16(max_advance)
            .i16(0)
            .i16(0)
            .i16(max_advance as i16)
            .i16(1)
            .i16(0)
            .i16(0)
            .bytes(&[0; 8])
            .i16(0)
            .u16(glyphs);

        let mut hmtx = Bytes::new();
        for &advance in &self.advances {
            hmtx.u16(advance).i16(0);
        }

        let mut maxp = Bytes::new();
        maxp.u32(0x0001_0000).u16(glyphs);
        maxp.0.resize(32, 0);

        let mut glyf = Bytes::new();
        let mut loca = Bytes::new();
        for outline in &self.outlines {
            loca.u32(glyf.0.len() as u32);
            glyf.bytes(outline).pad4();
        }
        loca.u32(glyf.0.len() as u32);
        if glyf.0.is_empty() {
            glyf.u32(0);
        }

        let mut tables = self.tables.clone();
        tables.extend([
            (*b"cmap", cmap.0),
            (*b"glyf", glyf.0),
            (*b"head", head.0),
            (*b"hhea", hhea.0),
            (*b"hmtx", hmtx.0),
            (*b"loca", loca.0),
            (*b"maxp", maxp.0),
        ]);
        tables.sort_by_key(|(tag, _)| *tag);

        let count = tables.len() as u16;
        let entry_selector = 15 - count.leading_zeros() as u16;
        let search_range = 16 << entry_selector;
        let mut sfnt = Bytes::new();
        sfnt.u32(0x0001_0000)
            .u16(count)
            .u16(search_range)
            .u16(entry_selector)
            .u16(count * 16 - search_range);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.bytes(tag)
                .u32(0)
                .u32(offset as u32)
                .u32(data.len() as u32);
            offset += data.len().next_multiple_of(4);
        }
        for (_, data) in &tables {
            sfnt.bytes(data).pad4();
        }
        sfnt.0
    }
}

/// A `glyf` outline: one rectangle, in font units.
pub fn rect_outline(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<u8> {
    let mut g = Bytes::new();
    g.i16(1) // one contour
        .i16(x0)
        .i16(y0)
        .i16(x1)
        .i16(y1)
        .u16(3) // its last point
        .u16(0) // no instructions
        .bytes(&[0x01; 4]); // four on-curve points
    let (dx, dy) = (x1 - x0, y1 - y0);
    for v in [x0, dx, 0, -dx] {
        g.i16(v);
    }
    for v in [y0, 0, dy, 0] {
        g.i16(v);
    }
    g.0
}

/// A `GSUB` table whose one `feature` (default script) substitutes each
/// `(from, to)` glyph pair, `from` ascending.
pub fn single_substitution_gsub(feature: [u8; 4], pairs: &[(u16, u16)]) -> Vec<u8> {
    let count = pairs.len() as u16;
    let mut gsub = Bytes::new();
    gsub.u16(1).u16(0); // version 1.0
    gsub.u16(10).u16(30).u16(44); // script, feature and lookup lists
    // ScriptList: DFLT with a default LangSys using feature 0.
    gsub.u16(1).bytes(b"DFLT").u16(8);
    gsub.u16(4).u16(0);
    gsub.u16(0).u16(0xFFFF).u16(1).u16(0);
    // FeatureList: `feature` -> lookup 0.
    gsub.u16(1).bytes(&feature).u16(8);
    gsub.u16(0).u16(1).u16(0);
    // LookupList: one single substitution lookup.
    gsub.u16(1).u16(4);
    gsub.u16(1).u16(0).u16(1).u16(8);
    // SingleSubst format 2, coverage right after the substitutes.
    gsub.u16(2).u16(6 + 2 * count).u16(count);
    for &(_, to) in pairs {
        gsub.u16(to);
    }
    // Coverage format 1.
    gsub.u16(1).u16(count);
    for &(from, _) in pairs {
        gsub.u16(from);
    }
    gsub.0
}

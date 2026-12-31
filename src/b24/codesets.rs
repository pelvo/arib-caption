//! The graphic sets a statement body can designate, and the escape-sequence
//! final bytes that select them (ARIB STD-B24 part 2, table 7-3).

/// A character repertoire that can be designated into G0..G3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicSet {
    /// Two-byte JIS X 0208 kanji plus ARIB additional symbols.
    Kanji,
    /// One-byte alphanumeric repertoire.
    Alphanumeric,
    /// One-byte SBTVD Latin extension repertoire.
    LatinExtension,
    /// One-byte SBTVD Latin special repertoire.
    LatinSpecial,
    /// One-byte hiragana repertoire.
    Hiragana,
    /// One-byte katakana repertoire.
    Katakana,
    /// One-byte mosaic A block graphics.
    MosaicA,
    /// One-byte mosaic B block graphics.
    MosaicB,
    /// One-byte mosaic C block graphics.
    MosaicC,
    /// One-byte mosaic D block graphics.
    MosaicD,
    /// One-byte proportional alphanumeric repertoire.
    ProportionalAlphanumeric,
    /// One-byte proportional hiragana repertoire.
    ProportionalHiragana,
    /// One-byte proportional katakana repertoire.
    ProportionalKatakana,
    /// One-byte JIS X 0201 katakana repertoire.
    JisX0201Katakana,
    /// Two-byte JIS X 0213 plane 1 kanji repertoire.
    JisX0213Kanji1,
    /// Two-byte JIS X 0213 plane 2 kanji repertoire.
    JisX0213Kanji2,
    /// Two-byte ARIB additional symbols repertoire.
    AdditionalSymbols,
    /// DRCS set `0..=15`. Set `0` is two-byte, the rest are one-byte.
    Drcs(u8),
    /// One-byte macro repertoire.
    Macro,
}

/// A designated set together with how many bytes one of its characters takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Codeset {
    /// Repertoire designated in this G-set slot.
    pub set: GraphicSet,
    /// Encoded byte width per character (`1` or `2`).
    pub bytes: u8,
}

impl Codeset {
    const fn new(set: GraphicSet, bytes: u8) -> Self {
        Self { set, bytes }
    }
}

/// Two-byte kanji codeset (`0x42`).
pub const KANJI: Codeset = Codeset::new(GraphicSet::Kanji, 2);
/// One-byte alphanumeric codeset (`0x4A`).
pub const ALPHANUMERIC: Codeset = Codeset::new(GraphicSet::Alphanumeric, 1);
/// One-byte hiragana codeset (`0x30`).
pub const HIRAGANA: Codeset = Codeset::new(GraphicSet::Hiragana, 1);
/// One-byte katakana codeset (`0x31`).
pub const KATAKANA: Codeset = Codeset::new(GraphicSet::Katakana, 1);
/// One-byte SBTVD Latin extension codeset (`0x4B`).
pub const LATIN_EXTENSION: Codeset = Codeset::new(GraphicSet::LatinExtension, 1);
/// One-byte SBTVD Latin special codeset (`0x4C`).
pub const LATIN_SPECIAL: Codeset = Codeset::new(GraphicSet::LatinSpecial, 1);
/// One-byte macro codeset (`0x70`).
pub const MACRO: Codeset = Codeset::new(GraphicSet::Macro, 1);
/// DRCS-0 is the two-byte set; DRCS-1..15 are one byte each.
pub const DRCS_0: Codeset = Codeset::new(GraphicSet::Drcs(0), 2);
/// One-byte DRCS-1 codeset (`0x41`).
pub const DRCS_1: Codeset = Codeset::new(GraphicSet::Drcs(1), 1);

/// Graphic set for an escape sequence's final byte, e.g. `ESC 0x24 0x42` → kanji.
#[must_use]
pub const fn g_set_by_final(f: u8) -> Option<Codeset> {
    Some(match f {
        0x42 => KANJI,
        0x4a => ALPHANUMERIC,
        0x4b => LATIN_EXTENSION,
        0x4c => LATIN_SPECIAL,
        0x30 => HIRAGANA,
        0x31 => KATAKANA,
        0x32 => Codeset::new(GraphicSet::MosaicA, 1),
        0x33 => Codeset::new(GraphicSet::MosaicB, 1),
        0x34 => Codeset::new(GraphicSet::MosaicC, 1),
        0x35 => Codeset::new(GraphicSet::MosaicD, 1),
        0x36 => Codeset::new(GraphicSet::ProportionalAlphanumeric, 1),
        0x37 => Codeset::new(GraphicSet::ProportionalHiragana, 1),
        0x38 => Codeset::new(GraphicSet::ProportionalKatakana, 1),
        0x49 => Codeset::new(GraphicSet::JisX0201Katakana, 1),
        0x39 => Codeset::new(GraphicSet::JisX0213Kanji1, 2),
        0x3a => Codeset::new(GraphicSet::JisX0213Kanji2, 2),
        0x3b => Codeset::new(GraphicSet::AdditionalSymbols, 2),
        _ => return None,
    })
}

/// Graphic set for a DRCS designation's final byte (`ESC 0x28 0x20 F`).
#[must_use]
pub const fn drcs_set_by_final(f: u8) -> Option<Codeset> {
    match f {
        0x40 => Some(DRCS_0),
        0x41..=0x4f => Some(Codeset::new(GraphicSet::Drcs(f - 0x40), 1)),
        0x70 => Some(MACRO),
        _ => None,
    }
}

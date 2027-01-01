//! The caption model: what a decoded caption *is*, with no opinion about how
//! it gets drawn.
//!
//! This is the seam the whole crate is built around. The decoder produces
//! [`Caption`] values and nothing else; a renderer consumes them and emits
//! `WebVTT`, ASS, or pixels. Ported from libaribcaption's `caption.hpp`, which
//! keeps the same split.
//!
//! Coordinates are in the caption plane the broadcast declared
//! ([`Caption::plane_width`] × [`Caption::plane_height`], typically 960×540
//! for full-seg), origin top-left. A renderer scales that plane onto whatever
//! it is drawing into; nothing here knows the video's real resolution.

/// Colour with straight (non-premultiplied) alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgba {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0` = transparent, `255` = opaque).
    pub a: u8,
}

impl Rgba {
    /// Fully transparent black (`#00000000`).
    pub const TRANSPARENT: Rgba = Rgba::new(0, 0, 0, 0);

    /// Constructs a straight-alpha RGBA colour.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// `0xAARRGGBB`, the form the B24 CLUT tables are written in.
    #[must_use]
    #[inline]
    pub const fn from_argb(argb: u32) -> Self {
        Self {
            r: ((argb >> 16) & 0xff) as u8,
            g: ((argb >> 8) & 0xff) as u8,
            b: (argb & 0xff) as u8,
            a: ((argb >> 24) & 0xff) as u8,
        }
    }

    /// Returns `true` when the alpha channel is zero.
    #[must_use]
    #[inline]
    pub const fn is_transparent(&self) -> bool {
        self.a == 0
    }
}

/// Which stream the caption came from.
///
/// The two live on different PIDs and are decoded by separate instances: a
/// superimpose (emergency crawl, sports score flash) is not a subtitle and
/// must not be merged into the subtitle track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionKind {
    /// `data_identifier` 0x80 — closed caption proper.
    Caption,
    /// `data_identifier` 0x81 — superimpose.
    Superimpose,
}

/// Caption profile, which decides the default code sets and the plane size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Full-seg (ARIB STD-B24 profile A): 960×540 or 720×480 planes.
    A,
    /// One-seg (profile C): a 320×180 plane, DRCS-heavy.
    C,
}

/// How the statement bytes are encoded.
///
/// Japanese ISDB is always [`Encoding::JisB24`]; the others exist because the
/// same standard was adopted in Brazil (Latin) and the Philippines (UTF-8),
/// and the management data says which is in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// ARIB STD-B24 JIS — the 8-bit ISO/IEC 2022 variant.
    JisB24,
    /// ARIB STD-B24 with a UTF-8 code set (TCS = 1).
    Utf8,
    /// ABNT NBR 15606-1 Latin (SBTVD).
    Latin,
}

/// Per-character styling flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "fields mirror the four independent ARIB character style flags directly"
)]
pub struct CharStyle {
    /// Bold weight (`CSI MDF`).
    pub bold: bool,
    /// Italic slant (`CSI MDF`).
    pub italic: bool,
    /// Underline (`STL` / `SPL`).
    pub underline: bool,
    /// Outlined text (ARIB "ornament" / stroke), drawn in [`CaptionChar::stroke_color`].
    pub stroke: bool,
}

impl CharStyle {
    /// Returns `true` when no styling flags are set.
    #[must_use]
    #[inline]
    pub fn is_default(&self) -> bool {
        *self == CharStyle::default()
    }
}

/// Which sides of the character cell carry a rule (ARIB enclosure).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "fields represent the four independent cell borders from ARIB HLC"
)]
pub struct Enclosure {
    /// Top border rule.
    pub top: bool,
    /// Right border rule.
    pub right: bool,
    /// Bottom border rule.
    pub bottom: bool,
    /// Left border rule.
    pub left: bool,
}

impl Enclosure {
    /// Returns `true` when no border sides are enabled.
    #[must_use]
    #[inline]
    pub fn is_none(&self) -> bool {
        *self == Enclosure::default()
    }
}

/// A DRCS glyph: a bitmap the broadcast defined on the fly, for a character
/// that is not in any code set.
///
/// Renderers that draw pixels use [`Drcs::pixels`]; renderers that emit text
/// use [`Drcs::alternative`], which comes from matching [`Drcs::md5`] against
/// a table of glyphs seen in the wild.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drcs {
    /// Glyph width in pixels.
    pub width: u32,
    /// Glyph height in pixels.
    pub height: u32,
    /// Number of distinct coverage levels in the transmitted glyph.
    pub depth: u32,
    /// Bits per pixel occupied in [`Self::pixels`].
    pub depth_bits: u32,
    /// The bitmap exactly as transmitted: `depth_bits` per pixel, packed
    /// most-significant-bit first, row-major, with no padding between rows.
    ///
    /// Kept packed rather than expanded because [`Drcs::md5`] is taken over
    /// these bytes, and that hash is the key a replacement table is written
    /// against. Use [`Drcs::level`] to read a pixel.
    pub pixels: Vec<u8>,
    /// Lowercase hex MD5 of `pixels` — the key the replacement table uses.
    pub md5: String,
    /// The Unicode character this glyph is known to stand for, if known.
    pub alternative: Option<char>,
}

impl Drcs {
    /// The level of one pixel, 0 (background) to `depth - 1` (full ink).
    ///
    /// Most Japanese DRCS is two-level, where this is 0 or 1 and the glyph is a
    /// stencil. Deeper glyphs use the extra levels as coverage, which a
    /// renderer can draw as partial alpha.
    #[must_use]
    #[inline]
    #[optimize(speed)]
    pub fn level(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height || self.depth_bits == 0 || self.depth_bits > 8 {
            std::hint::cold_path();
            return 0;
        }
        let Some(pixel_index) = y.checked_mul(self.width).and_then(|row| row.checked_add(x)) else {
            std::hint::cold_path();
            return 0;
        };
        match self.depth_bits {
            1 => {
                let Some(&byte) = self.pixels.get((pixel_index >> 3) as usize) else {
                    return 0;
                };
                (byte >> (7 - (pixel_index & 7))) & 1
            }
            2 => {
                let Some(bit) = pixel_index.checked_mul(2) else {
                    return 0;
                };
                let Some(&byte) = self.pixels.get((bit >> 3) as usize) else {
                    return 0;
                };
                (byte >> (6 - (bit & 7))) & 0b11
            }
            4 => {
                let Some(bit) = pixel_index.checked_mul(4) else {
                    return 0;
                };
                let Some(&byte) = self.pixels.get((bit >> 3) as usize) else {
                    return 0;
                };
                (byte >> (4 - (bit & 7))) & 0x0f
            }
            8 => self.pixels.get(pixel_index as usize).copied().unwrap_or(0),
            depth_bits => {
                let Some(bit) = pixel_index.checked_mul(depth_bits) else {
                    return 0;
                };
                let mut value = 0u8;
                for i in 0..depth_bits {
                    let Some(at) = bit.checked_add(i) else {
                        return 0;
                    };
                    let Some(&byte) = self.pixels.get((at >> 3) as usize) else {
                        return 0;
                    };
                    let set = (byte >> (7 - (at & 7))) & 1;
                    value = (value << 1) | set;
                }
                value
            }
        }
    }
}

/// What a [`CaptionChar`] carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CharBody {
    /// An ordinary character. `pua` is the Private Use Area codepoint for ARIB
    /// additional symbols (gaiji): most map into Unicode 5.2, but fonts that
    /// predate it only carry the PUA code, so both are kept.
    Text {
        /// Decoded UTF-8 text for the character cell.
        text: String,
        /// Optional Private Use Area alias for ARIB additional symbols.
        pua: Option<char>,
    },
    /// A DRCS glyph, keyed into [`Caption::drcs`] by this code.
    Drcs {
        /// DRCS code key into [`Caption::drcs`].
        code: u32,
    },
    /// A DRCS glyph a replacement table resolved to a real character. The code
    /// is kept so a pixel renderer can still draw the original.
    DrcsReplaced {
        /// Replacement text resolved for the glyph.
        text: String,
        /// Original DRCS code key into [`Caption::drcs`].
        code: u32,
    },
}

/// One character cell, positioned in the caption plane.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionChar {
    /// Character payload (Unicode text or DRCS reference).
    pub body: CharBody,
    /// Left coordinate in caption-plane dots.
    pub x: i32,
    /// Top coordinate in caption-plane dots.
    pub y: i32,
    /// Nominal unscaled glyph width in dots.
    pub char_width: i32,
    /// Nominal unscaled glyph height in dots.
    pub char_height: i32,
    /// Unscaled horizontal spacing between cells in dots.
    pub char_horizontal_spacing: i32,
    /// Unscaled vertical spacing between lines in dots.
    pub char_vertical_spacing: i32,
    /// Horizontal scale factor (`0.5`, `1.0`, or `2.0`).
    pub char_horizontal_scale: f32,
    /// Vertical scale factor (`0.5`, `1.0`, or `2.0`).
    pub char_vertical_scale: f32,
    /// Foreground text colour.
    pub text_color: Rgba,
    /// Cell background fill colour.
    pub back_color: Rgba,
    /// Outline stroke colour (active when `style.stroke` is set).
    pub stroke_color: Rgba,
    /// Emphasis and outline flags.
    pub style: CharStyle,
    /// Cell border enclosure flags.
    pub enclosure: Enclosure,
}

impl CaptionChar {
    /// Width of the cell including spacing and scaling — what advances the pen.
    #[must_use]
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "ARIB cell metrics are bounded caption-plane dot counts scaled by small exact ratios"
    )]
    pub fn section_width(&self) -> i32 {
        ((f64::from(self.char_width) + f64::from(self.char_horizontal_spacing))
            * f64::from(self.char_horizontal_scale))
        .floor() as i32
    }

    /// Height of the cell including spacing and scaling.
    #[must_use]
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "ARIB cell metrics are bounded caption-plane dot counts scaled by small exact ratios"
    )]
    pub fn section_height(&self) -> i32 {
        ((f64::from(self.char_height) + f64::from(self.char_vertical_spacing))
            * f64::from(self.char_vertical_scale))
        .floor() as i32
    }

    /// The text this cell contributes to a plain-text rendering, if any.
    #[must_use]
    #[inline]
    pub fn text(&self) -> Option<&str> {
        match &self.body {
            CharBody::Text { text, .. } | CharBody::DrcsReplaced { text, .. } => Some(text),
            CharBody::Drcs { .. } => None,
        }
    }
}

/// The character and line progression of one caption region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WritingMode {
    /// Characters progress left-to-right; lines progress top-to-bottom.
    #[default]
    HorizontalTb,
    /// Characters progress top-to-bottom; columns progress right-to-left.
    VerticalRl,
}

/// A contiguous run of characters on one character path — the unit a renderer
/// positions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionRegion {
    /// Character cells belonging to this region in reading order.
    pub chars: Vec<CaptionChar>,
    /// Region left coordinate in caption-plane dots.
    pub x: i32,
    /// Region top coordinate in caption-plane dots.
    pub y: i32,
    /// Region bounding width in caption-plane dots.
    pub width: i32,
    /// Region bounding height in caption-plane dots.
    pub height: i32,
    /// Writing direction of this region.
    pub writing_mode: WritingMode,
    /// Ruby (furigana): half-height text riding above another region. Text
    /// renderers drop these — inlining them corrupts the sentence — while a
    /// pixel renderer draws them where they were sent.
    pub is_ruby: bool,
}

/// How long a caption stays up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duration {
    /// The broadcast gave no end time: show it until the next caption arrives.
    /// This is the common case, and it is why a renderer cannot emit a cue the
    /// moment it decodes one.
    Indefinite,
    /// Explicit display duration in milliseconds (`TIME` control).
    Millis(u32),
}

/// A decoded caption: everything needed to present one screen of text.
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    /// Whether this came from the caption or superimpose stream.
    pub kind: CaptionKind,
    /// ISO 639-2 code as transmitted, e.g. `*b"jpn"`.
    pub language: [u8; 3],
    /// Plain text of the caption, ruby excluded, lines joined by `\n`.
    pub text: String,
    /// Positioned character regions in presentation order.
    pub regions: Vec<CaptionRegion>,
    /// DRCS glyphs defined for this caption, keyed by [`CharBody::Drcs::code`].
    pub drcs: std::collections::HashMap<u32, Drcs>,
    /// Presentation timestamp in milliseconds, taken from the PES that carried
    /// it. `None` when the caller had no PTS to give.
    pub pts_ms: Option<i64>,
    /// Stated or indefinite display duration.
    pub duration: Duration,
    /// Clear whatever is on screen before presenting this one (CS).
    pub clear_screen: bool,
    /// Declared caption-plane width in dots.
    pub plane_width: i32,
    /// Declared caption-plane height in dots.
    pub plane_height: i32,
    /// The caption asked for a built-in sound to be played.
    pub builtin_sound: Option<u8>,
}

impl Caption {
    /// True when this caption carries nothing to show — a bare clear-screen,
    /// or management data with no statement. Renderers still care: a clear is
    /// how an indefinite caption ends.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    /// The language code as a string, for output formats that want it.
    #[must_use]
    pub fn language_str(&self) -> String {
        String::from_utf8_lossy(&self.language).into_owned()
    }
}

impl Default for Caption {
    fn default() -> Self {
        Self {
            kind: CaptionKind::Caption,
            language: *b"jpn",
            text: String::new(),
            regions: Vec::new(),
            drcs: std::collections::HashMap::new(),
            pts_ms: None,
            duration: Duration::Indefinite,
            clear_screen: false,
            plane_width: 960,
            plane_height: 540,
            builtin_sound: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drcs_level_rejects_depth_bits_outside_one_to_eight() {
        let valid_eight_bit = Drcs {
            width: 1,
            height: 1,
            depth: 256,
            depth_bits: 8,
            pixels: vec![0xab],
            md5: String::new(),
            alternative: None,
        };
        assert_eq!(valid_eight_bit.level(0, 0), 0xab);

        let zero_bits = Drcs {
            depth_bits: 0,
            ..valid_eight_bit.clone()
        };
        assert_eq!(zero_bits.level(0, 0), 0);

        let nine_bits = Drcs {
            depth: 512,
            depth_bits: 9,
            pixels: vec![0xff, 0x80],
            ..valid_eight_bit
        };
        assert_eq!(nine_bits.level(0, 0), 0);
    }

    #[test]
    fn drcs_level_fast_paths_match_bit_extraction_for_all_valid_depths() {
        let pixels = vec![
            0b1011_0100,
            0b1100_1010,
            0b0110_1111,
            0b1001_0011,
            0b0101_1100,
            0b1110_0001,
            0b0011_0110,
            0b1010_0101,
        ];
        for depth_bits in 1..=8u32 {
            let drcs = Drcs {
                width: 4,
                height: 2,
                depth: 1u32 << depth_bits,
                depth_bits,
                pixels: pixels.clone(),
                md5: String::new(),
                alternative: None,
            };
            for y in 0..drcs.height {
                for x in 0..drcs.width {
                    let bit = (y * drcs.width + x) * depth_bits;
                    let mut expected = 0u8;
                    for i in 0..depth_bits {
                        let at = bit + i;
                        let byte = pixels[(at / 8) as usize];
                        expected = (expected << 1) | ((byte >> (7 - (at % 8))) & 1);
                    }
                    assert_eq!(
                        drcs.level(x, y),
                        expected,
                        "depth_bits={depth_bits} ({x},{y})"
                    );
                }
            }
        }
    }
}

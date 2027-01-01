//! ASS: where the caption was, what colour it was, how wide the cells were —
//! the sidecar form for a recording, where a player will honour all of it.
//!
//! The trick that makes this tractable is `PlayResX`/`PlayResY`. Set them to
//! the caption plane the broadcast declared (960×540 for full-seg) and every
//! coordinate in the model goes out unchanged, with libass scaling the whole
//! plane onto whatever the video really is. Nothing here needs to know the
//! video's resolution, which is just as well — the decoder does not either.
//!
//! Two things follow from ARIB laying text out on a fixed cell grid rather than
//! flowing it:
//!
//! - A region is emitted as one `Dialogue` positioned with `\pos`, never as a
//!   line the player is left to place. Letter spacing (`\fsp`) is derived from
//!   the cell advance so the run lands on the grid the broadcast used.
//! - MSZ (half-width) text must be drawn as fullwidth glyphs squeezed to 50%
//!   (`\fscx50`), which is what a television does, and *not* as the halfwidth
//!   characters [`crate::Options::replace_msz_fullwidth_ascii`] substitutes for
//!   text output. A halfwidth glyph advances half an em where the cell expects
//!   a full one, and the line walks off the grid. Decode with that option off
//!   when rendering to ASS.
//!
//! Vertical placement is `\an4` — middle-left — against the centre of the cell,
//! rather than `\an7` against its top. Both are the same for a font whose line
//! box is exactly one em; only `\an4` stays right for a font where it is not.
//!
//! And no font is: `\fs` asks for the *line box*, which a player divides by the
//! font's own `usWinAscent + usWinDescent` to reach an em. A cell's height
//! therefore has to be asked for multiplied back out — see
//! [`DEFAULT_FONT_SIZE_RATIO`], which is the one number here that depends on
//! which font renders the script.
//!
//! DRCS glyphs are drawn rather than substituted. A DRCS character is a bitmap
//! the broadcast defined on the fly for something no code set has, and ASS can
//! draw a bitmap: one `\p1` rectangle per run of set pixels, scaled into the
//! cell. So a caption using them is *right* here without any of the machinery
//! a text renderer would need — no replacement table, no font that has the
//! character — where `WebVTT` can only show 〓.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::model::{Caption, CaptionChar, CaptionRegion, CharBody, Drcs, Rgba};
use crate::render::timeline::Timed;
use crate::render::{push_two_digits, push_u32, push_u64};

/// The font a script names when nothing else is asked for.
///
/// A rounded gothic, because that is what ARIB specifies and what a television
/// draws. This one is the Google Fonts release of the Rounded M+ lineage every
/// ARIB tool used to recommend, which matters because the fonts those tools
/// linked to were on file hosts that have since closed. Glyphs it lacks — the
/// ARIB additional symbols above the BMP, 🈑 and friends — libass fills in from
/// fontconfig's fallback.
///
/// The name is the trap. Google Fonts lists the family as *M PLUS Rounded 1c*
/// and its webfont CSS asks for that, but the `.ttf` you install carries
/// `Rounded Mplus 1c` in its name table, which is what fontconfig matches on
/// and therefore what an ASS `Fontname` has to say. Asking for the other one
/// renders identically to asking for a font that does not exist — measured, by
/// rendering all three.
pub const DEFAULT_FONT: &str = "Rounded Mplus 1c";

/// How much taller than an em [`DEFAULT_FONT`]'s own line box is.
///
/// `Fontsize` in ASS is not the em. libass, following `VSFilter`, scales the face
/// so that the font's `usWinAscent + usWinDescent` comes out at the size asked
/// for — so a 36-unit em has to be *asked for* as 36 × this ratio, and a script
/// that asks for 36 puts a 26-unit glyph in the 36-unit cell it drew a
/// background for. That is what this renderer did until it was measured against
/// libass: text a quarter short of the pitch the broadcast laid out, sitting
/// small and left inside its own box.
///
/// 1.395 is this font's: `usWinAscent` 1075 + `usWinDescent` 320 over an
/// `unitsPerEm` of 1000, read out of the Google Fonts release. Another font
/// wants [`Options::font_size_ratio`] — though the CJK gothics a system
/// substitutes when this one is absent sit around 1.45, close enough to leave a
/// caption a few percent narrow rather than a quarter.
pub const DEFAULT_FONT_SIZE_RATIO: f32 = 1.395;

/// What the caption plane defaults to when a script has no caption to read it
/// from: ARIB STD-B24 profile A.
const DEFAULT_PLANE: (i32, i32) = (960, 540);

/// What a DRCS character falls back to when its glyph was never transmitted.
///
/// GETA is what every ARIB decoder shows for a character it cannot draw. It
/// should be rare here: a glyph that *was* transmitted is drawn as a vector
/// outline rather than substituted, so this is only for a stream that used a
/// DRCS code without defining it.
const GETA: &str = "〓";

/// Configuration for ASS script generation.
#[derive(Clone, Debug)]
pub struct Options {
    /// Font family name written into the `Default` style.
    pub font: String,
    /// The font's line box over its em — see [`DEFAULT_FONT_SIZE_RATIO`]. Every
    /// `\fs` is multiplied by it, because that is what a player divides by.
    pub font_size_ratio: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            font: DEFAULT_FONT.to_string(),
            font_size_ratio: DEFAULT_FONT_SIZE_RATIO,
        }
    }
}

const INLINE_DONE_RECTS: usize = 128;
const INLINE_OPEN_RUNS: usize = 32;
const MAX_EXACT_INTEGER_F64: f64 = 9_007_199_254_740_991.0;

struct SmallBuf<T: Copy + Default, const N: usize> {
    inline: [T; N],
    len: usize,
    spill: Vec<T>,
    spilled: bool,
}

impl<T: Copy + Default, const N: usize> Default for SmallBuf<T, N> {
    fn default() -> Self {
        Self {
            inline: [T::default(); N],
            len: 0,
            spill: Vec::new(),
            spilled: false,
        }
    }
}

impl<T: Copy + Default, const N: usize> SmallBuf<T, N> {
    fn clear(&mut self) {
        self.len = 0;
        self.spill.clear();
        self.spilled = false;
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn as_slice(&self) -> &[T] {
        if self.spilled {
            &self.spill
        } else {
            &self.inline[..self.len]
        }
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
        if self.spilled {
            &mut self.spill
        } else {
            &mut self.inline[..self.len]
        }
    }

    fn push(&mut self, value: T) {
        if self.spilled {
            self.spill.push(value);
        } else if self.len < N {
            self.inline[self.len] = value;
            self.len += 1;
        } else {
            self.spill.clear();
            self.spill.reserve(N + 1);
            self.spill.extend_from_slice(&self.inline);
            self.spill.push(value);
            self.spilled = true;
        }
    }
}

#[derive(Default)]
struct InkScratch {
    done: SmallBuf<(u32, u32, u32, u32), INLINE_DONE_RECTS>,
    runs: [SmallBuf<(u32, u32, u32), INLINE_OPEN_RUNS>; 2],
}

const MAX_PREALLOCATED_ASS_CAPACITY: usize = 4 * 1024 * 1024;
const MAX_ESTIMATED_DRCS_PIXEL_BYTES: usize = 512;

fn estimate_ass_capacity(captions: &[Timed<Caption>], options: &Options) -> usize {
    let mut cap = 512usize.saturating_add(options.font.len());
    for timed in captions {
        for region in &timed.value.regions {
            cap = cap
                .saturating_add(256)
                .saturating_add(region.chars.len().saturating_mul(24));
            for ch in &region.chars {
                if let CharBody::Drcs { code } = ch.body
                    && let Some(glyph) = timed.value.drcs.get(&code)
                    && glyph.width > 0
                    && glyph.height > 0
                    && !glyph.pixels.is_empty()
                {
                    cap = cap
                        .saturating_add(160)
                        .saturating_add(glyph.pixels.len().min(MAX_ESTIMATED_DRCS_PIXEL_BYTES));
                }
            }
            if cap >= MAX_PREALLOCATED_ASS_CAPACITY {
                return MAX_PREALLOCATED_ASS_CAPACITY;
            }
        }
    }
    cap.min(MAX_PREALLOCATED_ASS_CAPACITY)
}

/// A whole ASS script: the header plus every caption. For a recording sidecar,
/// where all the captions are known.
///
/// Times are whatever the caller put in [`Timed`] — for a sidecar they must
/// already be relative to the start of the recording, not broadcast PTS. See
/// [`crate::render::timeline::rebase`].
#[must_use]
#[optimize(speed)]
pub fn to_file(captions: &[Timed<Caption>], options: &Options) -> String {
    let plane = plane_of(captions);
    let mut out = String::with_capacity(estimate_ass_capacity(captions, options));
    write_header(&mut out, plane, options);
    let mut scratch = InkScratch::default();
    for timed in captions {
        write_caption(
            &mut out,
            &timed.value,
            timed.start_ms,
            timed.end_ms,
            plane,
            options.font_size_ratio,
            &mut scratch,
        );
    }
    out
}

/// The script header, declaring the caption plane as the coordinate system.
#[must_use]
pub fn header(plane: (i32, i32), options: &Options) -> String {
    let mut out = String::with_capacity(512 + options.font.len());
    write_header(&mut out, plane, options);
    out
}

fn write_header(out: &mut String, plane: (i32, i32), options: &Options) {
    out.push_str("[Script Info]\n");
    out.push_str("; ARIB STD-B24 captions, rendered by arib-caption\n");
    out.push_str("ScriptType: v4.00+\n");
    let _ = writeln!(out, "PlayResX: {}", plane.0);
    let _ = writeln!(out, "PlayResY: {}", plane.1);
    out.push_str("WrapStyle: 2\n");
    out.push_str("ScaledBorderAndShadow: yes\n");
    out.push_str("YCbCr Matrix: None\n\n");

    out.push_str("[V4+ Styles]\n");
    out.push_str(
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
    );
    out.push_str("Style: Default,");
    out.push_str(&options.font);
    out.push(',');
    write_num(out, 36.0 * f64::from(options.font_size_ratio));
    out.push_str(
        ",&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,\
         0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1\n\n",
    );

    out.push_str("[Events]\n");
    out.push_str(
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
}

/// Every `Dialogue` line one caption produces.
#[optimize(speed)]
fn write_caption(
    out: &mut String,
    caption: &Caption,
    start_ms: i64,
    end_ms: i64,
    plane: (i32, i32),
    font_size_ratio: f32,
    scratch: &mut InkScratch,
) {
    let scale = Scale::to(plane, caption);
    for region in &caption.regions {
        write_backgrounds(out, region, start_ms, end_ms, scale);
        write_text(
            out,
            region,
            start_ms,
            end_ms,
            scale,
            &caption.drcs,
            font_size_ratio,
            scratch,
        );
    }
}

/// One drawing per run of cells sharing a background colour.
#[optimize(speed)]
fn write_backgrounds(
    out: &mut String,
    region: &CaptionRegion,
    start_ms: i64,
    end_ms: i64,
    scale: Scale,
) {
    for run in region.chars.chunk_by(|a, b| a.back_color == b.back_color) {
        let first = &run[0];
        if first.back_color.is_transparent() {
            continue;
        }
        let width_sum = run.iter().map(CaptionChar::section_width).sum();
        let height_max = run
            .iter()
            .map(CaptionChar::section_height)
            .max()
            .unwrap_or(0);
        out.push_str("Dialogue: 0,");
        write_timestamp(out, start_ms);
        out.push(',');
        write_timestamp(out, end_ms);
        out.push_str(",Default,,0,0,0,,{\\an7\\pos(");
        scale.write_x(out, first.x);
        out.push(',');
        scale.write_y(out, first.y);
        out.push_str(")\\p1\\bord0\\shad0\\1c");
        write_colour(out, first.back_color);
        out.push_str("\\1a");
        write_alpha(out, first.back_color);
        out.push_str("}m 0 0 l ");
        scale.write_x(out, width_sum);
        out.push_str(" 0 l ");
        scale.write_x(out, width_sum);
        out.push(' ');
        scale.write_y(out, height_max);
        out.push_str(" l 0 ");
        scale.write_y(out, height_max);
        out.push_str("{\\p0}\n");
    }
}

/// One `Dialogue` per run of cells sharing the metrics that decide where the
/// next character lands; colour and emphasis change inline within a run.
///
/// A DRCS cell breaks the run and becomes a drawing of its own. It has to: the
/// pen inside a `Dialogue` advances by glyph, and a drawing does not advance it
/// at all, so anything after one in the same line would slide left by a cell.
#[expect(
    clippy::too_many_arguments,
    reason = "threading reusable InkScratch avoids per-glyph heap allocations"
)]
#[optimize(speed)]
fn write_text(
    out: &mut String,
    region: &CaptionRegion,
    start_ms: i64,
    end_ms: i64,
    scale: Scale,
    drcs: &HashMap<u32, Drcs>,
    ratio: f32,
    scratch: &mut InkScratch,
) {
    for run in region.chars.chunk_by(|a, b| {
        Metrics::of(a, scale, ratio) == Metrics::of(b, scale, ratio)
            && glyph_of(a, drcs).is_none()
            && glyph_of(b, drcs).is_none()
    }) {
        let first = &run[0];
        if let Some(glyph) = glyph_of(first, drcs) {
            write_glyph(out, first, glyph, start_ms, end_ms, scale, scratch);
            continue;
        }
        out.push_str("Dialogue: 1,");
        write_timestamp(out, start_ms);
        out.push(',');
        write_timestamp(out, end_ms);
        out.push_str(",Default,,0,0,0,,{\\an4\\pos(");
        scale.write_x(out, first.x);
        out.push(',');
        scale.write_yf(
            out,
            f64::from(first.y) + f64::from(first.section_height()) / 2.0,
        );
        out.push(')');
        Metrics::of(first, scale, ratio).write_to(out);
        write_appearance(out, first, None, false);
        out.push('}');
        let mut prev: Option<&CaptionChar> = None;
        for ch in run {
            if prev.is_some() {
                write_appearance(out, ch, prev, true);
            }
            write_escaped(out, text_of(ch));
            prev = Some(ch);
        }
        out.push('\n');
    }
}

/// The DRCS glyph a cell draws, if it draws one.
///
/// A glyph the replacement table resolved is *not* one of these: once the
/// character is known, a font draws it better than a 36×36 stencil does.
#[inline]
fn glyph_of<'a>(ch: &CaptionChar, drcs: &'a HashMap<u32, Drcs>) -> Option<&'a Drcs> {
    let CharBody::Drcs { code } = ch.body else {
        return None;
    };
    drcs.get(&code)
        .filter(|g| g.width > 0 && g.height > 0 && !g.pixels.is_empty())
}

/// A DRCS glyph as a vector outline: one rectangle per run of set pixels.
///
/// This is what keeps a broadcast's own characters on screen without a font
/// that has them and without a replacement table that names them — the bitmap
/// *was* transmitted, so there is nothing to look up, only something to draw.
///
/// The path is in the bitmap's own pixel coordinates and `\fscx`/`\fscy` scale
/// it into the cell, which keeps the numbers small and exact. Both of those
/// hold for libass by measurement: it scales drawings, and `\an7\pos` anchors
/// the path's own origin rather than the ink's bounding box, so a glyph with an
/// empty left column still lands where the cell is.
#[optimize(speed)]
fn write_glyph(
    out: &mut String,
    ch: &CaptionChar,
    glyph: &Drcs,
    start_ms: i64,
    end_ms: i64,
    scale: Scale,
    scratch: &mut InkScratch,
) {
    let cell_w = f64::from(ch.char_width) * f64::from(ch.char_horizontal_scale) * scale.sx;
    let cell_h = f64::from(ch.char_height) * f64::from(ch.char_vertical_scale) * scale.sy;
    let scale_x = 100.0 * cell_w / f64::from(glyph.width);
    let scale_y = 100.0 * cell_h / f64::from(glyph.height);
    let y = f64::from(ch.y) + (f64::from(ch.section_height()) - cell_h / scale.sy) / 2.0;

    let levels = glyph.depth.clamp(2, 256);
    for level in 1..levels {
        let Ok(level_u8) = u8::try_from(level) else {
            break;
        };
        ink_into(glyph, level_u8, scratch);
        if scratch.done.is_empty() {
            continue;
        }
        let opacity = u32::from(ch.text_color.a) * level / (levels - 1);
        let alpha_byte = 255 - u8::try_from(opacity).unwrap_or(255);
        out.push_str("Dialogue: 1,");
        write_timestamp(out, start_ms);
        out.push(',');
        write_timestamp(out, end_ms);
        out.push_str(",Default,,0,0,0,,{\\an7\\pos(");
        scale.write_x(out, ch.x);
        out.push(',');
        scale.write_yf(out, y);
        out.push_str(")\\p1\\bord0\\shad0\\fscx");
        write_num(out, scale_x);
        out.push_str("\\fscy");
        write_num(out, scale_y);
        out.push_str("\\1c");
        write_colour(out, ch.text_color);
        out.push_str("\\1a&H");
        push_hex_u8(out, alpha_byte);
        out.push_str("&}");
        for (idx, &(rx, ry, rw, rh)) in scratch.done.as_slice().iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            write_rect(out, rx, ry, rx + rw, ry + rh);
        }
        out.push_str("{\\p0}\n");
    }
}

fn write_rect(out: &mut String, rx: u32, ry: u32, x2: u32, y2: u32) {
    out.push_str("m ");
    push_u32(out, rx);
    out.push(' ');
    push_u32(out, ry);
    out.push_str(" l ");
    push_u32(out, x2);
    out.push(' ');
    push_u32(out, ry);
    out.push_str(" l ");
    push_u32(out, x2);
    out.push(' ');
    push_u32(out, y2);
    out.push_str(" l ");
    push_u32(out, rx);
    out.push(' ');
    push_u32(out, y2);
}

/// The pixels at one level, merged into as few rectangles as possible.
///
/// Row by row, extending a rectangle downwards while the row below repeats it.
/// Worth the few lines: a DRCS glyph is often sent at double height with every
/// row duplicated, and a rectangle per row would double the path for nothing.
#[optimize(speed)]
fn ink_into(glyph: &Drcs, level: u8, scratch: &mut InkScratch) {
    scratch.done.clear();
    scratch.runs[0].clear();
    scratch.runs[1].clear();
    let mut active = 0usize;

    for y in 0..glyph.height {
        let (first, second) = scratch.runs.split_at_mut(1);
        let (open, next_open) = if active == 0 {
            (first[0].as_slice(), &mut second[0])
        } else {
            (second[0].as_slice(), &mut first[0])
        };
        next_open.clear();
        let mut open_index = 0usize;
        let mut x = 0;
        while x < glyph.width {
            if glyph.level(x, y) != level {
                x += 1;
                continue;
            }
            let from = x;
            while x < glyph.width && glyph.level(x, y) == level {
                x += 1;
            }
            let width = x - from;

            while open_index < open.len() && open[open_index].0 < from {
                let (ox, ow, top) = open[open_index];
                scratch.done.push((ox, top, ow, y - top));
                open_index += 1;
            }
            if open_index < open.len() && open[open_index].0 == from {
                let (ox, ow, top) = open[open_index];
                open_index += 1;
                if ow == width {
                    next_open.push((from, width, top));
                } else {
                    scratch.done.push((ox, top, ow, y - top));
                    next_open.push((from, width, y));
                }
            } else {
                next_open.push((from, width, y));
            }
        }
        for &(ox, ow, top) in &open[open_index..] {
            scratch.done.push((ox, top, ow, y - top));
        }
        active ^= 1;
    }
    for &(ox, ow, top) in scratch.runs[active].as_slice() {
        scratch.done.push((ox, top, ow, glyph.height - top));
    }

    scratch
        .done
        .as_mut_slice()
        .sort_unstable_by_key(|&(x, y, _, _)| (y, x));
}

/// The override tags that turn the previous character's appearance into this
/// one's — everything the style does not already give on the first character,
/// only the differences after it.
fn write_appearance(out: &mut String, ch: &CaptionChar, prev: Option<&CaptionChar>, braced: bool) {
    let mut opened = !braced;
    let mut open = |out: &mut String| {
        if !opened {
            out.push('{');
            opened = true;
        }
    };
    if prev.map(|p| p.text_color) != Some(ch.text_color) {
        open(out);
        out.push_str("\\1c");
        write_colour(out, ch.text_color);
        out.push_str("\\1a");
        write_alpha(out, ch.text_color);
    }
    let stroked = ch.style.stroke && !ch.stroke_color.is_transparent();
    let was_stroked = prev.is_some_and(|p| p.style.stroke && !p.stroke_color.is_transparent());
    let stroke_changed = stroked && prev.map(|p| p.stroke_color) != Some(ch.stroke_color);
    if stroked {
        if !was_stroked || stroke_changed {
            open(out);
            out.push_str("\\bord2\\3c");
            write_colour(out, ch.stroke_color);
            out.push_str("\\3a");
            write_alpha(out, ch.stroke_color);
        }
    } else if was_stroked {
        open(out);
        out.push_str("\\bord0");
    }
    let was = prev.map_or_default(|p| p.style);
    if was.bold != ch.style.bold {
        open(out);
        out.push_str(if ch.style.bold { "\\b1" } else { "\\b0" });
    }
    if was.italic != ch.style.italic {
        open(out);
        out.push_str(if ch.style.italic { "\\i1" } else { "\\i0" });
    }
    if was.underline != ch.style.underline {
        open(out);
        out.push_str(if ch.style.underline { "\\u1" } else { "\\u0" });
    }
    if braced && opened {
        out.push('}');
    }
}

/// The size and spacing of one cell, expressed the way ASS expresses them.
///
/// The em is the cell's height, and for a CJK glyph that is also its advance, so
/// the rest follows from the cell: the horizontal scale squeezes a square glyph
/// into a cell that may not be square, and the letter spacing makes up the
/// difference between the glyph and the pitch the broadcast advanced by. libass
/// scales `\fsp` by `\fscx` — measured, not assumed — which is why the spacing
/// below is in unscaled em units.
///
/// What ASS will not let you say is the em itself: `\fs` asks for the *line box*
/// and the player divides by the font's own proportions to get there. So the em
/// is what everything here is computed from, and `\fs` is that em multiplied
/// back out by [`Options::font_size_ratio`] at the last moment.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics {
    em: f64,
    ratio: f64,
    fscx: f64,
    fsp: f64,
}

impl Metrics {
    #[inline]
    fn of(ch: &CaptionChar, scale: Scale, ratio: f32) -> Metrics {
        let em = f64::from(ch.char_height) * f64::from(ch.char_vertical_scale) * scale.sy;
        let glyph_width = f64::from(ch.char_width) * f64::from(ch.char_horizontal_scale) * scale.sx;
        let fscx = if em > 0.0 {
            100.0 * glyph_width / em
        } else {
            100.0
        };
        let fsp = if ch.char_width > 0 {
            f64::from(ch.char_horizontal_spacing) * em / f64::from(ch.char_width)
        } else {
            0.0
        };
        Metrics {
            em,
            ratio: f64::from(ratio),
            fscx,
            fsp,
        }
    }

    #[inline]
    fn write_to(self, out: &mut String) {
        out.push_str("\\fs");
        write_num(out, self.em * self.ratio);
        out.push_str("\\fscx");
        write_num(out, self.fscx);
        out.push_str("\\fsp");
        write_num(out, self.fsp);
    }
}

/// Maps a caption's own plane onto the one the script declares.
///
/// Both are normally the same and this is the identity. It is not free to
/// assume so: a service that changes between HD and SD mid-recording changes
/// the plane with it, and one script can only declare one `PlayRes`.
#[derive(Clone, Copy, Debug)]
struct Scale {
    sx: f64,
    sy: f64,
}

impl Scale {
    fn to(plane: (i32, i32), caption: &Caption) -> Scale {
        let sx = if caption.plane_width > 0 {
            f64::from(plane.0) / f64::from(caption.plane_width)
        } else {
            1.0
        };
        let sy = if caption.plane_height > 0 {
            f64::from(plane.1) / f64::from(caption.plane_height)
        } else {
            1.0
        };
        Scale { sx, sy }
    }

    #[inline]
    fn write_x(self, out: &mut String, v: i32) {
        write_num(out, f64::from(v) * self.sx);
    }

    #[inline]
    fn write_y(self, out: &mut String, v: i32) {
        write_num(out, f64::from(v) * self.sy);
    }

    #[inline]
    fn write_yf(self, out: &mut String, v: f64) {
        write_num(out, v * self.sy);
    }
}

/// The plane every caption in the script is written against: the first one's.
fn plane_of(captions: &[Timed<Caption>]) -> (i32, i32) {
    captions
        .iter()
        .map(|c| (c.value.plane_width, c.value.plane_height))
        .find(|&(w, h)| w > 0 && h > 0)
        .unwrap_or(DEFAULT_PLANE)
}

#[inline]
fn text_of(ch: &CaptionChar) -> &str {
    ch.text().unwrap_or(GETA)
}

#[inline]
fn push_hex_u8(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(char::from(HEX[usize::from(byte >> 4)]));
    out.push(char::from(HEX[usize::from(byte & 0x0f)]));
}

/// `&HBBGGRR&` — ASS orders the channels backwards from everything else.
#[inline]
fn write_colour(out: &mut String, c: Rgba) {
    out.push_str("&H");
    push_hex_u8(out, c.b);
    push_hex_u8(out, c.g);
    push_hex_u8(out, c.r);
    out.push('&');
}

/// `&HAA&`, where ASS counts *transparency*: 00 is opaque.
#[inline]
fn write_alpha(out: &mut String, c: Rgba) {
    out.push_str("&H");
    push_hex_u8(out, 255 - c.a);
    out.push('&');
}

/// `H:MM:SS.cc` — ASS keeps hundredths and no more.
#[inline]
fn write_timestamp(out: &mut String, ms: i64) {
    let cs = ms.max(0).cast_unsigned().saturating_add(5) / 10;
    push_u64(out, cs / 360_000);
    out.push(':');
    push_two_digits(out, ((cs / 6_000) % 60) as u8);
    out.push(':');
    push_two_digits(out, ((cs / 100) % 60) as u8);
    out.push('.');
    push_two_digits(out, (cs % 100) as u8);
}

fn write_num(out: &mut String, v: f64) {
    if !v.is_finite() {
        std::hint::cold_path();
        out.push('0');
        return;
    }
    let scaled = (v * 100.0).round();
    if !scaled.is_finite() {
        std::hint::cold_path();
        out.push('0');
        return;
    }
    if scaled.abs() <= MAX_EXACT_INTEGER_F64 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "scaled is finite, rounded to an integer, and bounded by 2^53 - 1"
        )]
        let hundredths = scaled as i64;
        if hundredths == 0 {
            out.push('0');
            return;
        }
        if hundredths < 0 {
            out.push('-');
        }
        let abs = hundredths.unsigned_abs();
        push_u64(out, abs / 100);
        let frac = (abs % 100) as u8;
        if frac != 0 {
            out.push('.');
            let tens = frac / 10;
            let ones = frac % 10;
            out.push(char::from(b'0' + tens));
            if ones != 0 {
                out.push(char::from(b'0' + ones));
            }
        }
        return;
    }
    std::hint::cold_path();
    let rounded = scaled / 100.0;
    let _ = write!(out, "{rounded:.0}");
}

/// Braces open an override block, so a caption containing one would be read as
/// markup. Nothing else in ASS text is special.
#[inline]
#[optimize(speed)]
fn write_escaped(out: &mut String, text: &str) {
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let replacement = match ch {
            '{' => "\\{",
            '}' => "\\}",
            _ => continue,
        };
        out.push_str(&text[start..index]);
        out.push_str(replacement);
        start = index + ch.len_utf8();
    }
    out.push_str(&text[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CharStyle, Enclosure, WritingMode};

    fn cell(x: i32, y: i32, text: &str) -> CaptionChar {
        CaptionChar {
            body: CharBody::Text {
                text: text.to_string(),
                pua: None,
            },
            x,
            y,
            char_width: 36,
            char_height: 36,
            char_horizontal_spacing: 4,
            char_vertical_spacing: 24,
            char_horizontal_scale: 0.5,
            char_vertical_scale: 1.0,
            text_color: Rgba::new(255, 255, 255, 255),
            back_color: Rgba::new(0, 0, 0, 128),
            stroke_color: Rgba::TRANSPARENT,
            style: CharStyle::default(),
            enclosure: Enclosure::default(),
        }
    }

    fn caption_of(chars: Vec<CaptionChar>) -> Caption {
        let width = chars.iter().map(CaptionChar::section_width).sum();
        let (x, y) = (chars[0].x, chars[0].y);
        let height = chars[0].section_height();
        Caption {
            regions: vec![CaptionRegion {
                chars,
                x,
                y,
                width,
                height,
                writing_mode: WritingMode::default(),
                is_ruby: false,
            }],
            pts_ms: Some(0),
            ..Default::default()
        }
    }

    /// Rendered with a font whose line box *is* its em, so every size below
    /// reads in the cell units the broadcast sent. The multiplier a real font
    /// needs has a test of its own.
    fn render(caption: Caption) -> String {
        to_file(
            &[Timed {
                start_ms: 1_500,
                end_ms: 4_250,
                value: caption,
            }],
            &Options {
                font_size_ratio: 1.0,
                ..Options::default()
            },
        )
    }

    #[test]
    fn the_script_declares_the_caption_plane_as_its_coordinate_system() {
        let script = render(caption_of(vec![cell(120, 400, "あ")]));
        assert!(script.contains("PlayResX: 960"), "{script}");
        assert!(script.contains("PlayResY: 540"), "{script}");
        assert!(script.contains(DEFAULT_FONT), "{script}");
    }

    /// The whole point of ASS over `WebVTT`: the caption lands where it was sent.
    #[test]
    fn a_region_is_positioned_at_its_own_cell() {
        let script = render(caption_of(vec![cell(120, 400, "あ")]));
        assert!(script.contains("\\an4\\pos(120,430)"), "{script}");
    }

    /// A half-width cell is a fullwidth glyph squeezed, and the pen advances by
    /// the cell — which is `\fsp`'s job, and it has to be in unscaled em units
    /// because libass scales it by `\fscx`.
    #[test]
    fn half_width_cells_squeeze_the_glyph_and_keep_the_pitch() {
        let script = render(caption_of(vec![cell(120, 400, "あ"), cell(140, 400, "い")]));
        assert!(script.contains("\\fs36\\fscx50\\fsp4"), "{script}");
        assert_eq!(script.matches("Dialogue: 1,").count(), 1, "{script}");
        assert!(script.contains("あい"), "{script}");
    }

    /// `\fs` is the font's line box and not its em, so a cell's height has to be
    /// asked for multiplied by the font's own proportions. Getting this wrong is
    /// not subtle: at 1.395 the glyphs come out at 72% of the cell they have a
    /// background drawn for, short of the pitch and hugging the left of it.
    #[test]
    fn the_font_size_asks_for_the_line_box_not_the_em() {
        let script = to_file(
            &[Timed {
                start_ms: 0,
                end_ms: 1_000,
                value: caption_of(vec![{
                    let mut c = cell(120, 400, "あ");
                    c.char_horizontal_scale = 1.0;
                    c
                }]),
            }],
            &Options::default(),
        );
        assert!(script.contains("\\fs50.22\\fscx100\\fsp4"), "{script}");
        assert!(
            script.contains(&format!("{DEFAULT_FONT},50.22,")),
            "{script}"
        );
    }

    #[test]
    fn the_background_is_a_filled_cell_not_an_outline() {
        let script = render(caption_of(vec![cell(120, 400, "あ"), cell(140, 400, "い")]));
        assert!(
            script.contains(
                "{\\an7\\pos(120,400)\\p1\\bord0\\shad0\\1c&H000000&\\1a&H7F&}m 0 0 l 40 0 l 40 60 l 0 60"
            ),
            "{script}"
        );
        assert!(
            script.contains("Dialogue: 0,"),
            "the background is on the lower layer"
        );
    }

    #[test]
    fn a_colour_change_is_inline_and_does_not_break_the_run() {
        let mut second = cell(140, 400, "い");
        second.text_color = Rgba::new(255, 255, 0, 255);
        let script = render(caption_of(vec![cell(120, 400, "あ"), second]));
        assert_eq!(script.matches("Dialogue: 1,").count(), 1, "{script}");
        assert!(script.contains("\\1c&HFFFFFF&\\1a&H00&"), "{script}");
        assert!(script.contains("あ{\\1c&H00FFFF&\\1a&H00&}い"), "{script}");
    }

    /// Ruby is the other thing ASS keeps that `WebVTT` cannot: it is a region
    /// like any other, at its own size, above the line it belongs to.
    #[test]
    fn ruby_is_kept_at_its_own_size() {
        let mut ruby = cell(120, 370, "あ");
        ruby.char_width = 18;
        ruby.char_height = 18;
        ruby.char_horizontal_spacing = 2;
        ruby.char_vertical_spacing = 12;
        ruby.char_horizontal_scale = 1.0;
        let mut caption = caption_of(vec![cell(120, 400, "字")]);
        caption.regions.push(CaptionRegion {
            x: 120,
            y: 370,
            width: ruby.section_width(),
            height: ruby.section_height(),
            chars: vec![ruby],
            writing_mode: WritingMode::default(),
            is_ruby: true,
        });
        let script = render(caption);
        assert_eq!(script.matches("Dialogue: 1,").count(), 2, "{script}");
        assert!(script.contains("\\fs18\\fscx100"), "{script}");
    }

    /// A glyph that was never transmitted is all a text renderer ever has.
    #[test]
    fn a_drcs_code_with_no_glyph_shows_geta() {
        let mut drcs = cell(120, 400, "");
        drcs.body = CharBody::Drcs { code: 0x41 };
        let script = render(caption_of(vec![drcs]));
        assert!(script.contains(GETA), "{script}");
    }

    /// A four-pixel-wide glyph: a filled top row, then a two-pixel column down
    /// the middle for three rows. Packed one bit per pixel, MSB first.
    fn stencil() -> Drcs {
        let rows = [0b1111u8, 0b0110, 0b0110, 0b0110];
        let mut bits = 0u16;
        for (i, row) in rows.iter().enumerate() {
            bits |= u16::from(*row) << (12 - i * 4);
        }
        Drcs {
            width: 4,
            height: 4,
            depth: 2,
            depth_bits: 1,
            pixels: bits.to_be_bytes().to_vec(),
            md5: "test".into(),
            alternative: None,
        }
    }

    fn drcs_caption(code: u32, chars: Vec<CaptionChar>) -> Caption {
        let mut caption = caption_of(chars);
        caption.drcs.insert(code, stencil());
        caption
    }

    /// The point of the whole exercise: a character no font has, on screen.
    #[test]
    fn a_drcs_glyph_is_drawn_as_an_outline() {
        let mut drcs = cell(120, 400, "");
        drcs.body = CharBody::Drcs { code: 0x41 };
        let script = render(drcs_caption(0x41, vec![drcs]));

        assert!(!script.contains(GETA), "drawn, not substituted:\n{script}");
        assert!(
            script.contains("\\p1\\bord0\\shad0\\fscx450\\fscy900"),
            "{script}"
        );
        assert!(
            script.contains("}m 0 0 l 4 0 l 4 1 l 0 1 m 1 1 l 3 1 l 3 4 l 1 4{\\p0}"),
            "{script}"
        );
    }

    /// A drawing does not advance the pen, so a cell after one has to start a
    /// `Dialogue` of its own or it slides a cell to the left.
    #[test]
    fn a_glyph_breaks_the_run_around_it() {
        let mut drcs = cell(140, 400, "");
        drcs.body = CharBody::Drcs { code: 0x41 };
        let script = render(drcs_caption(
            0x41,
            vec![cell(120, 400, "あ"), drcs, cell(160, 400, "い")],
        ));
        assert_eq!(script.matches("Dialogue: 1,").count(), 3, "{script}");
        assert!(script.contains("\\pos(120,430)"), "{script}");
        assert!(script.contains("\\pos(140,412)"), "{script}");
        assert!(script.contains("\\pos(160,430)"), "{script}");
    }

    #[test]
    fn a_multi_level_glyph_becomes_one_drawing_per_level() {
        let mut glyph = stencil();
        glyph.depth = 4;
        glyph.depth_bits = 2;
        glyph.width = 2;
        glyph.height = 1;
        glyph.pixels = vec![0b01_11_00_00];

        let mut drcs = cell(120, 400, "");
        drcs.body = CharBody::Drcs { code: 0x41 };
        let mut caption = caption_of(vec![drcs]);
        caption.drcs.insert(0x41, glyph);
        let script = render(caption);

        assert!(
            script.contains("\\1a&HAA&}m 0 0 l 1 0 l 1 1 l 0 1"),
            "{script}"
        );
        assert!(
            script.contains("\\1a&H00&}m 1 0 l 2 0 l 2 1 l 1 1"),
            "{script}"
        );
        assert_eq!(script.matches("\\fscy").count(), 2, "one drawing per level");
    }

    #[test]
    fn times_are_hundredths_and_a_brace_cannot_open_a_tag() {
        let script = render(caption_of(vec![cell(120, 400, "{x}")]));
        assert!(script.contains("0:00:01.50,0:00:04.25"), "{script}");
        assert!(script.contains("\\{x\\}"), "{script}");
    }

    /// A caption from a smaller plane still has to land in the right place.
    #[test]
    fn a_plane_change_mid_script_is_scaled_onto_the_declared_one() {
        let mut sd = caption_of(vec![cell(360, 240, "あ")]);
        sd.plane_width = 720;
        sd.plane_height = 480;
        let script = to_file(
            &[
                Timed {
                    start_ms: 0,
                    end_ms: 1_000,
                    value: caption_of(vec![cell(120, 400, "い")]),
                },
                Timed {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    value: sd,
                },
            ],
            &Options::default(),
        );
        assert!(script.contains("PlayResX: 960"), "{script}");
        assert!(script.contains("\\pos(480,303.75)"), "{script}");
    }

    #[test]
    fn non_finite_numbers_render_as_zero() {
        let format_num = |value| {
            let mut out = String::new();
            write_num(&mut out, value);
            out
        };
        assert_eq!(format_num(f64::NAN), "0");
        assert_eq!(format_num(f64::INFINITY), "0");
        assert_eq!(format_num(f64::NEG_INFINITY), "0");
        assert_eq!(format_num(-0.001), "0");
        assert_eq!(format_num(0.0), "0");
        assert_eq!(format_num(120.0), "120");
        assert_eq!(format_num(12.50), "12.5");
        assert_eq!(format_num(50.05), "50.05");
        assert_eq!(format_num(50.224), "50.22");
        assert_eq!(format_num(-12.304), "-12.3");
        assert_eq!(format_num(1e16), "10000000000000000");
    }

    #[test]
    fn ink_merges_matching_runs_and_closes_runs_whose_width_changes_at_same_x() {
        let glyph = Drcs {
            width: 8,
            height: 4,
            depth: 2,
            depth_bits: 1,
            pixels: vec![0b1100_1100, 0b1110_1100, 0b1110_0100, 0b0000_0100],
            md5: "test".into(),
            alternative: None,
        };
        let mut scratch = InkScratch::default();
        ink_into(&glyph, 1, &mut scratch);
        assert_eq!(
            scratch.done.as_slice(),
            &[(0, 0, 2, 1), (4, 0, 2, 2), (0, 1, 3, 2), (5, 2, 1, 2)]
        );
        assert!(!scratch.done.spilled);
        assert!(!scratch.runs[0].spilled);
        assert!(!scratch.runs[1].spilled);
    }

    #[test]
    fn ink_spills_cleanly_for_oversized_checkerboard_drcs_and_reuses_inline_storage() {
        let width = 80u32;
        let height = 6u32;
        let mut pixels = Vec::with_capacity((width * height / 8) as usize);
        for y in 0..height {
            let row_byte = if y % 2 == 0 { 0xAA } else { 0x55 };
            for _ in 0..(width / 8) {
                pixels.push(row_byte);
            }
        }
        let oversized = Drcs {
            width,
            height,
            depth: 2,
            depth_bits: 1,
            pixels,
            md5: "oversized".into(),
            alternative: None,
        };
        let mut scratch = InkScratch::default();
        ink_into(&oversized, 1, &mut scratch);

        assert!(scratch.done.spilled);
        assert!(scratch.runs[0].spilled || scratch.runs[1].spilled);
        assert_eq!(scratch.done.as_slice().len(), 240);
        assert_eq!(scratch.done.as_slice()[0], (0, 0, 1, 1));
        assert_eq!(scratch.done.as_slice()[40], (1, 1, 1, 1));
        assert_eq!(scratch.done.as_slice()[239], (79, 5, 1, 1));

        ink_into(&stencil(), 1, &mut scratch);
        assert!(!scratch.done.spilled);
        assert_eq!(scratch.done.as_slice(), &[(0, 0, 4, 1), (1, 1, 2, 3)]);
    }

    #[test]
    fn estimate_ass_capacity_is_bounded_for_repetitive_and_malformed_drcs() {
        let mut drcs_char = cell(0, 0, "");
        drcs_char.body = CharBody::Drcs { code: 0x4121 };

        let huge_empty = Drcs {
            width: 255,
            height: 255,
            depth: 2,
            depth_bits: 1,
            pixels: vec![0; (255 * 255usize).div_ceil(8)],
            md5: "empty255".into(),
            alternative: None,
        };
        let mut repeated = caption_of(vec![drcs_char.clone(); 50_000]);
        repeated.drcs.insert(0x4121, huge_empty);
        let timed_repeated = [Timed {
            start_ms: 0,
            end_ms: 1000,
            value: repeated,
        }];
        let estimate = estimate_ass_capacity(&timed_repeated, &Options::default());
        assert!(estimate <= MAX_PREALLOCATED_ASS_CAPACITY);
        assert!(to_file(&timed_repeated, &Options::default()).contains("[Events]"));

        let overflow_dims = Drcs {
            width: u32::MAX,
            height: u32::MAX,
            depth: 2,
            depth_bits: 1,
            pixels: Vec::new(),
            md5: "overflow".into(),
            alternative: None,
        };
        let mut overflow_caption = caption_of(vec![drcs_char]);
        overflow_caption.drcs.insert(0x4121, overflow_dims);
        let timed_overflow = [Timed {
            start_ms: 0,
            end_ms: 1000,
            value: overflow_caption,
        }];
        let overflow_estimate = estimate_ass_capacity(&timed_overflow, &Options::default());
        assert!(overflow_estimate < 4096);
        assert!(to_file(&timed_overflow, &Options::default()).contains("[Events]"));
    }
}

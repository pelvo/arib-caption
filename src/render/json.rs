//! JSON: the whole model, for a renderer that is not in this process.
//!
//! [`vtt`](crate::render::vtt) keeps the words and [`ass`](crate::render::ass)
//! keeps where they were — but both are *files*, written once for a recording
//! somebody will play later. A live stream has a third consumer: a browser,
//! drawing the caption itself over the picture as it arrives. It wants the same
//! thing `ass` wants and cannot use an ASS script, because ASS is a rendering
//! and this is the model.
//!
//! So this renderer renders nothing. It serialises [`Caption`] whole — regions,
//! cells, colours, styles, enclosure, ruby, the declared plane, and the DRCS
//! bitmaps a text form can only spell `〓` — and leaves every decision about
//! pixels to whoever reads it. In particular the times are **raw broadcast
//! PTS**: rebasing them is the consumer's job, and a value that has already been
//! rebased once cannot be rebased again.
//!
//! Two things shape the encoding:
//!
//! - **Defaults are omitted.** A caption is 40-odd cells and almost all of them
//!   share their spacing, scale, style and enclosure with the cell before. The
//!   reader is expected to know what a missing field means (see
//!   [`Caption::default`] and the field docs below), which halves a segment.
//! - **DRCS pixels go out packed, base64, exactly as transmitted.** They are the
//!   one part of a caption that is genuinely a bitmap; anything else would be a
//!   rendering decision made here. The unpacking rule is
//!   [`Drcs::level`](crate::model::Drcs::level).

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::model::{Caption, CaptionChar, CaptionRegion, CharBody, Drcs, Rgba, WritingMode};

/// One caption as a JSON object, ready to be embedded in a larger document.
///
/// ```text
/// {"plane_width":960,"plane_height":540,
///  "regions":[{"x":190,"y":404,"width":580,"height":60,
///              "chars":[{"text":"あ","x":190,"y":404,"char_width":36,
///                        "char_height":36,"char_horizontal_spacing":4,
///                        "char_vertical_spacing":24,"char_horizontal_scale":0.5,
///                        "text_color":"#FFFFFFFF","back_color":"#000000CC"}]}]}
/// ```
///
/// A region without `writing_mode` is horizontal-tb. Vertical regions carry
/// `"writing_mode":"vertical-rl"` explicitly.
#[must_use]
#[optimize(speed)]
pub fn caption(caption: &Caption) -> String {
    let char_count: usize = caption.regions.iter().map(|r| r.chars.len()).sum();
    let drcs_bytes: usize = caption
        .drcs
        .values()
        .map(|g| 128 + g.pixels.len().saturating_mul(2))
        .sum();
    let estimated = 64usize
        .saturating_add(caption.regions.len().saturating_mul(96))
        .saturating_add(char_count.saturating_mul(160))
        .saturating_add(drcs_bytes);
    let mut out = String::with_capacity(estimated);
    out.push('{');
    let _ = write!(
        out,
        r#""plane_width":{},"plane_height":{}"#,
        caption.plane_width, caption.plane_height
    );
    out.push_str(r#","regions":["#);
    for (i, region) in caption.regions.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_region(&mut out, region);
    }
    out.push(']');
    if !caption.drcs.is_empty() {
        out.push_str(r#","drcs":{"#);
        let mut codes: Vec<&u32> = caption.drcs.keys().collect();
        codes.sort_unstable();
        for (i, code) in codes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{code}\":");
            write_drcs(&mut out, &caption.drcs[code]);
        }
        out.push('}');
    }
    out.push('}');
    out
}

fn write_region(out: &mut String, region: &CaptionRegion) {
    let _ = write!(
        out,
        r#"{{"x":{},"y":{},"width":{},"height":{}"#,
        region.x, region.y, region.width, region.height
    );
    if region.writing_mode == WritingMode::VerticalRl {
        out.push_str(r#","writing_mode":"vertical-rl""#);
    }
    if region.is_ruby {
        out.push_str(r#","is_ruby":true"#);
    }
    out.push_str(r#","chars":["#);
    for (i, ch) in region.chars.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_char(out, ch);
    }
    out.push_str("]}");
}

fn write_char(out: &mut String, ch: &CaptionChar) {
    out.push('{');
    match &ch.body {
        CharBody::Text { text, .. } | CharBody::DrcsReplaced { text, .. } => {
            out.push_str(r#""text":""#);
            write_escaped(out, text);
            out.push('"');
        }
        CharBody::Drcs { code } => {
            let _ = write!(out, r#""drcs":{code}"#);
        }
    }
    let _ = write!(
        out,
        r#","x":{},"y":{},"char_width":{},"char_height":{}"#,
        ch.x, ch.y, ch.char_width, ch.char_height
    );
    if ch.char_horizontal_spacing != 0 {
        let _ = write!(
            out,
            r#","char_horizontal_spacing":{}"#,
            ch.char_horizontal_spacing
        );
    }
    if ch.char_vertical_spacing != 0 {
        let _ = write!(
            out,
            r#","char_vertical_spacing":{}"#,
            ch.char_vertical_spacing
        );
    }
    if ch.char_horizontal_scale.to_bits() != 1.0_f32.to_bits() {
        out.push_str(r#","char_horizontal_scale":"#);
        write_num(out, ch.char_horizontal_scale);
    }
    if ch.char_vertical_scale.to_bits() != 1.0_f32.to_bits() {
        out.push_str(r#","char_vertical_scale":"#);
        write_num(out, ch.char_vertical_scale);
    }
    out.push_str(r#","text_color":""#);
    write_colour(out, ch.text_color);
    out.push('"');
    if !ch.back_color.is_transparent() {
        out.push_str(r#","back_color":""#);
        write_colour(out, ch.back_color);
        out.push('"');
    }
    if ch.style.stroke && !ch.stroke_color.is_transparent() {
        out.push_str(r#","stroke_color":""#);
        write_colour(out, ch.stroke_color);
        out.push('"');
    }
    if !ch.style.is_default() {
        out.push_str(r#","style":{"#);
        let mut flags = Flags::new();
        flags.set(out, "bold", ch.style.bold);
        flags.set(out, "italic", ch.style.italic);
        flags.set(out, "underline", ch.style.underline);
        flags.set(out, "stroke", ch.style.stroke);
        out.push('}');
    }
    if !ch.enclosure.is_none() {
        out.push_str(r#","enclosure":{"#);
        let mut flags = Flags::new();
        flags.set(out, "top", ch.enclosure.top);
        flags.set(out, "right", ch.enclosure.right);
        flags.set(out, "bottom", ch.enclosure.bottom);
        flags.set(out, "left", ch.enclosure.left);
        out.push('}');
    }
    out.push('}');
}

struct Flags(bool);

impl Flags {
    fn new() -> Self {
        Flags(false)
    }

    fn set(&mut self, out: &mut String, name: &str, value: bool) {
        if !value {
            return;
        }
        if self.0 {
            out.push(',');
        }
        self.0 = true;
        let _ = write!(out, "\"{name}\":true");
    }
}

fn write_drcs(out: &mut String, glyph: &Drcs) {
    let _ = write!(
        out,
        r#"{{"width":{},"height":{},"depth":{},"depth_bits":{},"md5":""#,
        glyph.width, glyph.height, glyph.depth, glyph.depth_bits,
    );
    write_escaped(out, &glyph.md5);
    out.push_str(r#"","pixels":""#);
    STANDARD.encode_string(&glyph.pixels, out);
    out.push('"');
    if let Some(alternative) = glyph.alternative {
        out.push_str(r#","alternative":""#);
        let mut encoded = [0u8; 4];
        write_escaped(out, alternative.encode_utf8(&mut encoded));
        out.push('"');
    }
    out.push('}');
}

fn write_colour(out: &mut String, c: Rgba) {
    let _ = write!(out, "#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a);
}

fn write_num(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let rounded = (v * 1000.0).round() / 1000.0;
    if !rounded.is_finite() {
        out.push('0');
        return;
    }
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    if rounded.fract() == 0.0 {
        let _ = write!(out, "{rounded:.0}");
    } else {
        let _ = write!(out, "{rounded}");
    }
}

#[optimize(speed)]
fn write_escaped(out: &mut String, text: &str) {
    let mut start = 0usize;
    for (index, c) in text.char_indices() {
        let escaped = match c {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            c if (c as u32) < 0x20 => None,
            _ => continue,
        };
        out.push_str(&text[start..index]);
        if let Some(replacement) = escaped {
            out.push_str(replacement);
        } else {
            let _ = write!(out, "\\u{:04x}", c as u32);
        }
        start = index + c.len_utf8();
    }
    out.push_str(&text[start..]);
}

/// A JSON string body: what the grammar requires escaped, and nothing else.
///
/// Public because the `cues` command wraps these objects in a line of its own
/// and needs the same rules for the fields it writes itself.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    write_escaped(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CharStyle, Enclosure};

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
            back_color: Rgba::new(0, 0, 0, 204),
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
                writing_mode: WritingMode::HorizontalTb,
                is_ruby: false,
            }],
            pts_ms: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn a_cell_carries_its_place_on_the_plane_and_its_colours() {
        let json = caption(&caption_of(vec![cell(190, 404, "あ")]));
        assert!(
            json.contains(r#""plane_width":960,"plane_height":540"#),
            "{json}"
        );
        assert!(
            json.contains(r#""x":190,"y":404,"char_width":36,"char_height":36"#),
            "{json}"
        );
        assert!(json.contains(r#""char_horizontal_spacing":4"#), "{json}");
        assert!(json.contains(r#""char_horizontal_scale":0.5"#), "{json}");
        assert!(json.contains(r##""text_color":"#FFFFFFFF""##), "{json}");
        assert!(json.contains(r##""back_color":"#000000CC""##), "{json}");
    }

    #[test]
    fn the_defaults_are_left_out() {
        let json = caption(&caption_of(vec![cell(190, 404, "あ")]));
        assert!(!json.contains("char_vertical_scale"), "{json}");
        assert!(!json.contains("stroke_color"), "{json}");
        assert!(!json.contains("\"style\""), "{json}");
        assert!(!json.contains("enclosure"), "{json}");
        assert!(!json.contains("is_ruby"), "{json}");
        assert!(!json.contains("drcs"), "{json}");
        assert!(!json.contains("writing_mode"), "{json}");
    }

    #[test]
    fn horizontal_json_stays_byte_for_byte_compatible() {
        let json = caption(&caption_of(vec![cell(190, 404, "あ")]));
        assert_eq!(
            json,
            concat!(
                r##"{"plane_width":960,"plane_height":540,"regions":[{"x":190,"y":404,"width":20,"height":60,"chars":["##,
                r##"{"text":"あ","x":190,"y":404,"char_width":36,"char_height":36,"char_horizontal_spacing":4,"char_vertical_spacing":24,"char_horizontal_scale":0.5,"text_color":"#FFFFFFFF","back_color":"#000000CC"}"##,
                "]}]}"
            )
        );
    }

    #[test]
    fn vertical_regions_name_their_writing_mode() {
        let mut caption = caption_of(vec![cell(912, 0, "縦")]);
        caption.regions[0].writing_mode = WritingMode::VerticalRl;

        let json = super::caption(&caption);

        assert!(json.contains(r#""writing_mode":"vertical-rl""#), "{json}");
    }

    #[test]
    fn only_the_styles_that_are_set_are_named() {
        let mut ch = cell(190, 404, "あ");
        ch.style = CharStyle {
            bold: true,
            stroke: true,
            ..Default::default()
        };
        ch.stroke_color = Rgba::new(0, 0, 255, 255);
        let json = caption(&caption_of(vec![ch]));
        assert!(json.contains(r##""stroke_color":"#0000FFFF""##), "{json}");
        assert!(
            json.contains(r#""style":{"bold":true,"stroke":true}"#),
            "{json}"
        );
    }

    #[test]
    fn a_stroke_colour_without_the_flag_is_not_sent() {
        let mut ch = cell(190, 404, "あ");
        ch.stroke_color = Rgba::new(0, 0, 255, 255);
        let json = caption(&caption_of(vec![ch]));
        assert!(!json.contains("stroke_color"), "{json}");
    }

    #[test]
    fn ruby_is_a_region_flag() {
        let mut caption_ = caption_of(vec![cell(190, 404, "字")]);
        caption_.regions.push(CaptionRegion {
            x: 190,
            y: 374,
            width: 20,
            height: 30,
            chars: vec![cell(190, 374, "じ")],
            writing_mode: WritingMode::HorizontalTb,
            is_ruby: true,
        });
        let json = caption(&caption_);
        assert!(json.contains(r#""is_ruby":true"#), "{json}");
    }

    #[test]
    fn a_drcs_glyph_goes_out_packed_and_base64() {
        let mut ch = cell(190, 404, "");
        ch.body = CharBody::Drcs { code: 0x41 };
        let mut caption_ = caption_of(vec![ch]);
        caption_.drcs.insert(
            0x41,
            Drcs {
                width: 4,
                height: 4,
                depth: 2,
                depth_bits: 1,
                pixels: vec![0xF6, 0x66],
                md5: "abc\"\\".into(),
                alternative: None,
            },
        );
        let json = caption(&caption_);
        assert!(
            json.contains(r#""drcs":65"#),
            "the cell names the code: {json}"
        );
        assert!(
            json.contains(
                r#""65":{"width":4,"height":4,"depth":2,"depth_bits":1,"md5":"abc\"\\","pixels":"9mY=""#
            ),
            "{json}"
        );
    }

    #[test]
    fn non_finite_scales_serialize_as_valid_json_numbers() {
        let mut ch = cell(190, 404, "あ");
        ch.char_horizontal_scale = f32::NAN;
        ch.char_vertical_scale = f32::INFINITY;
        let json = caption(&caption_of(vec![ch]));
        assert!(json.contains(r#""char_horizontal_scale":0"#), "{json}");
        assert!(json.contains(r#""char_vertical_scale":0"#), "{json}");
        assert!(!json.contains("NaN"), "{json}");
        assert!(!json.contains("inf"), "{json}");
    }

    #[test]
    fn base64_pads_every_tail_length() {
        assert_eq!(STANDARD.encode(b""), "");
        assert_eq!(STANDARD.encode(b"f"), "Zg==");
        assert_eq!(STANDARD.encode(b"fo"), "Zm8=");
        assert_eq!(STANDARD.encode(b"foo"), "Zm9v");
        assert_eq!(STANDARD.encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_quote_in_a_caption_cannot_close_the_string() {
        let json = caption(&caption_of(vec![cell(0, 0, "\"\\\n")]));
        assert!(json.contains(r#""text":"\"\\\n""#), "{json}");
    }
}

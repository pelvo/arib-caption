//! The independent-PES layer: caption bytes as they arrive on the wire.
//!
//! An ISDB caption PES payload is not the statement text — it is a *data
//! group* (ARIB STD-B24 part 3), which is either the management data that says
//! what languages and screen format are in use, or the statement data holding
//! the text and the DRCS glyph definitions. This module gets from the payload
//! down to the individual data units and stops there; turning a statement body
//! into characters is [`crate::decoder`]'s job.
//!
//! Everything here borrows the input. Nothing is copied, and nothing is
//! decoded, so a caller can cheaply look at the structure — which is what
//! `arib-caption dump` does.

use crate::model::CaptionKind;

/// Errors returned while parsing a caption PES data group or data unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Fewer bytes than the structure being read requires.
    Truncated,
    /// `data_identifier` was neither `0x80` (caption) nor `0x81` (superimpose).
    BadDataIdentifier(u8),
    /// `private_stream_id` must be `0xFF`.
    BadPrivateStreamId(u8),
    /// A data unit must start with the `0x1F` separator.
    BadUnitSeparator(u8),
    /// `num_languages` outside `1..=2`.
    BadLanguageCount(u8),
    /// A 5-byte BCD timecode contained a nibble outside `0..=9`.
    InvalidTimecode,
}

impl std::fmt::Display for ParseError {
    #[cold]
    #[optimize(size)]
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Truncated => formatter.write_str("truncated"),
            ParseError::BadDataIdentifier(v) => write!(formatter, "bad data_identifier 0x{v:02X}"),
            ParseError::BadPrivateStreamId(v) => {
                write!(formatter, "bad private_stream_id 0x{v:02X}")
            }
            ParseError::BadUnitSeparator(v) => write!(formatter, "bad unit_separator 0x{v:02X}"),
            ParseError::BadLanguageCount(v) => write!(formatter, "bad num_languages {v}"),
            ParseError::InvalidTimecode => formatter.write_str("invalid BCD timecode"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Which of the two interleaved data-group sequences this belongs to.
///
/// A and B alternate so a receiver can tell a fresh management block from the
/// retransmission of the one it already applied: same group means the same
/// block sent again (ARIB TR-B14 4.2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Data-group sequence A (bit 5 clear).
    A,
    /// Data-group sequence B (bit 5 set).
    B,
}

/// Presentation time mode of a data group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tmd {
    /// `00` — free: present when it arrives (the ordinary case; timing comes
    /// from the PES PTS).
    Free,
    /// `01` — real time: an STM accompanies the statement.
    RealTime,
    /// `10` — offset time: an OTM gives an offset to apply.
    OffsetTime,
    /// `11` — reserved.
    Reserved,
}

impl Tmd {
    fn from_bits(bits: u8) -> Tmd {
        match bits {
            0b00 => Tmd::Free,
            0b01 => Tmd::RealTime,
            0b10 => Tmd::OffsetTime,
            _ => Tmd::Reserved,
        }
    }
}

/// A 5-byte BCD timecode (OTM / STM): `hh:mm:ss.mmm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timecode {
    /// Hours (`0..=99`).
    pub hour: u8,
    /// Minutes (`0..=99`).
    pub minute: u8,
    /// Seconds (`0..=99`).
    pub second: u8,
    /// Milliseconds (`0..=999`).
    pub millis: u16,
}

fn bcd_nibble(nibble: u8) -> Result<u8, ParseError> {
    if nibble <= 9 {
        Ok(nibble)
    } else {
        Err(ParseError::InvalidTimecode)
    }
}

fn bcd_pair(byte: u8) -> Result<u8, ParseError> {
    let high = bcd_nibble(byte >> 4)?;
    let low = bcd_nibble(byte & 0x0f)?;
    Ok(high * 10 + low)
}

impl Timecode {
    fn parse(b: &[u8]) -> Result<Timecode, ParseError> {
        let hour = bcd_pair(b[0])?;
        let minute = bcd_pair(b[1])?;
        let second = bcd_pair(b[2])?;
        let ms_hundreds = u16::from(bcd_nibble(b[3] >> 4)?);
        let ms_tens = u16::from(bcd_nibble(b[3] & 0x0f)?);
        let ms_ones = u16::from(bcd_nibble(b[4] >> 4)?);
        Ok(Timecode {
            hour,
            minute,
            second,
            millis: ms_hundreds * 100 + ms_tens * 10 + ms_ones,
        })
    }

    /// Converts the timecode into total milliseconds.
    #[must_use]
    pub fn as_millis(&self) -> i64 {
        i64::from(self.hour) * 3_600_000
            + i64::from(self.minute) * 60_000
            + i64::from(self.second) * 1_000
            + i64::from(self.millis)
    }
}

/// Per-language entry of the caption management data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageInfo {
    /// 1-based language id, matching the `data_group_id` of that language's
    /// statement data.
    pub language_id: u8,
    /// Display mode (`DMF`): whether the caption is presented automatically,
    /// on request, or selectively.
    pub dmf: u8,
    /// Display condition, present only for the DMF values that carry one.
    pub display_condition: Option<u8>,
    /// ISO 639-2, e.g. `*b"jpn"`.
    pub iso639: [u8; 3],
    /// Raw writing-format value from management data (Table 9-7). Values `0..=4`
    /// map directly to CSI SWF; values `6..=13` map to SWF `5..=12`. Value `5`
    /// and values above `13` are reserved.
    pub format: u8,
    /// Character coding: 0 = 8-bit B24, 1 = UCS (UTF-8).
    pub tcs: u8,
    /// Roll-up mode.
    pub rollup: u8,
}

/// Header common to both kinds of data group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataGroupHeader {
    /// Interleaved data-group sequence (`A` or `B`).
    pub group: Group,
    /// `0` for management data, `1..=8` for a language's statement data.
    pub id: u8,
    /// 2-bit `data_group_version` field.
    pub version: u8,
    /// `data_group_link_number` byte.
    pub link_number: u8,
    /// `last_data_group_link_number` byte.
    pub last_link_number: u8,
    /// Byte size of the data-group body.
    pub size: usize,
}

/// Caption management data: what the following statements will look like.
#[derive(Clone, Debug)]
pub struct Management<'a> {
    /// Time management mode (`TMD`).
    pub tmd: Tmd,
    /// Offset time (`OTM`), present when `tmd == Tmd::OffsetTime`.
    pub otm: Option<Timecode>,
    /// Declared caption languages.
    pub languages: Vec<LanguageInfo>,
    units: &'a [u8],
}

/// Caption statement data: one screen of caption, as control codes and text.
#[derive(Clone, Debug)]
pub struct Statement<'a> {
    /// Which language's statement this is (the data group id, `1..=8`).
    pub language_id: u8,
    /// Time management mode (`TMD`).
    pub tmd: Tmd,
    /// Statement presentation time (`STM`), present for real-time and offset-time modes.
    pub stm: Option<Timecode>,
    units: &'a [u8],
}

impl<'a> Management<'a> {
    /// Iterates over the data units carried by this management block.
    #[must_use]
    pub fn units(&self) -> DataUnits<'a> {
        DataUnits { rest: self.units }
    }
}

impl<'a> Statement<'a> {
    /// Iterates over the data units carried by this statement block.
    #[must_use]
    pub fn units(&self) -> DataUnits<'a> {
        DataUnits { rest: self.units }
    }
}

/// Payload body of a parsed caption data group.
#[derive(Clone, Debug)]
pub enum DataGroup<'a> {
    /// Management data (`data_group_id == 0`).
    Management(Management<'a>),
    /// Language statement data (`data_group_id >= 1`).
    Statement(Statement<'a>),
}

/// A parsed caption PES payload.
#[derive(Clone, Debug)]
pub struct Parsed<'a> {
    /// Caption or superimpose stream kind from `data_identifier`.
    pub kind: CaptionKind,
    /// Parsed data-group header fields.
    pub header: DataGroupHeader,
    /// Parsed management or statement data group.
    pub group: DataGroup<'a>,
}

/// What a data unit holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataUnitKind {
    /// `0x20` — the statement body: control codes and character bytes.
    StatementBody,
    /// `0x28` — geometric shape.
    GeometricShape,
    /// `0x2C` — additional sound (built-in sound data).
    AdditionalSound,
    /// `0x30` — DRCS with 1-byte codes.
    Drcs1,
    /// `0x31` — DRCS with 2-byte codes.
    Drcs2,
    /// `0x34` — colour map.
    ColorMap,
    /// `0x35` — bitmap.
    Bitmap,
    /// Unrecognized `data_unit_parameter` byte.
    Unknown(u8),
}

impl DataUnitKind {
    fn from_parameter(p: u8) -> DataUnitKind {
        match p {
            0x20 => DataUnitKind::StatementBody,
            0x28 => DataUnitKind::GeometricShape,
            0x2c => DataUnitKind::AdditionalSound,
            0x30 => DataUnitKind::Drcs1,
            0x31 => DataUnitKind::Drcs2,
            0x34 => DataUnitKind::ColorMap,
            0x35 => DataUnitKind::Bitmap,
            other => DataUnitKind::Unknown(other),
        }
    }
}

/// One borrowed data unit inside a caption data group.
#[derive(Clone, Copy, Debug)]
pub struct DataUnit<'a> {
    /// Data-unit payload kind.
    pub kind: DataUnitKind,
    /// Borrowed data-unit bytes.
    pub bytes: &'a [u8],
}

/// Iterator over the data units of a data group.
///
/// Yields a [`ParseError`] and then stops if the loop is malformed: a data group
/// arrives whole or not at all, so there is nothing to resynchronize to.
#[derive(Clone, Debug)]
pub struct DataUnits<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for DataUnits<'a> {
    type Item = Result<DataUnit<'a>, ParseError>;

    #[inline]
    #[optimize(speed)]
    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        if self.rest.len() < 5 {
            std::hint::cold_path();
            self.rest = &[];
            return Some(Err(ParseError::Truncated));
        }
        let separator = self.rest[0];
        if separator != 0x1f {
            std::hint::cold_path();
            self.rest = &[];
            return Some(Err(ParseError::BadUnitSeparator(separator)));
        }
        let kind = DataUnitKind::from_parameter(self.rest[1]);
        let size = be24(&self.rest[2..5]);
        if 5 + size > self.rest.len() {
            std::hint::cold_path();
            self.rest = &[];
            return Some(Err(ParseError::Truncated));
        }
        let bytes = &self.rest[5..5 + size];
        self.rest = &self.rest[5 + size..];
        Some(Ok(DataUnit { kind, bytes }))
    }
}

#[inline]
fn be24(b: &[u8]) -> usize {
    (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2])
}

/// Parse one caption PES payload (starting at `data_identifier`).
///
/// # Errors
///
/// Returns [`ParseError`] when the payload is truncated, carries an unexpected
/// `data_identifier` or `private_stream_id`, declares an unsupported language
/// count, or contains a non-BCD timecode nibble.
#[optimize(speed)]
pub fn parse(payload: &[u8]) -> Result<Parsed<'_>, ParseError> {
    if payload.len() < 3 {
        std::hint::cold_path();
        return Err(ParseError::Truncated);
    }

    let kind = match payload[0] {
        0x80 => CaptionKind::Caption,
        0x81 => CaptionKind::Superimpose,
        other => {
            std::hint::cold_path();
            return Err(ParseError::BadDataIdentifier(other));
        }
    };
    if payload[1] != 0xff {
        std::hint::cold_path();
        return Err(ParseError::BadPrivateStreamId(payload[1]));
    }

    let begin = 3 + usize::from(payload[2] & 0x0f);
    if begin + 5 > payload.len() {
        std::hint::cold_path();
        return Err(ParseError::Truncated);
    }

    let data_group_id = (payload[begin] & 0b1111_1100) >> 2;
    let group = if data_group_id & 0x20 != 0 {
        Group::B
    } else {
        Group::A
    };
    let id = data_group_id & 0x1f;
    let size = usize::from(u16::from_be_bytes([payload[begin + 3], payload[begin + 4]]));
    let body_start = begin + 5;
    if body_start + size > payload.len() {
        std::hint::cold_path();
        return Err(ParseError::Truncated);
    }
    let header = DataGroupHeader {
        group,
        id,
        version: payload[begin] & 0x03,
        link_number: payload[begin + 1],
        last_link_number: payload[begin + 2],
        size,
    };
    let body = &payload[body_start..body_start + size];

    let group = if id == 0 {
        DataGroup::Management(parse_management(body)?)
    } else {
        DataGroup::Statement(parse_statement(id, body)?)
    };

    Ok(Parsed {
        kind,
        header,
        group,
    })
}

fn parse_management(body: &[u8]) -> Result<Management<'_>, ParseError> {
    if body.is_empty() {
        return Err(ParseError::Truncated);
    }
    let tmd = Tmd::from_bits((body[0] & 0b1100_0000) >> 6);
    let mut off = 1usize;

    let otm = if tmd == Tmd::OffsetTime {
        if off + 5 > body.len() {
            return Err(ParseError::Truncated);
        }
        let tc = Timecode::parse(&body[off..off + 5])?;
        off += 5;
        Some(tc)
    } else {
        None
    };

    if off >= body.len() {
        return Err(ParseError::Truncated);
    }
    let num_languages = body[off];
    off += 1;
    if num_languages == 0 || num_languages > 2 {
        return Err(ParseError::BadLanguageCount(num_languages));
    }

    let mut languages = Vec::with_capacity(usize::from(num_languages));
    for _ in 0..num_languages {
        if off + 5 > body.len() {
            return Err(ParseError::Truncated);
        }
        let language_tag = (body[off] & 0b1110_0000) >> 5;
        let dmf = body[off] & 0b0000_1111;
        off += 1;

        let display_condition = if matches!(dmf, 0b1100..=0b1110) {
            if off >= body.len() {
                return Err(ParseError::Truncated);
            }
            let dc = body[off];
            off += 1;
            Some(dc)
        } else {
            None
        };

        if off + 4 > body.len() {
            return Err(ParseError::Truncated);
        }
        let iso639 = [body[off], body[off + 1], body[off + 2]];
        off += 3;
        let format = (body[off] & 0b1111_0000) >> 4;
        let tcs = (body[off] & 0b0000_1100) >> 2;
        let rollup = body[off] & 0b0000_0011;
        off += 1;

        languages.push(LanguageInfo {
            language_id: language_tag + 1,
            dmf,
            display_condition,
            iso639,
            format,
            tcs,
            rollup,
        });
    }

    let units = data_unit_loop(body, off)?;
    Ok(Management {
        tmd,
        otm,
        languages,
        units,
    })
}

fn parse_statement(language_id: u8, body: &[u8]) -> Result<Statement<'_>, ParseError> {
    if body.is_empty() {
        return Err(ParseError::Truncated);
    }
    let tmd = Tmd::from_bits((body[0] & 0b1100_0000) >> 6);
    let mut off = 1usize;

    let stm = if matches!(tmd, Tmd::RealTime | Tmd::OffsetTime) {
        if off + 5 > body.len() {
            return Err(ParseError::Truncated);
        }
        let tc = Timecode::parse(&body[off..off + 5])?;
        off += 5;
        Some(tc)
    } else {
        None
    };

    let units = data_unit_loop(body, off)?;
    Ok(Statement {
        language_id,
        tmd,
        stm,
        units,
    })
}

fn data_unit_loop(body: &[u8], off: usize) -> Result<&[u8], ParseError> {
    if off + 3 > body.len() {
        return Err(ParseError::Truncated);
    }
    let len = be24(&body[off..off + 3]);
    let start = off + 3;
    if start + len > body.len() {
        return Err(ParseError::Truncated);
    }
    Ok(&body[start..start + len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_management_data() {
        let payload = [
            0x80, 0xff, 0xf0, 0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x01, 0x00, b'j', b'p', b'n',
            0x70, 0x00, 0x00, 0x00,
        ];
        let parsed = parse(&payload).expect("parse");
        assert_eq!(parsed.kind, CaptionKind::Caption);
        assert_eq!(parsed.header.group, Group::A);
        assert_eq!(parsed.header.id, 0);
        let DataGroup::Management(m) = parsed.group else {
            panic!("expected management data");
        };
        assert_eq!(m.tmd, Tmd::Free);
        assert_eq!(m.otm, None);
        assert_eq!(m.languages.len(), 1);
        assert_eq!(m.languages[0].iso639, *b"jpn");
        assert_eq!(m.languages[0].format, 7);
        assert_eq!(m.languages[0].language_id, 1);
        assert_eq!(m.units().count(), 0);
    }

    #[test]
    fn parses_statement_data_units() {
        let payload = [
            0x80, 0xff, 0xf0, 0x04, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x07, 0x1f, 0x20,
            0x00, 0x00, 0x02, 0x41, 0x42,
        ];
        let parsed = parse(&payload).expect("parse");
        let DataGroup::Statement(s) = parsed.group else {
            panic!("expected statement data");
        };
        assert_eq!(s.language_id, 1);
        let units: Vec<_> = s.units().map(Result::unwrap).collect();
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].kind, DataUnitKind::StatementBody);
        assert_eq!(units[0].bytes, &[0x41, 0x42]);
    }

    #[test]
    fn rejects_foreign_payload() {
        assert_eq!(
            parse(&[0x82, 0xff, 0xf0]).unwrap_err(),
            ParseError::BadDataIdentifier(0x82)
        );
        assert_eq!(
            parse(&[0x80, 0x00, 0xf0]).unwrap_err(),
            ParseError::BadPrivateStreamId(0x00)
        );
        assert_eq!(parse(&[0x80, 0xff]).unwrap_err(), ParseError::Truncated);
    }

    #[test]
    fn rejects_non_bcd_timecode_nibbles() {
        assert_eq!(
            Timecode::parse(&[0x12, 0x34, 0x56, 0x78, 0x90]),
            Ok(Timecode {
                hour: 12,
                minute: 34,
                second: 56,
                millis: 789,
            })
        );
        assert_eq!(
            Timecode::parse(&[0x1a, 0x00, 0x00, 0x00, 0x00]),
            Err(ParseError::InvalidTimecode)
        );
        assert_eq!(
            Timecode::parse(&[0x00, 0x00, 0x00, 0x00, 0xf0]),
            Err(ParseError::InvalidTimecode)
        );
    }

    #[test]
    fn group_b_is_not_group_a() {
        let payload = [
            0x80, 0xff, 0xf0, 0x80, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x01, 0x00, b'j', b'p', b'n',
            0x70, 0x00, 0x00, 0x00,
        ];
        let parsed = parse(&payload).expect("parse");
        assert_eq!(parsed.header.group, Group::B);
        assert_eq!(parsed.header.id, 0);
    }
}

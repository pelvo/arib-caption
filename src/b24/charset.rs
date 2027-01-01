//! Code point → character, for every graphic set a caption can designate.
//!
//! The kanji plane is the one set that is *not* tabulated here. Rows 1-83 of
//! the ARIB kanji set are JIS X 0208, so they come out of `encoding_rs`'s
//! EUC-JP decoder by mapping (ku, ten) onto the two-byte form, and JIS X 0213
//! plane 2 onto the three-byte form — 8000 codepoints of table for two byte
//! additions. Rows 84 and up are the ARIB additional symbols, which no
//! standard encoding knows, and those are in [`super::tables`].

use super::codesets::GraphicSet;
use super::tables;

/// The character a slot resolves to, plus its Private Use Area alias when the
/// symbol has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Decoded Unicode scalar value.
    pub text: char,
    /// Optional Private Use Area alias for ARIB additional symbols.
    pub pua: Option<char>,
}

/// GETA MARK — what a slot with no mapping shows, matching every other ARIB
/// decoder's convention.
pub const GETA: char = '〓';

/// Size flags that decide the halfwidth substitutions.
#[derive(Clone, Copy, Debug)]
pub struct SizeContext {
    /// True under MSZ (half width, full height), which is where a fullwidth
    /// glyph would look wrong in a text rendering.
    pub is_msz: bool,
    /// Replace fullwidth ASCII with halfwidth ASCII under MSZ.
    pub replace_msz_ascii: bool,
    /// Replace fullwidth Japanese punctuation and kana with halfwidth forms under MSZ.
    pub replace_msz_japanese: bool,
}

impl SizeContext {
    fn ascii(self) -> bool {
        self.is_msz && self.replace_msz_ascii
    }

    fn japanese(self) -> bool {
        self.is_msz && self.replace_msz_japanese
    }
}

#[inline]
fn mapped(cp: u32) -> Option<char> {
    if cp == 0 || cp == 0xfffd {
        return None;
    }
    char::from_u32(cp)
}

#[inline]
fn from_table(table: &[u32], index: usize) -> Resolved {
    let cp = table.get(index).copied().unwrap_or(0);
    Resolved {
        text: mapped(cp).unwrap_or(GETA),
        pua: None,
    }
}

/// Resolve a one-byte set's character. `code` is the `0x21..=0x7E` byte.
#[must_use]
#[inline]
#[optimize(speed)]
pub fn resolve_single(set: GraphicSet, code: u8, size: SizeContext) -> Option<Resolved> {
    let index = usize::from(code.checked_sub(0x21)?);
    Some(match set {
        GraphicSet::Hiragana | GraphicSet::ProportionalHiragana => {
            if code >= 0x79 && size.japanese() {
                from_table(&tables::KANA_SYMBOLS_HALFWIDTH, usize::from(code - 0x79))
            } else {
                from_table(&tables::HIRAGANA, index)
            }
        }
        GraphicSet::Katakana | GraphicSet::ProportionalKatakana => {
            if code >= 0x79 && size.japanese() {
                from_table(&tables::KANA_SYMBOLS_HALFWIDTH, usize::from(code - 0x79))
            } else {
                from_table(&tables::KATAKANA, index)
            }
        }
        GraphicSet::JisX0201Katakana => {
            if size.japanese() {
                from_table(&tables::JIS_X0201_KATAKANA_HALFWIDTH, index)
            } else {
                from_table(&tables::JIS_X0201_KATAKANA, index)
            }
        }
        GraphicSet::Alphanumeric | GraphicSet::ProportionalAlphanumeric => {
            if size.ascii() {
                from_table(&tables::ALPHANUMERIC_HALFWIDTH, index)
            } else {
                from_table(&tables::ALPHANUMERIC_FULLWIDTH, index)
            }
        }
        GraphicSet::LatinExtension => from_table(&tables::LATIN_EXTENSION, index),
        GraphicSet::LatinSpecial => from_table(&tables::LATIN_SPECIAL, index),
        _ => return None,
    })
}

/// Resolve a two-byte set's character from its `(ku, ten)` pair, both 0-based.
#[must_use]
#[inline]
#[optimize(speed)]
pub fn resolve_double(set: GraphicSet, ku: u32, ten: u32, size: SizeContext) -> Resolved {
    const GAIJI_BEGIN_KU: u32 = 84;

    if ku >= 94 || ten >= 94 {
        std::hint::cold_path();
        return Resolved {
            text: GETA,
            pua: None,
        };
    }

    match set {
        GraphicSet::JisX0213Kanji2 => euc_jp_plane2(ku, ten),
        GraphicSet::Kanji | GraphicSet::JisX0213Kanji1 | GraphicSet::AdditionalSymbols => {
            if ku >= GAIJI_BEGIN_KU {
                return additional_symbol(ku - GAIJI_BEGIN_KU, ten);
            }
            if ku < 2 && size.japanese() {
                return from_table(&tables::KANJI_SYMBOLS_HALFWIDTH, (ku * 94 + ten) as usize);
            }
            let mut resolved = euc_jp_plane1(ku, ten);
            if size.ascii() {
                let cp = resolved.text as u32;
                if (cp == 0x3000 || (0xff01..=0xff5e).contains(&cp))
                    && let Some(half) = char::from_u32((cp & 0xff) + 0x20)
                {
                    resolved.text = half;
                }
            }
            resolved
        }
        _ => Resolved {
            text: GETA,
            pua: None,
        },
    }
}

fn additional_symbol(row: u32, ten: u32) -> Resolved {
    let index = (row * 94 + ten) as usize;
    let ucs = tables::ADDITIONAL_SYMBOLS_UNICODE
        .get(index)
        .copied()
        .unwrap_or(0);
    let pua = tables::ADDITIONAL_SYMBOLS_PUA
        .get(index)
        .copied()
        .unwrap_or(0);
    let pua = if pua == ucs || !(0xe000..=0xf8ff).contains(&pua) {
        None
    } else {
        char::from_u32(pua)
    };
    Resolved {
        text: mapped(ucs).unwrap_or(GETA),
        pua,
    }
}

fn euc_jp_plane1(ku: u32, ten: u32) -> Resolved {
    let (Some(ku_byte), Some(ten_byte)) = (
        ku.checked_add(0xa1).and_then(|v| u8::try_from(v).ok()),
        ten.checked_add(0xa1).and_then(|v| u8::try_from(v).ok()),
    ) else {
        return Resolved {
            text: GETA,
            pua: None,
        };
    };
    decode_euc_jp(&[ku_byte, ten_byte])
}

fn euc_jp_plane2(ku: u32, ten: u32) -> Resolved {
    let (Some(ku_byte), Some(ten_byte)) = (
        ku.checked_add(0xa1).and_then(|v| u8::try_from(v).ok()),
        ten.checked_add(0xa1).and_then(|v| u8::try_from(v).ok()),
    ) else {
        return Resolved {
            text: GETA,
            pua: None,
        };
    };
    decode_euc_jp(&[0x8f, ku_byte, ten_byte])
}

#[inline]
#[optimize(speed)]
fn decode_euc_jp(bytes: &[u8]) -> Resolved {
    let mut decoder = encoding_rs::EUC_JP.new_decoder_without_bom_handling();
    let mut buf = [0u8; 4];
    let (result, _, written, had_error) = decoder.decode_to_utf8(bytes, &mut buf, true);
    let c = if had_error || result != encoding_rs::CoderResult::InputEmpty {
        GETA
    } else {
        std::str::from_utf8(&buf[..written])
            .ok()
            .and_then(|s| s.chars().next())
            .filter(|&c| c != '\u{fffd}')
            .unwrap_or(GETA)
    };
    Resolved { text: c, pua: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: SizeContext = SizeContext {
        is_msz: false,
        replace_msz_ascii: true,
        replace_msz_japanese: true,
    };
    const MSZ: SizeContext = SizeContext {
        is_msz: true,
        replace_msz_ascii: true,
        replace_msz_japanese: true,
    };

    #[test]
    fn kanji_comes_out_of_euc_jp() {
        let r = resolve_double(GraphicSet::Kanji, 15, 0, NORMAL);
        assert_eq!(r.text, '亜');
        assert_eq!(resolve_double(GraphicSet::Kanji, 3, 0, NORMAL).text, 'ぁ');
    }

    #[test]
    fn additional_symbols_carry_a_pua_alias() {
        let r = resolve_double(GraphicSet::AdditionalSymbols, 89, 53, NORMAL);
        assert_eq!(r.text as u32, 0x1f211);
        assert!(r.pua.is_some(), "expected a PUA alias");
    }

    #[test]
    fn hiragana_and_alphanumeric() {
        assert_eq!(
            resolve_single(GraphicSet::Hiragana, 0x22, NORMAL)
                .unwrap()
                .text,
            'あ'
        );
        assert_eq!(
            resolve_single(GraphicSet::Alphanumeric, 0x41, NORMAL)
                .unwrap()
                .text,
            'Ａ'
        );
        assert_eq!(
            resolve_single(GraphicSet::Alphanumeric, 0x41, MSZ)
                .unwrap()
                .text,
            'A'
        );
    }

    #[test]
    fn unmapped_slots_are_geta_not_panics() {
        assert!(resolve_single(GraphicSet::MosaicA, 0x21, NORMAL).is_none());
        assert_eq!(
            resolve_double(GraphicSet::AdditionalSymbols, 93, 93, NORMAL).text,
            GETA
        );
    }

    #[test]
    fn all_euc_jp_slots_match_allocating_decode() {
        for ku in 0u32..94 {
            for ten in 0u32..94 {
                let ku_byte = u8::try_from(ku + 0xa1).unwrap();
                let ten_byte = u8::try_from(ten + 0xa1).unwrap();
                for bytes in [&[ku_byte, ten_byte][..], &[0x8f, ku_byte, ten_byte][..]] {
                    let (decoded, _, had_error) = encoding_rs::EUC_JP.decode(bytes);
                    let expected = if had_error {
                        GETA
                    } else {
                        assert_eq!(
                            decoded.chars().count(),
                            1,
                            "expected single scalar for {bytes:02x?}: {decoded:?}"
                        );
                        decoded
                            .chars()
                            .next()
                            .filter(|&c| c != '\u{fffd}')
                            .unwrap_or(GETA)
                    };
                    assert_eq!(decode_euc_jp(bytes).text, expected, "bytes {bytes:02x?}");
                }
            }
        }
    }

    #[test]
    fn out_of_range_ku_or_ten_resolves_to_geta() {
        let geta = Resolved {
            text: GETA,
            pua: None,
        };
        for (set, ku, ten) in [
            (GraphicSet::Kanji, 94, 0),
            (GraphicSet::Kanji, 0, 94),
            (GraphicSet::Kanji, 256 + 15, 0),
            (GraphicSet::JisX0213Kanji2, 256 + 15, 0),
            (GraphicSet::Kanji, u32::MAX, u32::MAX),
            (GraphicSet::AdditionalSymbols, 94, 0),
        ] {
            assert_eq!(resolve_double(set, ku, ten, NORMAL), geta);
        }
    }
}

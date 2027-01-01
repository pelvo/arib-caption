//! Renderers: what to do with a decoded [`crate::model::Caption`].
//!
//! Each one keeps a different amount of what the broadcast sent, because each
//! answers a different question:
//!
//! - [`vtt`] — text and timing, for a subtitle track a browser can toggle.
//!   Position survives only as "this one was at the top".
//! - [`ass`] — placement, colour and size as well, for a sidecar beside a
//!   recording where a player will honour them.
//! - [`json`] — no rendering at all: the model itself, for a consumer that will
//!   draw it somewhere this process cannot reach. The live overlay in a browser
//!   is the one that exists.
//! - `bitmap` (next) — every pixel, including DRCS glyphs no font has, for the
//!   recording that should look exactly like the broadcast.
//!
//! They share the model, and [`timeline`], which answers the one question none
//! of them can answer alone: when a caption that stated no duration ends. Past
//! that they share nothing — a decoder change is visible to all of them, a
//! renderer change to none of the others.

pub mod ass;
pub mod json;
pub mod timeline;
pub mod vtt;

#[inline]
pub(super) fn push_two_digits(out: &mut String, value: u8) {
    out.push(char::from(b'0' + (value / 10)));
    out.push(char::from(b'0' + (value % 10)));
}

#[inline]
pub(super) fn push_three_digits(out: &mut String, value: u16) {
    out.push(char::from(b'0' + ((value / 100) % 10) as u8));
    push_two_digits(out, (value % 100) as u8);
}

pub(super) fn push_u32(out: &mut String, mut value: u32) {
    if value < 10 {
        out.push(char::from(b'0' + value.to_le_bytes()[0]));
        return;
    }
    if value < 100 {
        push_two_digits(out, value.to_le_bytes()[0]);
        return;
    }
    let mut buf = [0u8; 10];
    let mut idx = buf.len();
    while value > 0 {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    for &byte in &buf[idx..] {
        out.push(char::from(byte));
    }
}

pub(super) fn push_u64(out: &mut String, mut value: u64) {
    if let Ok(small) = u32::try_from(value) {
        push_u32(out, small);
        return;
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while value > 0 {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    for &byte in &buf[idx..] {
        out.push(char::from(byte));
    }
}

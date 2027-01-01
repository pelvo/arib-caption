//! `arib-caption` — decode the captions of a transport stream.
//!
//! Usage:
//!   arib-caption text  [--pid 0x130] [--limit N] < stream.ts
//!   arib-caption vtt   [--pid 0x130] [--anchor A] < stream.ts > subs.vtt
//!   arib-caption ass   [--pid 0x130] [--anchor A] [--font NAME] [--font-ratio R]
//!                                                  < rec.ts > rec.ass
//!   arib-caption cues  [--pid 0x130] [--regions] < stream.ts
//!   arib-caption dump  [--pid 0x130] [--limit N] < stream.ts
//!   arib-caption drcs  [--pid 0x130]             < stream.ts
//!   arib-caption pids                            < stream.ts
//!
//! `text` is for reading, `vtt` and `ass` write a subtitle file to sit beside a
//! recording, `cues` streams one JSON object per cue for a program that is
//! segmenting a live stream, `drcs` draws the glyphs a stream defined for
//! itself, and `dump` shows the data groups underneath — which is what to look
//! at when the text comes out empty.
//!
//! `vtt` keeps the words; `ass` keeps where they were, what colour, and how
//! wide the cells were, which is what a player with libass can draw back.
//! `cues --regions` keeps all of that too, but as the model rather than as a
//! rendering — for a consumer that is going to draw the caption itself.
//!
//! With no `--pid` the caption PID comes from the PMT: it differs per service,
//! and the superimpose stream looks identical apart from its component tag.

use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::str::FromStr;

use arib_caption::model::{Caption, CaptionKind, Duration};
use arib_caption::pes::{self, DataGroup, DataUnitKind};
use arib_caption::render::ass;
use arib_caption::render::json;
use arib_caption::render::timeline::{self, Timed, Timeline};
use arib_caption::render::vtt::{self, Cue, CueStream};
use arib_caption::ts::{self, PacketSplitter, PesAssembler, PesPacket, ServiceScanner};
use arib_caption::{Decoder, Options};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map_or("text", String::as_str);
    let mut pid: Option<u16> = None;
    let mut limit: Option<usize> = None;
    let mut anchor = Anchor::Auto;
    let mut font = ass::DEFAULT_FONT.to_string();
    let mut font_ratio = ass::DEFAULT_FONT_SIZE_RATIO;
    let mut regions = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                let Some(v) = args.get(i + 1).and_then(|v| parse_u16(v)) else {
                    fail("--pid wants a number, e.g. --pid 0x130");
                };
                pid = Some(v);
                i += 2;
            }
            "--limit" => {
                let Some(v) = args.get(i + 1).and_then(|v| v.parse().ok()) else {
                    fail("--limit wants a count");
                };
                limit = Some(v);
                i += 2;
            }
            "--anchor" => {
                let Some(v) = args.get(i + 1).and_then(|v| v.parse::<Anchor>().ok()) else {
                    fail("--anchor wants auto, caption, raw, or a number of milliseconds");
                };
                anchor = v;
                i += 2;
            }
            "--font" => {
                let Some(v) = args.get(i + 1) else {
                    fail("--font wants a family name");
                };
                font.clone_from(v);
                i += 2;
            }
            "--font-ratio" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|v| v.parse::<f32>().ok())
                    .filter(|v| *v > 0.0 && v.is_finite())
                else {
                    fail("--font-ratio wants the font's line box over its em, e.g. 1.395");
                };
                font_ratio = v;
                i += 2;
            }
            "--regions" => {
                regions = true;
                i += 1;
            }
            "-h" | "--help" => {
                usage();
                return;
            }
            other => fail(&format!("unknown argument {other}")),
        }
    }

    let result = match command {
        "text" => text(pid, limit),
        "vtt" => write_vtt(pid, anchor),
        "ass" => write_ass(pid, anchor, font, font_ratio),
        "cues" => cues(pid, regions),
        "dump" => dump(pid, limit),
        "drcs" => drcs(pid),
        "pids" => pids(),
        "-h" | "--help" => {
            usage();
            Ok(())
        }
        other => fail(&format!("unknown command {other}")),
    };

    if let Err(error) = result
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("arib-caption: write: {error}");
        std::process::exit(1);
    }
}

fn usage() {
    println!("arib-caption text [--pid 0x130] [--limit N] < stream.ts");
    println!("arib-caption vtt  [--pid 0x130] [--anchor A] < stream.ts > subs.vtt");
    println!(
        "arib-caption ass  [--pid 0x130] [--anchor A] [--font NAME] [--font-ratio R] \
         < rec.ts > rec.ass"
    );
    println!("arib-caption cues [--pid 0x130] [--regions] < stream.ts");
    println!("arib-caption dump [--pid 0x130] [--limit N] < stream.ts");
    println!("arib-caption drcs [--pid 0x130] < stream.ts");
    println!("arib-caption pids < stream.ts");
    println!();
    println!("--anchor decides what time zero is in a sidecar:");
    println!("  auto     the earliest audio/video PTS in the file (default) — what a player uses");
    println!("  caption  the first caption's own PTS");
    println!("  raw      none; times stay broadcast PTS, as the live `cues` form needs");
    println!("  <ms>     that many milliseconds of PTS");
    println!();
    println!("--regions adds the whole caption model to each `cues` line — where the");
    println!("  cells were, their colours, sizes and DRCS bitmaps — for a consumer");
    println!("  that draws the caption itself instead of showing the words.");
}

#[derive(Clone, Copy, Debug)]
enum Anchor {
    Auto,
    Caption,
    Raw,
    Fixed(i64),
}

impl FromStr for Anchor {
    type Err = std::num::ParseIntError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Anchor::Auto),
            "caption" => Ok(Anchor::Caption),
            "raw" | "none" => Ok(Anchor::Raw),
            other => other.parse().map(Anchor::Fixed),
        }
    }
}

impl Anchor {
    fn resolve(self, media_pts: Option<i64>, first_caption: Option<i64>) -> i64 {
        match self {
            Anchor::Auto => media_pts.or(first_caption).unwrap_or(0),
            Anchor::Caption => first_caption.unwrap_or(0),
            Anchor::Raw => 0,
            Anchor::Fixed(ms) => ms,
        }
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("arib-caption: {msg}");
    std::process::exit(2);
}

fn parse_u16(s: &str) -> Option<u16> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        s.parse().ok()
    }
}

fn text(pid: Option<u16>, limit: Option<usize>) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut shown = 0usize;
    let mut write_error: Option<io::Error> = None;

    let stats = for_each_caption(pid, Options::default(), |caption| {
        let pts = caption
            .pts_ms
            .map_or_else(|| "--:--:--.---".into(), vtt::timestamp);
        let dur = match caption.duration {
            Duration::Indefinite => "until next".to_string(),
            Duration::Millis(ms) => format!("{:.1}s", f64::from(ms) / 1000.0),
        };
        let mut flags = Vec::new();
        if caption.clear_screen {
            flags.push("clear".to_string());
        }
        if !caption.drcs.is_empty() {
            flags.push(format!("drcs={}", caption.drcs.len()));
        }
        let ruby = caption.regions.iter().filter(|r| r.is_ruby).count();
        if ruby > 0 {
            flags.push(format!("ruby={ruby}"));
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(" "))
        };
        let at = caption
            .regions
            .iter()
            .filter(|r| !r.is_ruby)
            .map(|r| format!("{},{}", r.x, r.y))
            .collect::<Vec<_>>()
            .join(" ");
        if let Err(error) = writeln!(
            out,
            "{pts} +{dur} {}x{} at={at}{flags} {}",
            caption.plane_width,
            caption.plane_height,
            caption.text.replace('\n', " / ")
        ) {
            write_error = Some(error);
            return false;
        }
        shown += 1;
        !matches!(limit, Some(n) if shown >= n)
    });

    if let Some(error) = write_error {
        return Err(error);
    }
    writeln!(out, "# {shown} captions, {} errors", stats.errors)
}

fn write_vtt(pid: Option<u16>, anchor: Anchor) -> io::Result<()> {
    let mut stream = CueStream::new();
    let mut cues: Vec<Cue> = Vec::new();
    let mut first_caption = None;
    let stats = for_each_caption(pid, Options::default(), |caption| {
        first_caption = first_caption.or(caption.pts_ms);
        if let Some(cue) = stream.push(&caption) {
            cues.push(cue);
        }
        true
    });
    if let Some(cue) = stream.flush() {
        cues.push(cue);
    }

    let base = anchor.resolve(stats.start_pts, first_caption);
    for cue in &mut cues {
        cue.start_ms = timeline::rebase(cue.start_ms, base);
        cue.end_ms = timeline::rebase(cue.end_ms, base);
    }

    let stdout = io::stdout();
    let mut out = stdout.lock();
    out.write_all(vtt::to_file(&cues).as_bytes())?;
    eprintln!(
        "arib-caption: {} cues, time zero at PTS {base} ms",
        cues.len()
    );
    Ok(())
}

fn write_ass(pid: Option<u16>, anchor: Anchor, font: String, font_ratio: f32) -> io::Result<()> {
    let options = Options {
        replace_msz_fullwidth_ascii: false,
        ..Options::default()
    };

    let mut line: Timeline<Caption> = Timeline::new();
    let mut events: Vec<Timed<Caption>> = Vec::new();
    let mut first_caption = None;
    let stats = for_each_caption(pid, options, |caption| {
        first_caption = first_caption.or(caption.pts_ms);
        let shown = (!caption.is_empty()).then(|| caption.clone());
        if let Some(event) = line.push(&caption, shown) {
            events.push(event);
        }
        true
    });
    if let Some(event) = line.flush() {
        events.push(event);
    }

    let base = anchor.resolve(stats.start_pts, first_caption);
    for event in &mut events {
        event.start_ms = timeline::rebase(event.start_ms, base);
        event.end_ms = timeline::rebase(event.end_ms, base);
    }

    let stdout = io::stdout();
    let mut out = stdout.lock();
    out.write_all(
        ass::to_file(
            &events,
            &ass::Options {
                font,
                font_size_ratio: font_ratio,
            },
        )
        .as_bytes(),
    )?;
    eprintln!(
        "arib-caption: {} captions, time zero at PTS {base} ms",
        events.len()
    );
    Ok(())
}

fn cues(pid: Option<u16>, regions: bool) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut stream = CueStream::new();
    let mut recent: VecDeque<(i64, String)> = VecDeque::new();
    let mut write_error: Option<io::Error> = None;

    let emit = |out: &mut dyn Write,
                cue: &Cue,
                open: bool,
                recent: &VecDeque<(i64, String)>|
     -> io::Result<()> {
        write!(
            out,
            r#"{{"start_ms":{},"end_ms":{},"open":{},"top":{},"text":"{}""#,
            cue.start_ms,
            cue.end_ms,
            open,
            cue.top,
            json::escape(&cue.text)
        )?;
        if let Some((_, caption)) = recent.iter().find(|(pts, _)| *pts == cue.start_ms) {
            write!(out, r#","caption":{caption}"#)?;
        }
        writeln!(out, "}}")?;
        out.flush()
    };

    for_each_caption(pid, Options::default(), |caption| {
        if regions
            && let Some(pts) = caption.pts_ms
            && !caption.is_empty()
        {
            recent.push_back((pts, json::caption(&caption)));
            while recent.len() > 8 {
                recent.pop_front();
            }
        }
        if let Some(cue) = stream.push(&caption)
            && let Err(error) = emit(&mut out, &cue, false, &recent)
        {
            write_error = Some(error);
            return false;
        }
        if let Some(cue) = stream.pending()
            && let Err(error) = emit(&mut out, &cue, true, &recent)
        {
            write_error = Some(error);
            return false;
        }
        true
    });
    if let Some(error) = write_error {
        return Err(error);
    }
    if let Some(cue) = stream.flush() {
        emit(&mut out, &cue, false, &recent)?;
    }
    Ok(())
}

fn drcs(pid: Option<u16>) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut seen: HashSet<String> = HashSet::new();
    let mut write_error: Option<io::Error> = None;

    for_each_caption(pid, Options::default(), |caption| {
        for glyph in caption.drcs.values() {
            if seen.contains(&glyph.md5) {
                continue;
            }
            seen.insert(glyph.md5.clone());
            if let Err(error) = writeln!(
                out,
                "md5={} {}x{} depth={} ({} bpp){}",
                glyph.md5,
                glyph.width,
                glyph.height,
                glyph.depth,
                glyph.depth_bits,
                match glyph.alternative {
                    Some(c) => format!(" → {c}"),
                    None => String::new(),
                }
            ) {
                write_error = Some(error);
                return false;
            }
            for y in 0..glyph.height {
                let row: String = (0..glyph.width)
                    .map(|x| match glyph.level(x, y) {
                        0 => ' ',
                        l if u32::from(l) + 1 == glyph.depth => '#',
                        _ => '+',
                    })
                    .collect();
                if let Err(error) = writeln!(out, "  |{row}|") {
                    write_error = Some(error);
                    return false;
                }
            }
        }
        true
    });

    if let Some(error) = write_error {
        return Err(error);
    }
    if seen.is_empty() {
        eprintln!("arib-caption: no DRCS glyphs in this stream");
    } else {
        eprintln!("arib-caption: {} distinct glyphs", seen.len());
    }
    Ok(())
}

fn pids() -> io::Result<()> {
    let mut scanner = ServiceScanner::new();
    for_each_packet(|packet| {
        scanner.push(packet);
        true
    });
    if scanner.streams().is_empty() {
        eprintln!("arib-caption: no caption stream in the PMT");
        std::process::exit(1);
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for s in scanner.streams() {
        let kind = if s.is_superimpose() {
            "superimpose"
        } else {
            "caption"
        };
        let tag = s
            .component_tag
            .map_or_else(|| "-".into(), |t| format!("0x{t:02x}"));
        writeln!(
            out,
            "pid=0x{:04x} service=0x{:04x} component_tag={} {}",
            s.pid, s.service_id, tag, kind
        )?;
    }
    Ok(())
}

fn dump(pid: Option<u16>, limit: Option<usize>) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut groups = 0usize;
    let mut errors = 0usize;
    let mut write_error: Option<io::Error> = None;

    for_each_pes(pid, |packet| {
        let parsed = match pes::parse(&packet.payload) {
            Ok(p) => p,
            Err(e) => {
                if let Err(error) = writeln!(out, "!! {e} ({} bytes)", packet.payload.len()) {
                    write_error = Some(error);
                    return false;
                }
                errors += 1;
                return true;
            }
        };
        groups += 1;
        let pts = packet.pts_ms().map_or_else(
            || "-".into(),
            |ms| format!("{}.{:03}", ms / 1000, ms % 1000),
        );
        let seq = match parsed.header.group {
            pes::Group::A => 'A',
            pes::Group::B => 'B',
        };
        let write_result = match &parsed.group {
            DataGroup::Management(m) => {
                let langs: Vec<String> = m
                    .languages
                    .iter()
                    .map(|l| {
                        format!(
                            "{}(id={} fmt={} tcs={} dmf=0x{:x})",
                            String::from_utf8_lossy(&l.iso639),
                            l.language_id,
                            l.format,
                            l.tcs,
                            l.dmf
                        )
                    })
                    .collect();
                writeln!(
                    out,
                    "pts={pts} seq={seq} mgmt tmd={:?} langs=[{}] {}",
                    m.tmd,
                    langs.join(" "),
                    units(m.units())
                )
            }
            DataGroup::Statement(s) => writeln!(
                out,
                "pts={pts} seq={seq} stmt lang={} tmd={:?} {}",
                s.language_id,
                s.tmd,
                units(s.units())
            ),
        };
        if let Err(error) = write_result {
            write_error = Some(error);
            return false;
        }
        !matches!(limit, Some(n) if groups >= n)
    });

    if let Some(error) = write_error {
        return Err(error);
    }
    writeln!(out, "# {groups} data groups, {errors} unparseable")
}

fn units(iter: pes::DataUnits<'_>) -> String {
    let mut out = String::new();
    for unit in iter {
        if !out.is_empty() {
            out.push(',');
        }
        match unit {
            Ok(u) => {
                let name = match u.kind {
                    DataUnitKind::StatementBody => "body",
                    DataUnitKind::Drcs1 => "drcs1",
                    DataUnitKind::Drcs2 => "drcs2",
                    DataUnitKind::Bitmap => "bitmap",
                    DataUnitKind::ColorMap => "colormap",
                    DataUnitKind::GeometricShape => "geometric",
                    DataUnitKind::AdditionalSound => "sound",
                    DataUnitKind::Unknown(p) => {
                        let _ = write!(out, "unknown(0x{p:02x})({})", u.bytes.len());
                        continue;
                    }
                };
                let _ = write!(out, "{name}({})", u.bytes.len());
            }
            Err(e) => {
                let _ = write!(out, "!{e}");
            }
        }
    }
    if out.is_empty() {
        "units=-".into()
    } else {
        format!("units={out}")
    }
}

#[derive(Default)]
struct Stats {
    errors: usize,
    start_pts: Option<i64>,
}

fn for_each_caption(
    pid: Option<u16>,
    options: Options,
    mut f: impl FnMut(Caption) -> bool,
) -> Stats {
    let mut decoder = Decoder::new(CaptionKind::Caption, options);
    let mut errors = 0usize;
    let start_pts = for_each_pes(pid, |packet| {
        match decoder.decode(&packet.payload, packet.pts_ms()) {
            Ok(Some(caption)) => f(caption),
            Ok(None) => true,
            Err(e) => {
                eprintln!("arib-caption: {e}");
                errors += 1;
                true
            }
        }
    });
    Stats { errors, start_pts }
}

const START_PTS_PACKETS: usize = 20_000;

fn for_each_pes(pid: Option<u16>, mut f: impl FnMut(&PesPacket) -> bool) -> Option<i64> {
    let mut stream_pid_scanner = ServiceScanner::new();
    let mut assembler = pid.map(PesAssembler::new);
    let mut found_any = assembler.is_some();
    let mut start_pts: Option<i64> = None;
    let mut scanned_packets = 0usize;

    for_each_packet(|packet| {
        if scanned_packets < START_PTS_PACKETS {
            scanned_packets += 1;
            if let Some(pts) = ts::pes_pts_ms(packet) {
                start_pts = Some(start_pts.map_or(pts, |seen: i64| seen.min(pts)));
            }
        }
        if assembler.is_none() {
            stream_pid_scanner.push(packet);
            if let Some(found) = stream_pid_scanner.caption_pid() {
                eprintln!("arib-caption: caption pid 0x{found:04x} (from PMT)");
                assembler = Some(PesAssembler::new(found));
                found_any = true;
            }
        }
        let Some(asm) = assembler.as_mut() else {
            return true;
        };
        match asm.push(packet) {
            Some(pes_packet) => f(&pes_packet),
            None => true,
        }
    });

    if let Some(asm) = assembler.as_mut()
        && let Some(pes_packet) = asm.flush()
    {
        f(&pes_packet);
    }
    if !found_any {
        eprintln!("arib-caption: no caption stream found (try --pid)");
        std::process::exit(1);
    }
    start_pts
}

fn for_each_packet(mut f: impl FnMut(&[u8]) -> bool) {
    let mut splitter = PacketSplitter::new();
    let mut stdin = io::stdin().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stdin.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("arib-caption: read: {e}");
                std::process::exit(1);
            }
        };
        splitter.feed(&buf[..n]);
        while let Some(packet) = splitter.next_packet() {
            if !f(&packet) {
                return;
            }
        }
    }
}

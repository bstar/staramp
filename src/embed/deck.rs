//! The desktop deck: STAR/AMP's player as STAR/FOLD shows it on its OS/2 Warp
//! and NeXTSTEP desktops. One layout, drawn in each desktop's greys: an
//! engraved faceplate, a rounded phosphor display (segment clock, dot-matrix
//! title, LED analyzer), a seek bar with a minute scale, and keycaps with
//! lamps in trays. Hosts too small for it get the ordinary native player.
use super::{native::hex, render::PlayerRenderState, GraphicsConfig, Palette};
use crate::audio::player::PlayState;
use crate::playlist::queue::RepeatMode;
use crate::vis::mode::VisMode;
use starcore::native_surface::{HitRegion, PixelRect as R, Surface};

/// The smallest logical deck. Below it the host gets the ordinary player.
const MIN_W: u16 = 680;
const MIN_H: u16 = 216;
/// Shorter decks drop the faceplate and give its rows to the display.
const FACEPLATE_H: u16 = 250;

const PHOSPHOR: [u8; 3] = [0x6f, 0xf2, 0xdc];
const GLASS: [u8; 3] = [0x06, 0x0c, 0x0d];
const GLASS_LINE: [u8; 3] = [0x1c, 0x2a, 0x2b];
const RED: [u8; 3] = [0xe8, 0x55, 0x3f];
const AMBER: [u8; 3] = [0xf2, 0xb2, 0x34];
const PEAK: [u8; 3] = [0xc8, 0xfb, 0xf2];
const LAMP_ON: [u8; 3] = [0x3f, 0xe0, 0x7a];
const LAMP_OFF: [u8; 3] = [0x4a, 0x4f, 0x4c];
const LAMP_WELL: [u8; 3] = [0x2a, 0x2a, 0x2a];

/// The cabinet's margin either side of the display.
const SIDE: u16 = 28;

/// Which desktop the host draws, as named in Configure's `chrome`: STAR/CORE's
/// one list of period chromes, shared with the host and the desktop.
pub use starcore::theme::desktop::Chrome;

/// The colours STAR/AMP wears on a desktop: its own theme for that desktop
/// (a user's file of the same name first), never the host's. A host only
/// says which desktop it is on.
pub fn palette(chrome: Chrome) -> Palette {
    Palette::for_chrome(&crate::theme::builtin::resolve_named(chrome.theme()).0)
}

/// One desktop's greys. The display is the same phosphor glass on both.
struct Look {
    face: [u8; 3],
    ink: [u8; 3],
    dim: [u8; 3],
    engraved: [u8; 3],
    engraved_small: [u8; 3],
    emboss: [u8; 3],
    rule: [u8; 3],
    tray: [u8; 3],
    tray_edge: [u8; 3],
    key_edge: [u8; 3],
    key_top: [u8; 3],
    key_bottom: [u8; 3],
    key_light: [u8; 3],
    key_shade: [u8; 3],
    key_radius: u16,
    tray_radius: u16,
    accent: [u8; 3],
    groove: [u8; 3],
    groove_edge: [u8; 3],
    bevel_dark: [u8; 3],
    bevel_light: [u8; 3],
    lamp_dark: [u8; 3],
    lamp_light: [u8; 3],
}

impl Look {
    fn new(chrome: Chrome, palette: &Palette) -> Self {
        match chrome {
            Chrome::Warp => Self {
                face: palette.bg,
                ink: [0x00, 0x00, 0x00],
                dim: [0x40, 0x40, 0x40],
                engraved: [0x3a, 0x3a, 0x3a],
                engraved_small: [0x5a, 0x5a, 0x5a],
                emboss: [0xf4, 0xf4, 0xf4],
                rule: [0x9a, 0x9a, 0x9a],
                tray: [0xba, 0xba, 0xba],
                tray_edge: [0xa0, 0xa0, 0xa0],
                key_edge: [0x7c, 0x7c, 0x7c],
                key_top: [0xe2, 0xe2, 0xe2],
                key_bottom: [0xcd, 0xcd, 0xcd],
                key_light: [0xf6, 0xf6, 0xf6],
                key_shade: [0xb8, 0xb8, 0xb8],
                key_radius: 3,
                tray_radius: 6,
                accent: palette.accent,
                groove: [0xb0, 0xb0, 0xb0],
                groove_edge: [0x8a, 0x8a, 0x8a],
                bevel_dark: [0x80, 0x80, 0x80],
                bevel_light: [0xff, 0xff, 0xff],
                lamp_dark: [0x8a, 0x8a, 0x8a],
                lamp_light: [0xf2, 0xf2, 0xf2],
            },
            // NeXTSTEP's four greys: lighter keys on the darker face, black
            // and dark-grey shading, white light, squarer corners.
            Chrome::Nextstep => Self {
                face: palette.bg,
                ink: [0x00, 0x00, 0x00],
                dim: [0x22, 0x22, 0x22],
                engraved: [0x22, 0x22, 0x22],
                engraved_small: [0x3a, 0x3a, 0x3a],
                emboss: [0xd4, 0xd4, 0xd4],
                rule: [0x55, 0x55, 0x55],
                tray: [0x96, 0x96, 0x96],
                tray_edge: [0x6e, 0x6e, 0x6e],
                key_edge: [0x44, 0x44, 0x44],
                key_top: [0xcc, 0xcc, 0xcc],
                key_bottom: [0xb6, 0xb6, 0xb6],
                key_light: [0xf0, 0xf0, 0xf0],
                key_shade: [0x8e, 0x8e, 0x8e],
                key_radius: 2,
                tray_radius: 3,
                accent: [0x22, 0x22, 0x22],
                groove: [0x8e, 0x8e, 0x8e],
                groove_edge: [0x55, 0x55, 0x55],
                bevel_dark: [0x55, 0x55, 0x55],
                bevel_light: [0xff, 0xff, 0xff],
                lamp_dark: [0x55, 0x55, 0x55],
                lamp_light: [0xe0, 0xe0, 0xe0],
            },
        }
    }
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (f32::from(a[i]) * t + f32::from(b[i]) * (1. - t)).round() as u8)
}

fn fill(s: &mut Surface, r: R, c: [u8; 3], radius: u16) {
    if r.width > 0 && r.height > 0 {
        s.fill(r, &hex(c), radius);
    }
}

// Advance widths of the bundled Liberation Sans, in thousandths of an em, for
// printable ASCII. The deck letter-spaces and centres its own lettering.
const SANS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const SANS_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

fn advance(c: char, size: u16, bold: bool) -> f32 {
    let table = if bold { &SANS_BOLD } else { &SANS };
    let units = match c {
        ' '..='~' => table[c as usize - 32],
        '−' => 584,
        '∞' => 713,
        '·' => 278,
        '—' => 1000,
        '…' => 1000,
        _ => 600,
    };
    f32::from(units) * f32::from(size) / 1000.
}

fn text_width(text: &str, size: u16, bold: bool, spacing: f32) -> u16 {
    let n = text.chars().count() as f32;
    let width: f32 = text.chars().map(|c| advance(c, size, bold)).sum();
    (width + spacing * (n - 1.).max(0.)).ceil() as u16
}

/// Lettering at a fixed left edge, letter-spaced, vertically centred on `mid`.
#[allow(clippy::too_many_arguments)]
fn letters(
    s: &mut Surface,
    x: u16,
    mid: u16,
    text: &str,
    color: [u8; 3],
    size: u16,
    bold: bool,
    spacing: f32,
) -> u16 {
    let line = size * 6 / 5 + 2;
    let top = mid.saturating_sub(line / 2);
    if spacing == 0. {
        let width = text_width(text, size, bold, 0.);
        s.text(
            R::new(x, top, width + 4, line),
            text,
            &hex(color),
            size,
            bold,
        );
        return x + width;
    }
    let mut pen = f32::from(x);
    for c in text.chars() {
        let w = advance(c, size, bold);
        if c != ' ' {
            s.text(
                R::new(pen.round() as u16, top, w.ceil() as u16 + 4, line),
                c.to_string(),
                &hex(color),
                size,
                bold,
            );
        }
        pen += w + spacing;
    }
    (pen - spacing).round() as u16
}

/// Engraved lettering: a light copy one pixel below the ink.
#[allow(clippy::too_many_arguments)]
fn engraved(
    s: &mut Surface,
    x: u16,
    mid: u16,
    text: &str,
    ink: [u8; 3],
    light: [u8; 3],
    size: u16,
    spacing: f32,
) -> u16 {
    letters(s, x, mid + 1, text, light, size, true, spacing);
    letters(s, x, mid, text, ink, size, true, spacing)
}

/// A one-bit picture: `#` pixels, merged into horizontal runs.
fn bitmap(s: &mut Surface, x: u16, y: u16, rows: &[&str], color: [u8; 3]) {
    for (dy, row) in rows.iter().enumerate() {
        let bytes = row.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'#' {
                let start = i;
                while i < bytes.len() && bytes[i] == b'#' {
                    i += 1;
                }
                fill(
                    s,
                    R::new(x + start as u16, y + dy as u16, (i - start) as u16, 1),
                    color,
                    0,
                );
            } else {
                i += 1;
            }
        }
    }
}

fn bitmap_size(rows: &[&str]) -> (u16, u16) {
    (
        rows.iter().map(|r| r.len()).max().unwrap_or(0) as u16,
        rows.len() as u16,
    )
}

const SHUFFLE: &[&str] = &[
    "..........#..",
    "##.......####",
    "..#.....#.#..",
    "...#...#.....",
    "....#.#......",
    ".....#.......",
    "....#.#......",
    "...#...#.....",
    "..#.....#.#..",
    "##.......####",
    "..........#..",
];
const REPEAT: &[&str] = &[
    ".........#...",
    "..##########.",
    ".#.......#..#",
    "#...........#",
    "#...........#",
    "#...........#",
    "#..#.......#.",
    ".##########..",
    "...#.........",
];
const SPECTRUM: &[&str] = &[
    "......##...",
    "......##...",
    "...##.##...",
    "...##.##...",
    "...##.##.##",
    "##.##.##.##",
    "##.##.##.##",
    "##.##.##.##",
    "##.##.##.##",
];
const SCOPE: &[&str] = &[
    "..##........##....",
    ".#..#......#..#...",
    "#....#....#....#..",
    "......#..#......#.",
    ".......##........#",
];
const SPEAKER: &[&str] = &[
    "......#.......",
    ".....##....#..",
    "....###.#...#.",
    "#######..#..#.",
    "#######..#..#.",
    "#######..#..#.",
    "....###.#...#.",
    ".....##....#..",
    "......#.......",
];

/// Transport glyphs, built from rows so they stay crisp at any density.
fn glyph(s: &mut Surface, x: u16, y: u16, name: &str, color: [u8; 3]) {
    let triangle = |s: &mut Surface, x: u16, y: u16, right: bool| {
        for i in 0..11u16 {
            let w = 6 - i.abs_diff(5);
            let x = if right { x } else { x + 6 - w };
            fill(s, R::new(x, y + i, w, 1), color, 0);
        }
    };
    match name {
        "previous" => {
            fill(s, R::new(x, y, 2, 11), color, 0);
            triangle(s, x + 3, y, false);
        }
        "next" => {
            triangle(s, x, y, true);
            fill(s, R::new(x + 7, y, 2, 11), color, 0);
        }
        "play" => {
            triangle(s, x, y, true);
            fill(s, R::new(x + 9, y, 2, 11), color, 0);
            fill(s, R::new(x + 13, y, 2, 11), color, 0);
        }
        "stop" => fill(s, R::new(x, y + 1, 9, 9), color, 0),
        _ => {}
    }
}

fn glyph_size(name: &str) -> (u16, u16) {
    match name {
        "previous" | "next" => (9, 11),
        "play" => (15, 11),
        "stop" => (9, 11),
        "shuffle" => bitmap_size(SHUFFLE),
        "repeat" => bitmap_size(REPEAT),
        "spectrum" => bitmap_size(SPECTRUM),
        "scope" => bitmap_size(SCOPE),
        "mute" => bitmap_size(SPEAKER),
        _ => (0, 0),
    }
}

fn draw_glyph(s: &mut Surface, x: u16, y: u16, name: &str, color: [u8; 3]) {
    match name {
        "shuffle" => bitmap(s, x, y, SHUFFLE, color),
        "repeat" => bitmap(s, x, y, REPEAT, color),
        "spectrum" => bitmap(s, x, y, SPECTRUM, color),
        "scope" => bitmap(s, x, y, SCOPE, color),
        "mute" => bitmap(s, x, y, SPEAKER, color),
        _ => glyph(s, x, y, name, color),
    }
}

/// A raised key: dark edge, a four-step face, a light top and a shaded foot.
fn keycap(s: &mut Surface, r: R, look: &Look) {
    fill(s, r, look.key_edge, look.key_radius);
    let inner = R::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2);
    let middle = mix(look.key_top, look.key_bottom, 0.5);
    fill(s, inner, middle, look.key_radius.saturating_sub(1));
    let band = inner.height / 4;
    for i in 0..4u16 {
        let t = 1. - f32::from(i) / 3.;
        let y = inner.y + i * band;
        let height = if i == 3 {
            inner.height - 3 * band
        } else {
            band
        };
        let inset = if i == 0 || i == 3 { 1 } else { 0 };
        fill(
            s,
            R::new(inner.x + inset, y, inner.width - inset * 2, height),
            mix(look.key_top, look.key_bottom, t),
            0,
        );
    }
    fill(
        s,
        R::new(inner.x + 2, inner.y, inner.width.saturating_sub(4), 1),
        look.key_light,
        0,
    );
    fill(
        s,
        R::new(
            inner.x + 2,
            inner.y + inner.height - 1,
            inner.width.saturating_sub(4),
            1,
        ),
        look.key_shade,
        0,
    );
}

/// The small indicator window at the top of every deck key.
fn lamp(s: &mut Surface, x: u16, y: u16, lit: bool, look: &Look) {
    fill(s, R::new(x, y, 20, 7), look.lamp_light, 2);
    fill(s, R::new(x, y, 19, 6), look.lamp_dark, 2);
    fill(s, R::new(x + 1, y + 1, 18, 5), LAMP_WELL, 1);
    fill(
        s,
        R::new(x + 2, y + 2, 16, 3),
        if lit { LAMP_ON } else { LAMP_OFF },
        0,
    );
}

struct Key<'a> {
    action: &'a str,
    width: u16,
    glyph: &'a str,
    label: &'a str,
    lit: bool,
}

const TRAY_H: u16 = 46;
const KEY_H: u16 = 38;

fn tray_width(widths: impl IntoIterator<Item = u16>) -> u16 {
    let (sum, n) = widths
        .into_iter()
        .fold((0u16, 0u16), |(sum, n), w| (sum + w, n + 1));
    sum + 8 + 3 * n.saturating_sub(1)
}

fn tray(s: &mut Surface, r: R, look: &Look) {
    fill(s, r, look.tray_edge, look.tray_radius);
    fill(
        s,
        R::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2),
        look.tray,
        look.tray_radius.saturating_sub(1),
    );
}

/// A tray of keys, each with a lamp over its glyph and label.
fn keys(s: &mut Surface, x: u16, y: u16, keys: &[Key<'_>], look: &Look) -> u16 {
    let width = tray_width(keys.iter().map(|k| k.width));
    tray(s, R::new(x, y, width, TRAY_H), look);
    let mut kx = x + 4;
    for key in keys {
        let r = R::new(kx, y + 4, key.width, KEY_H);
        keycap(s, r, look);
        lamp(s, r.x + (r.width - 20) / 2, r.y + 4, key.lit, look);
        let (gw, gh) = glyph_size(key.glyph);
        let label = if key.label.is_empty() {
            0
        } else {
            text_width(key.label, 12, false, 0.) + 7
        };
        let left = r.x + r.width.saturating_sub(gw + label) / 2;
        let mid = r.y + 24;
        let gy = mid - gh / 2;
        draw_glyph(s, left + 1, gy + 1, key.glyph, look.key_light);
        draw_glyph(s, left, gy, key.glyph, [0x1a, 0x1a, 0x1a]);
        if label > 0 {
            letters(s, left + gw + 7, mid, key.label, look.ink, 12, false, 0.);
        }
        s.hits.push(HitRegion {
            rect: r,
            action: key.action.into(),
        });
        kx += key.width + 3;
    }
    x + width
}

/// A carved vertical line between key groups.
fn divider(s: &mut Surface, x: u16, y: u16, look: &Look) {
    fill(s, R::new(x, y, 1, 30), look.rule, 0);
    fill(s, R::new(x + 1, y, 1, 30), look.emboss, 0);
}

/// A rounded slider groove with a filled run and a keycap thumb.
fn slider(s: &mut Surface, track: R, filled: u16, cached: u16, look: &Look) {
    let y = track.y + (track.height - 8) / 2;
    fill(s, R::new(track.x, y, track.width, 8), look.groove_edge, 4);
    fill(
        s,
        R::new(track.x + 1, y + 1, track.width - 2, 6),
        look.groove,
        3,
    );
    fill(
        s,
        R::new(track.x + 1, y + 1, track.width - 2, 1),
        mix(look.groove_edge, look.groove, 0.5),
        0,
    );
    if cached > filled {
        fill(
            s,
            R::new(track.x + 1 + filled, y + 1, cached - filled, 6),
            mix(look.accent, look.groove, 0.35),
            0,
        );
    }
    fill(
        s,
        R::new(track.x + 1, y + 1, filled.min(track.width - 2), 6),
        look.accent,
        3,
    );
}

fn thumb(s: &mut Surface, centre: u16, top: u16, look: &Look) {
    let r = R::new(centre.saturating_sub(7), top, 14, 20);
    keycap(s, r, look);
    fill(s, R::new(r.x + 5, r.y + 5, 1, 10), look.groove_edge, 0);
    fill(s, R::new(r.x + 8, r.y + 5, 1, 10), look.groove_edge, 0);
}

fn clock(seconds: f64) -> (u64, u64) {
    let seconds = seconds.max(0.) as u64;
    (seconds / 60, seconds % 60)
}

fn clock_text(seconds: f64) -> String {
    let (m, s) = clock(seconds);
    format!("{m}:{s:02}")
}

// Segments a–g of each digit, as in a seven-segment display.
const DIGITS: [[bool; 7]; 10] = [
    [true, true, true, true, true, true, false],
    [false, true, true, false, false, false, false],
    [true, true, false, true, true, false, true],
    [true, true, true, true, false, false, true],
    [false, true, true, false, false, true, true],
    [true, false, true, true, false, true, true],
    [true, false, true, true, true, true, true],
    [true, true, true, false, false, false, false],
    [true, true, true, true, true, true, true],
    [true, true, true, true, false, true, true],
];

fn segments(x: u16, y: u16, w: u16, h: u16, t: u16) -> [R; 7] {
    let half = h / 2;
    let g = y + half - t / 2;
    let upper = (y + t + 1, g.saturating_sub(y + t + 2));
    let lower_top = g + t + 1;
    let lower = (lower_top, (y + h - t).saturating_sub(lower_top + 1));
    let across = w - 2 * t - 2;
    [
        R::new(x + t + 1, y, across, t),
        R::new(x + w - t, upper.0, t, upper.1),
        R::new(x + w - t, lower.0, t, lower.1),
        R::new(x + t + 1, y + h - t, across, t),
        R::new(x, lower.0, t, lower.1),
        R::new(x, upper.0, t, upper.1),
        R::new(x + t + 1, g, across, t),
    ]
}

/// A seven-segment readout with every unlit segment faintly visible.
fn segment_clock(s: &mut Surface, x: u16, y: u16, h: u16, seconds: f64) -> u16 {
    let (minutes, secs) = clock(seconds);
    let w = h * 13 / 25;
    let t = (h / 9).max(2);
    let gap = (h / 7).max(3);
    let ghost = mix(PHOSPHOR, GLASS, 0.08);
    let text = format!("{minutes:02}");
    let mut pen = x;
    let digit = |s: &mut Surface, pen: &mut u16, value: Option<usize>| {
        let lit = value.map(|v| DIGITS[v]);
        for (i, seg) in segments(*pen, y, w, h, t).into_iter().enumerate() {
            fill(s, seg, ghost, 1);
            if lit.is_some_and(|l| l[i]) {
                fill(s, seg, PHOSPHOR, 1);
            }
        }
        *pen += w + gap;
    };
    for (i, c) in text.chars().enumerate() {
        let blank = i == 0 && minutes < 10;
        digit(
            s,
            &mut pen,
            (!blank).then(|| c.to_digit(10).unwrap_or(0) as usize),
        );
    }
    let dot = t + 1;
    fill(s, R::new(pen, y + h * 3 / 10, dot, dot), PHOSPHOR, 1);
    fill(s, R::new(pen, y + h * 7 / 10 - dot, dot, dot), PHOSPHOR, 1);
    pen += dot + gap;
    for c in format!("{secs:02}").chars() {
        digit(s, &mut pen, Some(c.to_digit(10).unwrap_or(0) as usize));
    }
    pen - gap
}

// A 5×7 dot-matrix face. Each row is five bits, the high bit on the left.
fn matrix_glyph(c: char) -> [u8; 7] {
    match c {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 2, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 17, 25, 21, 19, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 17, 10, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [31, 2, 4, 2, 1, 17, 14],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 30, 1, 1, 17, 14],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        ',' => [0, 0, 0, 0, 12, 4, 8],
        ':' => [0, 12, 12, 0, 12, 12, 0],
        ';' => [0, 12, 12, 0, 12, 4, 8],
        '!' => [4, 4, 4, 4, 4, 0, 4],
        '?' => [14, 17, 1, 2, 4, 0, 4],
        '\'' | '’' | '‘' => [4, 4, 8, 0, 0, 0, 0],
        '"' | '“' | '”' => [10, 10, 0, 0, 0, 0, 0],
        '-' | '–' | '—' => [0, 0, 0, 31, 0, 0, 0],
        '+' => [0, 4, 4, 31, 4, 4, 0],
        '/' => [1, 1, 2, 4, 8, 16, 16],
        '(' | '[' => [2, 4, 8, 8, 8, 4, 2],
        ')' | ']' => [8, 4, 2, 2, 2, 4, 8],
        '&' => [12, 18, 20, 8, 21, 18, 13],
        '#' => [10, 10, 31, 10, 31, 10, 10],
        '%' => [24, 25, 2, 4, 8, 19, 3],
        '*' => [0, 4, 21, 14, 21, 4, 0],
        '=' => [0, 0, 31, 0, 31, 0, 0],
        '…' => [0, 0, 0, 0, 0, 0, 21],
        _ => [0; 7],
    }
}

/// Fold a title into the matrix face's characters.
fn matrix_text(title: &str) -> Vec<char> {
    title
        .chars()
        .flat_map(char::to_uppercase)
        .map(|c| match c {
            'À'..='Å' => 'A',
            'Ç' => 'C',
            'È'..='Ë' => 'E',
            'Ì'..='Ï' => 'I',
            'Ñ' => 'N',
            'Ò'..='Ö' | 'Ø' => 'O',
            'Ù'..='Ü' => 'U',
            'Ý' | 'Ÿ' => 'Y',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .collect()
}

/// The title on a dot matrix, with the unlit dots showing through. Rows are
/// laid as single fills and the column gaps cut afterwards, which keeps the
/// node count to the lit runs rather than every dot. A title too long for
/// full-size dots gets smaller ones, and one too long for those scrolls,
/// `seconds` of playback carrying it along with a gap before it repeats.
fn dot_matrix(s: &mut Surface, area: R, title: &str, seconds: f64) {
    const GAP: u16 = 4;
    let chars = matrix_text(title.trim());
    let span = (chars.len() as u16).saturating_mul(6).saturating_sub(1);
    // The largest dots the title fits at; one that fits at none scrolls at
    // the finest, so as much of it as possible is on the glass at once.
    let pitch = if span * 5 <= area.width || area.height < 34 {
        5.min(area.height / 7).max(3)
    } else if span * 4 <= area.width {
        4
    } else {
        3
    };
    let columns = area.width / pitch;
    if columns < 6 {
        return;
    }
    let y = area.y + (area.height.saturating_sub(7 * pitch - 1)) / 2;
    let width = columns * pitch - 1;
    let ghost = mix(PHOSPHOR, GLASS, 0.09);
    for row in 0..7 {
        fill(
            s,
            R::new(area.x, y + row * pitch, width, pitch - 1),
            ghost,
            0,
        );
    }
    // Runs of lit dots in the text's own columns: [column, row, length].
    let mut lit: Vec<[u16; 3]> = vec![];
    for (i, c) in chars.iter().enumerate() {
        for (row, bits) in matrix_glyph(*c).iter().enumerate() {
            let mut col = 0u16;
            while col < 5 {
                if bits & (16 >> col) != 0 {
                    let start = col;
                    while col < 5 && bits & (16 >> col) != 0 {
                        col += 1;
                    }
                    lit.push([i as u16 * 6 + start, row as u16, col - start]);
                } else {
                    col += 1;
                }
            }
        }
    }
    // Place each run at its screen column, clipped to the matrix. A scrolling
    // title is drawn twice, one period apart, so it wraps around seamlessly.
    let scrolling = span > columns;
    let period = i32::from(span) + 1 + i32::from(GAP) * 6;
    let offset = if scrolling {
        // Six columns a second, after holding the start for two seconds.
        ((seconds.max(0.) - 2.).max(0.) * 6.) as i64 % i64::from(period as u16)
    } else {
        0
    } as i32;
    let copies: &[i32] = if scrolling { &[0, 1] } else { &[0] };
    for [col, row, run] in lit {
        for copy in copies {
            let from = i32::from(col) - offset + copy * period;
            let to = (from + i32::from(run)).min(i32::from(columns));
            let from = from.max(0);
            if to <= from {
                continue;
            }
            fill(
                s,
                R::new(
                    area.x + from as u16 * pitch,
                    y + row * pitch,
                    (to - from) as u16 * pitch - 1,
                    pitch - 1,
                ),
                PHOSPHOR,
                0,
            );
        }
    }
    for col in 1..columns {
        fill(
            s,
            R::new(area.x + col * pitch - 1, y, 1, 7 * pitch - 1),
            GLASS,
            0,
        );
    }
}

/// An outlined tag in the display, or a lit one for a state worth noticing.
fn tag(s: &mut Surface, x: u16, mid: u16, text: &str, filled: bool) -> u16 {
    let width = text_width(text, 10, true, 1.) + 13;
    let r = R::new(x, mid - 8, width, 16);
    if filled {
        fill(s, r, PHOSPHOR, 0);
    } else {
        s.nodes.push(starcore::native_surface::Primitive::Border {
            rect: r,
            color: hex(PHOSPHOR),
            radius: 0,
        });
    }
    letters(
        s,
        x + 7,
        mid,
        text,
        if filled { GLASS } else { PHOSPHOR },
        10,
        true,
        1.,
    );
    x + width
}

fn tags(tech: &str) -> Vec<String> {
    tech.split(" · ")
        .filter(|t| !t.is_empty())
        .map(|t| {
            if t.ends_with("kHz") {
                t.to_string()
            } else {
                t.to_uppercase()
            }
        })
        .collect()
}

/// The LED analyzer: segment columns with amber and red at the top and the
/// unlit segments faintly showing. Horizontal gaps are cut after the bars.
/// Rows are fine enough (a few dB each) that ordinary music moves them, and
/// each column shows the loudest of the bands it covers.
fn analyzer(s: &mut Surface, area: R, state: &PlayerRenderState) {
    const PITCH: u16 = 4;
    const COLUMN: u16 = 8;
    let rows = (area.height / PITCH).max(1);
    let columns = (area.width / COLUMN).clamp(1, 64);
    let top = area.y + area.height - rows * PITCH;
    let ghost = mix(PHOSPHOR, GLASS, 0.1);
    let red_from = rows - (rows / 10).max(1);
    let amber_from = red_from.saturating_sub((rows / 5).max(1));
    let zone = |row: u16| -> [u8; 3] {
        if row >= red_from {
            RED
        } else if row >= amber_from {
            AMBER
        } else {
            PHOSPHOR
        }
    };
    let sample = |values: &[f32], i: u16| {
        let n = values.len();
        if n == 0 {
            return 0.;
        }
        let a = usize::from(i) * n / usize::from(columns);
        let b = (usize::from(i + 1) * n / usize::from(columns))
            .max(a + 1)
            .min(n);
        values[a..b]
            .iter()
            .copied()
            .fold(0f32, f32::max)
            .clamp(0., 1.)
    };
    for i in 0..columns {
        let x = area.x + i * COLUMN;
        fill(s, R::new(x, top, COLUMN - 2, rows * PITCH), ghost, 0);
        if state.vis_mode == VisMode::Off {
            continue;
        }
        let level = (sample(&state.bands, i) * f32::from(rows)).round() as u16;
        // Lit rows, counted from the bottom, drawn as one fill per colour.
        let mut row = 0;
        while row < level.min(rows) {
            let color = zone(row);
            let start = row;
            while row < level.min(rows) && zone(row) == color {
                row += 1;
            }
            let y = top + (rows - row) * PITCH;
            fill(s, R::new(x, y, COLUMN - 2, (row - start) * PITCH), color, 0);
        }
        if !state.peaks.is_empty() {
            let peak = (sample(&state.peaks, i) * f32::from(rows)).round() as u16;
            if peak > level && peak > 0 {
                let y = top + (rows - peak.min(rows)) * PITCH;
                fill(s, R::new(x, y, COLUMN - 2, PITCH), PEAK, 0);
            }
        }
    }
    for row in 0..rows {
        fill(
            s,
            R::new(
                area.x,
                top + row * PITCH + PITCH - 1,
                columns * COLUMN - 2,
                1,
            ),
            GLASS,
            0,
        );
    }
}

/// The waveform as a phosphor trace over a faint centre line.
fn scope(s: &mut Surface, area: R, wave: &[f32]) {
    let mid = area.y + area.height / 2;
    fill(
        s,
        R::new(area.x, mid, area.width, 1),
        mix(PHOSPHOR, GLASS, 0.18),
        0,
    );
    let steps = (area.width / 2).clamp(1, 320);
    let step = area.width / steps;
    let span = f32::from(area.height.saturating_sub(2)) / 2.;
    let mut previous: Option<u16> = None;
    for i in 0..steps {
        let v = wave
            .get(usize::from(i) * wave.len().max(1) / usize::from(steps))
            .copied()
            .unwrap_or(0.)
            .clamp(-1., 1.);
        let y = (f32::from(mid) - v * span).round() as u16;
        let (a, b) = previous.map_or((y, y), |p| (p.min(y), p.max(y)));
        fill(
            s,
            R::new(area.x + i * step, a, step.max(2), (b - a).max(2)),
            PHOSPHOR,
            0,
        );
        previous = Some(y);
    }
}

/// Volume positions on the fader's dB scale: −∞, −30, −18, −6 and 0 dB sit at
/// its quarters, so the useful range has most of the travel.
/// The side of the host's close box, as wide as the display's gutter.
const CLOSE: u16 = 22;

/// The host's close box: between the display's bevel and the frame etched
/// round the deck, a pixel clear of the bevel and its top level with it.
fn close_slot(w: u16, display_top: u16) -> R {
    R::new(w - SIDE + 2, display_top - 1, CLOSE, CLOSE)
}

pub fn fader_position(volume: f32) -> f32 {
    if volume <= 0. {
        return 0.;
    }
    let db = 20. * volume.log10();
    if db >= -30. {
        let points = [(-30., 0.25), (-18., 0.5), (-6., 0.75), (0., 1.)];
        for pair in points.windows(2) {
            let ((d0, f0), (d1, f1)) = (pair[0], pair[1]);
            if db <= d1 {
                return f0 + (db - d0) / (d1 - d0) * (f1 - f0);
            }
        }
        1.
    } else {
        (0.25 - (-30. - db) / 30. * 0.25).max(0.)
    }
}

/// The inverse of `fader_position`: the amplitude at a point of travel.
pub fn fader_volume(position: f32) -> f32 {
    let f = position.clamp(0., 1.);
    if f < 0.01 {
        return 0.;
    }
    let db = if f < 0.25 {
        -30. - (0.25 - f) / 0.25 * 30.
    } else {
        let points = [(0.25, -30.), (0.5, -18.), (0.75, -6.), (1., 0.)];
        let mut db = 0.;
        for pair in points.windows(2) {
            let ((f0, d0), (f1, d1)) = (pair[0], pair[1]);
            if f <= f1 {
                db = d0 + (f - f0) / (f1 - f0) * (d1 - d0);
                break;
            }
        }
        db
    };
    10f32.powf(db / 20.).clamp(0., 1.)
}

fn decibels(volume: f32) -> String {
    if volume <= 0. {
        return "−∞".into();
    }
    let db = 20. * volume.log10();
    if db > -0.05 {
        "0.0".into()
    } else {
        format!("−{:.1}", -db)
    }
}

/// The deck at the host's pixel size, or None when it does not fit there.
pub fn surface(
    width: u16,
    height: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
    chrome: Chrome,
) -> Option<Surface> {
    let density = if graphics.cell_height >= 32 && width / 2 >= MIN_W && height / 2 >= MIN_H {
        2
    } else {
        1
    };
    let (w, h) = (width / density, height / density);
    if w < MIN_W || h < MIN_H || u32::from(width) * u32::from(height) > 8_000_000 {
        return None;
    }
    let s = draw(w, h, palette, state, chrome).with_bundled_ui_text();
    let mut s = if density == 1 {
        s
    } else {
        s.at_density(density).ok()?
    };
    s.width = width;
    s.height = height;
    s.validate().ok()?;
    Some(s)
}

fn draw(w: u16, h: u16, palette: &Palette, state: &PlayerRenderState, chrome: Chrome) -> Surface {
    let look = Look::new(chrome, palette);
    let mut surface = Surface::new(w, h, hex(look.face));
    let s = &mut surface;
    let side = SIDE;

    // An etched frame just inside the edge, so the deck reads as a panel on
    // a face of the same grey: a light line under and right of a dark one.
    for (offset, color) in [(3, look.emboss), (2, look.rule)] {
        s.nodes.push(starcore::native_surface::Primitive::Border {
            rect: R::new(offset, offset, w - 5, h - 5),
            color: hex(color),
            radius: look.tray_radius,
        });
    }

    // Faceplate: engraved name, its subtitle and a double rule to the edge.
    let faceplate = h >= FACEPLATE_H;
    let mid = 19;
    if faceplate {
        let end = engraved(s, 12, mid, "STAR/AMP", look.engraved, look.emboss, 15, 3.);
        let end = engraved(
            s,
            end + 13,
            mid + 1,
            "DIGITAL AUDIO PLAYER",
            look.engraved_small,
            look.emboss,
            9,
            2.,
        );
        let rule_x = end + 13;
        let rule_w = w.saturating_sub(10 + rule_x);
        for (dy, color) in [
            (0, look.rule),
            (1, look.emboss),
            (4, look.rule),
            (5, look.emboss),
        ] {
            fill(s, R::new(rule_x, mid - 2 + dy, rule_w, 1), color, 0);
        }
    }

    // Vertical plan: header, display (which takes the slack), seek, keys.
    let controls_y = h - 12 - TRAY_H;
    let seek_y = controls_y - 12 - 40;
    let top = if faceplate { 38 } else { 12 };
    let display = R::new(side, top, w - side * 2, seek_y - 10 - top);

    // The display: a sunken bevel around rounded glass.
    let d = display;
    fill(
        s,
        R::new(d.x - 1, d.y - 1, d.width + 2, d.height + 2),
        look.bevel_light,
        9,
    );
    fill(
        s,
        R::new(d.x - 1, d.y - 1, d.width + 1, d.height + 1),
        look.bevel_dark,
        9,
    );
    fill(s, d, [0, 0, 0], 8);
    fill(
        s,
        R::new(d.x + 1, d.y + 1, d.width - 2, d.height - 2),
        GLASS,
        7,
    );
    fill(s, R::new(d.x + 8, d.y + 1, d.width - 16, 1), GLASS_LINE, 0);
    // The host's close box goes in the gutter right of the display, level
    // with its top: a slot the size of a window manager's title bar button.
    // AMP paints nothing there and does nothing with a click on it.
    s.hits.push(HitRegion {
        rect: close_slot(w, top),
        action: "close".into(),
    });
    let faint = mix(PHOSPHOR, GLASS, 0.2);
    let rule = mix(PHOSPHOR, GLASS, 0.22);
    // A short display pulls its label rows out toward the glass's edges, to
    // leave the title the room for a size of dot that reads.
    let margin = if d.height < 100 { 11 } else { 16 };
    let small_top = d.y + margin;
    let small_bottom = d.y + d.height - margin;

    // Clock section.
    let lx = d.x + 16;
    let end = letters(s, lx, small_top, "ELAPSED", PHOSPHOR, 9, true, 1.5);
    letters(s, end + 10, small_top, "REMAIN", faint, 9, true, 1.5);
    let clock_h = d.height.saturating_sub(58).clamp(24, 54);
    let clock_y = d.y + (d.height - clock_h) / 2;
    let clock_end = segment_clock(s, lx + 2, clock_y, clock_h, state.position);
    let mut x = lx;
    let modes = [
        ("PLAY", state.state == PlayState::Playing),
        ("PAUSE", state.state == PlayState::Paused),
        ("STOP", state.state == PlayState::Stopped),
    ];
    for (i, (name, on)) in modes.into_iter().enumerate() {
        let color = if on && !state.loading {
            PHOSPHOR
        } else {
            faint
        };
        if i == 0 {
            for row in 0..7u16 {
                let width = 4 - row.abs_diff(3);
                fill(s, R::new(x, small_bottom - 3 + row, width, 1), color, 0);
            }
            x += 7;
        }
        x = letters(s, x, small_bottom, name, color, 9, true, 1.5) + 12;
    }
    // The clock section is as wide as its digits and labels need, so the
    // title keeps the rest.
    let clock_w = (clock_end + 18 - d.x).max(166);
    fill(
        s,
        R::new(d.x + clock_w, d.y + 10, 1, d.height - 20),
        rule,
        0,
    );

    // Analyzer section, with its dB scale on the left and Hz under it.
    let analyzer_w = ((d.width - clock_w) / 3).clamp(170, 420);
    let ax = d.x + d.width - analyzer_w;
    fill(s, R::new(ax, d.y + 10, 1, d.height - 20), rule, 0);
    let bands = R::new(ax + 42, d.y + 12, analyzer_w - 42 - 16, d.height - 12 - 26);
    let scale = mix(PHOSPHOR, GLASS, 0.75);
    let label_x = ax + 14;
    // Short analyzers mark every other level.
    let every = if bands.height < 64 { 2 } else { 1 };
    // Quarters of the spectrum's 24 dB window, below wherever it is riding.
    for (i, label) in ["0", "−6", "−12", "−18"].iter().enumerate().step_by(every) {
        let y = bands.y + 3 + i as u16 * (bands.height - 6) / 4;
        s.text_right(R::new(label_x, y - 6, 22, 12), *label, &hex(scale), 9, true);
    }
    s.text_right(
        R::new(label_x, bands.y + bands.height - 9, 22, 12),
        "dB",
        &hex(scale),
        9,
        true,
    );
    let hz = ["60", "150", "400", "1k", "2.5k", "6k", "16k"];
    // Narrow analyzers label every other band.
    let every = if bands.width < 300 { 2 } else { 1 };
    for (i, label) in hz.iter().enumerate().step_by(every) {
        let cx = bands.x + 4 + i as u16 * (bands.width - 8) / (hz.len() as u16 - 1);
        s.text_centered(
            R::new(cx - 16, d.y + d.height - 22, 32, 12),
            *label,
            &hex(scale),
            9,
            true,
        );
    }
    if state.loading {
        letters(
            s,
            bands.x,
            bands.y + bands.height / 2,
            "LOADING TRACK…",
            PHOSPHOR,
            11,
            true,
            1.5,
        );
    } else if state.vis_mode.needs_waveform() {
        scope(s, bands, &state.wave);
    } else {
        analyzer(s, bands, state);
    }
    s.hits.push(HitRegion {
        rect: bands,
        action: "visualizer".into(),
    });

    // Now playing: labels, the matrix title, the artist line and the tags.
    let nx = d.x + clock_w + 17;
    let nw = ax.saturating_sub(16 + nx);
    letters(s, nx, small_top, "NOW PLAYING", PHOSPHOR, 9, true, 1.5);
    if state.duration > 0. {
        let remain = (state.duration - state.position).max(0.);
        let text = format!(
            "TOTAL {}    REMAIN −{}",
            clock_text(state.duration),
            clock_text(remain)
        );
        let width = text_width(&text, 9, true, 1.5);
        letters(
            s,
            (nx + nw).saturating_sub(width),
            small_top,
            &text,
            PHOSPHOR,
            9,
            true,
            1.5,
        );
    }
    let roomy = d.height >= 124;
    let tags_mid = small_bottom - 2;
    // Title and artist sit in the middle of the room between the labels and
    // the tags, so a tall display does not leave them stranded at the top,
    // and clear of both, so a short one does not butt the matrix up against
    // them: the dots get smaller instead. The labels' capitals end about
    // ten pixels below their top and a tag starts eight above its middle.
    let (lo, hi) = (small_top + 15, tags_mid.saturating_sub(13));
    let room = hi.saturating_sub(lo);
    let matrix_h = room.min(35);
    let block = if roomy && !state.subtitle.is_empty() {
        matrix_h + 22
    } else {
        matrix_h
    };
    let title_y = lo + room.saturating_sub(block) / 2;
    dot_matrix(
        s,
        R::new(nx, title_y, nw, matrix_h),
        &state.title,
        state.position,
    );
    if roomy && !state.subtitle.is_empty() {
        let line = R::new(nx, title_y + matrix_h + 4, nw, 18);
        s.text(
            line,
            state.subtitle.replace(" · ", " — "),
            &hex(PHOSPHOR),
            12,
            false,
        );
    }
    let mut tx = nx;
    let cache = state.duration > 0. && state.buffered > 0. && nw >= 380;
    let tags_end = if cache { nx + nw - 130 } else { nx + nw };
    let mut list = tags(&state.tech);
    if state.bit_perfect {
        list.push("BIT PERFECT".into());
    }
    let count = list.len();
    for (i, text) in list.into_iter().enumerate() {
        let width = text_width(&text, 10, true, 1.) + 13;
        if tx + width > tags_end {
            break;
        }
        tx = tag(s, tx, tags_mid, &text, state.bit_perfect && i + 1 == count) + 5;
    }
    if cache {
        let share = (state.buffered / state.duration).clamp(0., 1.);
        let percent = format!("{}%", (share * 100.).round() as u16);
        let pw = text_width(&percent, 9, true, 0.5);
        let px = nx + nw - pw;
        letters(s, px, tags_mid, &percent, PHOSPHOR, 9, true, 0.5);
        let bar = R::new(px - 8 - 60, tags_mid - 3, 60, 6);
        s.nodes.push(starcore::native_surface::Primitive::Border {
            rect: bar,
            color: hex(PHOSPHOR),
            radius: 0,
        });
        fill(
            s,
            R::new(
                bar.x + 2,
                bar.y + 2,
                (f64::from(bar.width - 4) * share).round() as u16,
                2,
            ),
            PHOSPHOR,
            0,
        );
        let cw = text_width("CACHE", 9, true, 1.5);
        letters(s, bar.x - 9 - cw, tags_mid, "CACHE", PHOSPHOR, 9, true, 1.5);
    }

    // Seek: times either side of a slider with a minute scale under it.
    let row_mid = seek_y + 10;
    let elapsed = clock_text(state.position);
    letters(s, side, row_mid, &elapsed, look.ink, 13, true, 0.);
    let total = clock_text(state.duration);
    let tw = text_width(&total, 13, true, 0.);
    letters(s, w - side - tw, row_mid, &total, look.ink, 13, true, 0.);
    let track = R::new(side + 47, seek_y, w - side * 2 - 94, 20);
    let fraction = if state.duration > 0. {
        (state.position / state.duration).clamp(0., 1.)
    } else {
        0.
    };
    let travel = track.width - 2;
    let played = (f64::from(travel) * fraction).round() as u16;
    let cached = if state.duration > 0. && state.buffered > state.position {
        (f64::from(travel) * (state.buffered / state.duration).clamp(0., 1.)).round() as u16
    } else {
        0
    };
    slider(s, track, played, cached, &look);
    if state.duration > 0. {
        let per_minute = f64::from(track.width) / (state.duration / 60.);
        let step = [1u16, 2, 5, 10, 15, 30, 60]
            .into_iter()
            .find(|m| per_minute * f64::from(*m) >= 64.)
            .unwrap_or(120);
        let minor = if per_minute * f64::from(step) / 4. >= 10. {
            4
        } else {
            1
        };
        let tick = mix(look.ink, look.face, 0.6);
        let ticks = ((state.duration / 60.) * f64::from(minor) / f64::from(step)) as u32;
        for n in 0..=ticks.min(400) {
            let minutes = f64::from(n) * f64::from(step) / f64::from(minor);
            let x = track.x + (f64::from(track.width) * minutes * 60. / state.duration) as u16;
            if x >= track.x + track.width {
                break;
            }
            let major = n % minor == 0;
            fill(
                s,
                R::new(x, seek_y + 22, 1, if major { 6 } else { 3 }),
                tick,
                0,
            );
            if major && n > 0 && x + 20 < track.x + track.width {
                let label = format!("{}:00", minutes as u64);
                s.text_centered(
                    R::new(x - 20, seek_y + 28, 40, 12),
                    label,
                    &hex(look.dim),
                    9,
                    false,
                );
            }
        }
    }
    thumb(s, track.x + 1 + played, seek_y, &look);
    s.hits.push(HitRegion {
        rect: track,
        action: "seek".into(),
    });

    // Keys. Transport and play modes on the left; visualizer, mute, the
    // fader and its readout on the right. Narrow decks shed middle groups.
    let playing = !state.loading && state.state == PlayState::Playing;
    let transport = [
        Key {
            action: "previous",
            width: 46,
            glyph: "previous",
            label: "",
            lit: false,
        },
        Key {
            action: "play",
            width: 90,
            glyph: "play",
            label: "",
            lit: playing,
        },
        Key {
            action: "stop",
            width: 46,
            glyph: "stop",
            label: "",
            lit: false,
        },
        Key {
            action: "next",
            width: 46,
            glyph: "next",
            label: "",
            lit: false,
        },
    ];
    let toggles = [
        Key {
            action: "shuffle",
            width: 100,
            glyph: "shuffle",
            label: "Shuffle",
            lit: state.shuffled,
        },
        Key {
            action: "repeat",
            width: 116,
            glyph: "repeat",
            label: match state.repeat {
                RepeatMode::Off => "Repeat off",
                RepeatMode::One => "Repeat one",
                RepeatMode::All => "Repeat all",
            },
            lit: state.repeat != RepeatMode::Off,
        },
    ];
    let scoping = state.vis_mode.needs_waveform();
    let visuals = [
        Key {
            action: "vis_spectrum",
            width: 114,
            glyph: "spectrum",
            label: "Spectrum",
            lit: !scoping && state.vis_mode != VisMode::Off,
        },
        Key {
            action: "vis_scope",
            width: 98,
            glyph: "scope",
            label: "Scope",
            lit: scoping,
        },
    ];
    let transport_w = tray_width(transport.iter().map(|k| k.width));
    let toggles_w = tray_width(toggles.iter().map(|k| k.width));
    let visuals_w = tray_width(visuals.iter().map(|k| k.width));
    let readout_w = 82;
    let fader_w = 190;
    let mute_w = tray_width([46]);
    let volume_w = mute_w + 8 + fader_w + 8 + readout_w;
    let groove = 34;
    let room = w - side * 2;
    let show_toggles = transport_w + groove + toggles_w + 24 + volume_w <= room;
    let show_visuals = show_toggles
        && transport_w + groove + toggles_w + 24 + visuals_w + groove + volume_w <= room;
    let ky = controls_y;
    let mut x = keys(s, side, ky, &transport, &look);
    if show_toggles {
        divider(s, x + 16, ky + 8, &look);
        keys(s, x + groove, ky, &toggles, &look);
    }
    x = w - side - volume_w;
    if show_visuals {
        keys(s, x - groove - visuals_w, ky, &visuals, &look);
        divider(s, x - 18, ky + 8, &look);
    }
    let muted = state.volume <= 0.;
    keys(
        s,
        x,
        ky,
        &[Key {
            action: "mute",
            width: 46,
            glyph: "mute",
            label: "",
            lit: muted,
        }],
        &look,
    );

    // The fader: dB marks above, travel between thumb centres, ticks below.
    let fx = x + mute_w + 8 + 7;
    let fader = R::new(fx, ky + 13, 176, 20);
    let ends = (fader.x + 7, fader.width - 14);
    let at = |f: f32| ends.0 + (f32::from(ends.1) * f).round() as u16;
    // Each mark is centred over its tick, in the face's darker ink.
    for (i, label) in ["−∞", "−30", "−18", "−6", "0"].iter().enumerate() {
        let cx = at(i as f32 / 4.);
        s.text_centered(
            R::new(cx.saturating_sub(16), ky.saturating_sub(1), 32, 13),
            *label,
            &hex(look.dim),
            10,
            true,
        );
    }
    let position = fader_position(state.volume);
    let filled = ((f32::from(fader.width - 2)) * position).round() as u16;
    slider(s, fader, filled, 0, &look);
    // Long ticks under the marks, short ones between them.
    let tick = mix(look.ink, look.face, 0.45);
    for i in 0..=8u16 {
        let major = i % 2 == 0;
        fill(
            s,
            R::new(at(f32::from(i) / 8.), ky + 36, 1, if major { 6 } else { 3 }),
            tick,
            0,
        );
    }
    thumb(s, at(position), fader.y, &look);
    s.hits.push(HitRegion {
        rect: R::new(ends.0, ky, ends.1, TRAY_H),
        action: "fader".into(),
    });

    // The readout: the level in dB on a small piece of the display glass.
    let rx = w - side - readout_w;
    tray(s, R::new(rx, ky, readout_w, TRAY_H), &look);
    let glass = R::new(rx + 4, ky + 4, readout_w - 8, KEY_H);
    fill(s, glass, [0, 0, 0], 3);
    fill(
        s,
        R::new(glass.x + 1, glass.y + 1, glass.width - 2, glass.height - 2),
        GLASS,
        2,
    );
    fill(
        s,
        R::new(glass.x + 3, glass.y + 1, glass.width - 6, 1),
        GLASS_LINE,
        0,
    );
    let value = decibels(state.volume);
    let vw = text_width(&value, 16, true, 0.);
    let uw = text_width("dB", 9, true, 0.);
    let vx = glass.x + glass.width.saturating_sub(vw + 3 + uw) / 2;
    let base = glass.y + glass.height / 2 + 1;
    letters(s, vx, base, &value, PHOSPHOR, 16, true, 0.);
    letters(s, vx + vw + 3, base + 2, "dB", PHOSPHOR, 9, true, 0.);

    s.hits.retain(|hit| state.control_enabled(&hit.action));
    surface
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_wears_amps_own_theme_for_it() {
        for chrome in Chrome::ALL {
            let theme = crate::theme::builtin::load(chrome.theme()).unwrap();
            assert_eq!(
                super::palette(*chrome),
                Palette::for_chrome(&theme),
                "{}",
                chrome.id()
            );
        }
        assert_ne!(
            super::palette(Chrome::Warp).bg,
            super::palette(Chrome::Nextstep).bg
        );
    }
    use crate::embed::render::PlayerRenderState;
    use crate::ui::panels::player::SeekStyle;

    fn palette(bg: [u8; 3], accent: [u8; 3]) -> Palette {
        Palette {
            bg,
            inset_bg: Some([255, 255, 255]),
            fg: [0, 0, 0],
            muted: [48, 48, 48],
            accent,
            selected: accent,
            border: [128, 128, 128],
            error: [170, 0, 0],
        }
    }

    pub(super) fn state() -> PlayerRenderState {
        PlayerRenderState {
            has_items: true,
            title: "Power of My King".into(),
            subtitle: "Artist · Album".into(),
            tech: "MP3 · 44.1 kHz · float · stereo".into(),
            state: PlayState::Playing,
            loading: false,
            position: 43.,
            buffered: 43. + 42.,
            remote_audio: false,
            duration: 238.,
            volume: 0.62,
            repeat: RepeatMode::All,
            shuffled: false,
            bit_perfect: true,
            focused: false,
            bands: (0..64)
                .map(|i| (0.85 - i as f32 / 90.) * (0.8 + 0.2 * ((i * 7) % 5) as f32 / 4.))
                .collect(),
            peaks: (0..64).map(|i| 0.95 - i as f32 / 85.).collect(),
            underruns: 0,
            wave: (0..256).map(|i| (i as f32 / 12.).sin() * 0.6).collect(),
            spectrum: None,
            led_ramp: None,
            vis_mode: VisMode::Peaks,
            seek_style: SeekStyle::default(),
            bars: Default::default(),
            seek_phase: 0.,
        }
    }

    fn graphics() -> GraphicsConfig {
        GraphicsConfig {
            cell_width: 10,
            cell_height: 22,
        }
    }

    #[test]
    fn chrome_names_are_the_hosts() {
        assert_eq!(Chrome::parse("warp"), Some(Chrome::Warp));
        assert_eq!(Chrome::parse("nextstep"), Some(Chrome::Nextstep));
        assert_eq!(Chrome::parse("os2-warp"), Some(Chrome::Warp));
        assert_eq!(Chrome::parse("amiga"), None);
    }

    #[test]
    fn fader_scale_round_trips() {
        for volume in [0.01f32, 0.03, 0.1, 0.25, 0.5, 0.62, 0.9, 1.] {
            let back = fader_volume(fader_position(volume));
            assert!((back - volume).abs() < 0.002, "{volume} -> {back}");
        }
        assert_eq!(fader_position(0.), 0.);
        assert_eq!(fader_volume(0.), 0.);
        assert!((fader_position(1.) - 1.).abs() < 1e-6);
        assert!((fader_position(10f32.powf(-18. / 20.)) - 0.5).abs() < 1e-4);
        assert_eq!(decibels(0.), "−∞");
        assert_eq!(decibels(1.), "0.0");
    }

    #[test]
    fn deck_is_valid_and_offers_every_control() {
        for chrome in [Chrome::Warp, Chrome::Nextstep] {
            for (w, h) in [
                (1325, 296),
                (1900, 420),
                (900, 250),
                (2650, 592),
                (760, 274),
                (680, 216),
            ] {
                let g = if w > 2000 {
                    GraphicsConfig {
                        cell_width: 20,
                        cell_height: 44,
                    }
                } else {
                    graphics()
                };
                let s = surface(w, h, g, &palette([0xcc; 3], [0, 0, 0x80]), &state(), chrome)
                    .expect("deck fits");
                s.validate().unwrap();
                assert_eq!((s.width, s.height), (w, h));
                let actions: Vec<_> = s.hits.iter().map(|h| h.action.as_str()).collect();
                for action in ["previous", "play", "stop", "next", "seek", "fader", "mute"] {
                    assert!(actions.contains(&action), "{action} missing at {w}x{h}");
                }
                if w >= 1325 {
                    for action in ["shuffle", "repeat", "vis_spectrum", "vis_scope"] {
                        assert!(actions.contains(&action), "{action} missing at {w}x{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_host_close_sits_in_the_gutter_right_of_the_display() {
        let p = palette([0xcc; 3], [0, 0, 0x80]);
        for (w, h, top) in [(760, 274, 38), (760, 230, 12)] {
            let s = surface(w, h, graphics(), &p, &state(), Chrome::Warp).unwrap();
            let close: Vec<_> = s.hits.iter().filter(|h| h.action == "close").collect();
            assert_eq!(close.len(), 1);
            let r = close[0].rect;
            assert_eq!((r.width, r.height), (CLOSE, CLOSE));
            assert_eq!(r.y, top - 1, "level with the display's bevel");
            // Clear of the bevel (its last column is w - SIDE) and inside
            // the etched frame (its inner line is w - 4).
            assert!(r.x > w - SIDE && r.x + r.width <= w - 4);
            assert!(s.hits.iter().filter(|h| h.action != "close").all(|h| {
                h.rect.x >= r.x + r.width
                    || h.rect.x + h.rect.width <= r.x
                    || h.rect.y >= r.y + r.height
                    || h.rect.y + h.rect.height <= r.y
            }));
            assert_eq!(
                crate::embed::native::hit_test(&s, r.x + 4, r.y + 4, 1.),
                None
            );
        }
    }

    #[test]
    fn small_hosts_get_the_ordinary_player() {
        let p = palette([0xcc; 3], [0, 0, 0x80]);
        assert!(surface(600, 296, graphics(), &p, &state(), Chrome::Warp).is_none());
        assert!(surface(1325, 200, graphics(), &p, &state(), Chrome::Warp).is_none());
    }

    #[test]
    fn long_titles_scroll_through_the_matrix_and_short_ones_hold_still() {
        let p = palette([0xcc; 3], [0, 0, 0x80]);
        let at = |title: &str, position: f64| {
            let mut st = state();
            st.title = title.into();
            st.position = position;
            st.bands.clear();
            st.peaks.clear();
            let mut s = surface(760, 274, graphics(), &p, &st, Chrome::Warp).unwrap();
            s.validate().unwrap();
            // Only the matrix dots: square phosphor fills (the clock's are rounded).
            s.nodes.retain(|n| {
                matches!(n, starcore::native_surface::Primitive::Fill { color, radius: 0, .. }
                    if *color == hex(PHOSPHOR))
            });
            s.nodes
        };
        let long = "An Extremely Long Title That Will Never Fit The Matrix Display";
        assert_eq!(at(long, 0.5), at(long, 1.5), "holds before scrolling");
        assert_ne!(at(long, 3.), at(long, 4.), "then scrolls");
        assert_eq!(at("Short", 3.), at("Short", 40.));
    }

    #[test]
    fn idle_deck_draws_without_a_track() {
        let mut idle = state();
        idle.has_items = false;
        idle.state = PlayState::Stopped;
        idle.duration = 0.;
        idle.position = 0.;
        idle.buffered = 0.;
        idle.tech.clear();
        idle.bit_perfect = false;
        idle.volume = 0.;
        let p = palette([0xaa; 3], [0, 0, 0]);
        let s = surface(1325, 296, graphics(), &p, &idle, Chrome::Nextstep).unwrap();
        assert!(!s.hits.iter().any(|h| h.action == "seek"));
    }

    /// Writes PNG previews when STARAMP_DECK_PREVIEW names a directory.
    #[test]
    fn preview() {
        let Some(dir) = std::env::var_os("STARAMP_DECK_PREVIEW") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        for (name, chrome, p) in [
            ("warp", Chrome::Warp, palette([0xcc; 3], [0, 0, 0x80])),
            ("nextstep", Chrome::Nextstep, palette([0xaa; 3], [0, 0, 0])),
        ] {
            for (suffix, w, h, mode) in [
                ("", 1325, 296, VisMode::Peaks),
                ("-scope", 1100, 270, VisMode::Scope),
                ("-small", 760, 274, VisMode::Peaks),
                ("-short", 760, 220, VisMode::Peaks),
                ("-tight", 1320, 220, VisMode::Peaks),
                ("-long", 760, 274, VisMode::Peaks),
                ("-wide", 1700, 380, VisMode::Peaks),
            ] {
                let mut st = state();
                st.vis_mode = mode;
                if suffix == "-long" {
                    st.title = "Sometimes In Time (Somewhere In Time 2025 Remaster)".into();
                    st.position = 2.;
                }
                let s = surface(w, h, graphics(), &p, &st, chrome).unwrap();
                let base = starcore::image::RgbaImage::from_pixel(
                    u32::from(w),
                    u32::from(h),
                    starcore::image::Rgba([p.bg[0], p.bg[1], p.bg[2], 255]),
                );
                let image = starcore::terminal_graphics::renderer::SurfaceOverlayRenderer::new(
                    "Liberation Sans",
                )
                .render(&base, &s)
                .unwrap();
                image
                    .save(dir.join(format!("deck-{name}{suffix}.png")))
                    .unwrap();
            }
        }
    }
}

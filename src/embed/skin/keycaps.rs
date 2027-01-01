//! Native transport. All dimensions are logical pixels before density scaling.
use super::{PixelRect, Primitive, Surface};
use std::sync::OnceLock;

pub(crate) fn action(name: &str) -> bool {
    super::transport_button(name) || matches!(name, "shuffle" | "repeat" | "crossfade")
}

pub(super) fn ink(kind: &str, active: bool) -> &'static str {
    match kind {
        "button-disabled" => "#81868d",
        _ if active => "#19161b",
        _ => "#f0f2f4",
    }
}

pub(super) fn paint(s: &mut Surface, r: PixelRect, kind: &str, active: bool) {
    let down = kind == "button-pressed";
    let lit = active && kind != "button-disabled";
    let (top, face, edge) = if lit {
        ("#ffdaed", "#ff95d6", "#a45689")
    } else {
        ("#414750", "#262a30", "#191c1f")
    };
    // Light the face only. Keep the bevel, shadow and glyph contrast stable.
    let face = match (kind, lit) {
        ("button-hover", true) => "#ffa3dc",
        ("button-hover", false) => "#30353c",
        _ => face,
    };
    let lip = if down { 1 } else { 3 };
    let mut rect = r;
    if r.width != r.height {
        rect.width = r.width.min(if r.width <= 68 { 44 } else { 66 });
        rect.x += (r.width - rect.width) / 2;
        rect.height = 26;
        rect.y += 1;
    }
    s.fill(rect, "#111315", 2);
    rect.height -= 2;
    if down {
        rect.y += 2;
        rect.height -= 2;
    }
    s.fill(rect, edge, 2);
    rect.height -= lip;
    s.fill(rect, top, 2);
    rect.y += 1;
    rect.height -= 1;
    s.fill(rect, face, 2);
    if kind == "button-focus" {
        s.nodes.push(Primitive::Border {
            rect,
            color: "#99e3ff".into(),
            radius: 2,
        });
    }
}

// Console 5×7. One byte per scanline, high pixel first.
const LABELS: [&str; 5] = ["SHUFFLE", "REP OFF", "REP ONE", "REP ALL", "FADE"];
fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'S' => [15, 24, 24, 14, 3, 3, 30],
        b'H' => [27, 27, 27, 31, 27, 27, 27],
        b'U' => [27, 27, 27, 27, 27, 27, 14],
        b'F' => [31, 24, 24, 30, 24, 24, 24],
        b'L' => [24, 24, 24, 24, 24, 24, 31],
        b'E' => [31, 24, 24, 30, 24, 24, 31],
        b'R' => [30, 27, 27, 30, 28, 26, 27],
        b'P' => [30, 27, 27, 30, 24, 24, 24],
        b'O' => [14, 27, 27, 27, 27, 27, 14],
        b'A' => [14, 27, 27, 31, 27, 27, 27],
        b'N' => [17, 25, 29, 21, 23, 19, 17],
        b'D' => [28, 26, 27, 27, 27, 26, 28],
        _ => [0; 7],
    }
}

fn atlas(scale: u32) -> (String, String) {
    let mut image = starcore::image::RgbaImage::new(41 * scale, 35 * scale);
    for (line, text) in LABELS.iter().enumerate() {
        let mut left = 0;
        for c in text.bytes() {
            for (y, row) in glyph(c).into_iter().enumerate() {
                for x in 0..5 {
                    if row & (16 >> x) != 0 {
                        for u in 0..scale {
                            for v in 0..scale {
                                image.put_pixel(
                                    (left + x) * scale + u,
                                    (line as u32 * 7 + y as u32) * scale + v,
                                    starcore::image::Rgba([255; 4]),
                                );
                            }
                        }
                    }
                }
            }
            left += if c == b' ' { 4 } else { 6 };
        }
    }
    starcore::terminal_graphics::assets::encode_skin(&image).expect("valid Console atlas")
}

pub(super) fn label(s: &mut Surface, r: PixelRect, text: &str, ink: &str, density: u16) -> bool {
    static ATLAS: OnceLock<[(String, String); 2]> = OnceLock::new();
    let Some(i) = LABELS.iter().position(|&t| t == text) else {
        return false;
    };
    let w = [41, 39, 39, 39, 23][i];
    let (id, png) = &ATLAS.get_or_init(|| [atlas(1), atlas(2)])[usize::from(density - 1)];
    s.assets
        .entry(id.clone())
        .or_insert_with(|| Some(png.clone()));
    s.nodes.push(Primitive::Sprite {
        rect: PixelRect::new(r.x + (r.width - w) / 2, r.y + (r.height - 7) / 2 - 1, w, 7),
        asset: id.clone(),
        source: PixelRect::new(0, i as u16 * 7 * density, w * density, 7 * density),
        insets: None,
        tint: Some(ink.into()),
    });
    true
}

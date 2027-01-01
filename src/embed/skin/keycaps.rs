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

pub(super) fn paint(s: &mut Surface, r: PixelRect, kind: &str, active: bool, density: u16) {
    let down = kind == "button-pressed";
    let lit = active && kind != "button-disabled";
    let (top, face, edge) = if lit {
        ("#ffdaed", "#ff95d6", "#a45689")
    } else {
        ("#414750", "#262a30", "#191c1f")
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
    if kind == "button-hover" {
        satin(s, rect, lit, density);
    }
    if kind == "button-focus" {
        s.nodes.push(Primitive::Border {
            rect,
            color: "#99e3ff".into(),
            radius: 2,
        });
    }
}

// A diagonal reflection confined to the key face. On selected keys the
// rose shadow keeps the highlight visible against the resting pink.
fn satin(s: &mut Surface, rect: PixelRect, lit: bool, density: u16) {
    // CORE tiles nine-slices. Rasterize one exact sprite per physical key
    // size so a reflection never repeats or gets cut off at either density.
    type Cache = std::collections::HashMap<(u16, u16, bool), (String, String)>;
    static FINISH: std::sync::LazyLock<std::sync::Mutex<Cache>> =
        std::sync::LazyLock::new(Default::default);
    let (w, h) = (rect.width * density, rect.height * density);
    let mut cache = FINISH.lock().unwrap();
    let (id, png) = cache.entry((w, h, lit)).or_insert_with(|| {
        let (width, height) = (u32::from(w), u32::from(h));
        let (light, dark) = if lit {
            ([255., 215., 235.], [221., 99., 166.])
        } else {
            ([69., 75., 84.], [38., 42., 48.])
        };
        let image = starcore::image::RgbaImage::from_fn(width, height, |x, y| {
            let t = (0.30 * x as f32 / (width - 1) as f32 + 0.70 * y as f32 / (height - 1) as f32)
                / 0.84;
            let t = t.min(1.);
            let channel = |i: usize| (light[i] + (dark[i] - light[i]) * t).round() as u8;
            let radius = 2. * f32::from(density);
            let dx = (radius - x.min(width - 1 - x) as f32 - 0.5).max(0.);
            let dy = (radius - y.min(height - 1 - y) as f32 - 0.5).max(0.);
            let alpha = (255. * (radius + 0.5 - dx.hypot(dy)).clamp(0., 1.)) as u8;
            starcore::image::Rgba([channel(0), channel(1), channel(2), alpha])
        });
        starcore::terminal_graphics::assets::encode_skin(&image).expect("valid satin texture")
    });
    s.assets
        .entry(id.clone())
        .or_insert_with(|| Some(png.clone()));
    s.nodes.push(Primitive::Sprite {
        rect,
        asset: id.clone(),
        source: PixelRect::new(0, 0, w, h),
        insets: None,
        tint: None,
    });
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

#[test]
fn satin_is_visible_on_pink_and_stays_inside_the_face() {
    use starcore::image::RgbaImage;
    use starcore::terminal_graphics::renderer::SurfaceOverlayRenderer;
    let mut painter = SurfaceOverlayRenderer::new("monospace");
    for density in [1, 2] {
        for active in [false, true] {
            for width in [29, 74] {
                let mut render = |kind| {
                    let mut surface = Surface::new(80, 36, "#1e2124".into());
                    paint(
                        &mut surface,
                        PixelRect::new(2, 2, width, 29),
                        kind,
                        active,
                        density,
                    );
                    let surface = surface.at_density(density).unwrap();
                    surface.validate().unwrap();
                    let image = RgbaImage::new(surface.width.into(), surface.height.into());
                    painter.render(&image, &surface).unwrap()
                };
                let rest = render("button-normal");
                let hover = render("button-hover");
                let d = u32::from(density);
                let x = (2 + u32::from(width) / 2) * d;
                let rise =
                    |y| i16::from(hover.get_pixel(x, y)[1]) - i16::from(rest.get_pixel(x, y)[1]);
                assert!(rise(6 * d) >= 10);
                if active {
                    assert!(rise(21 * d) < -15);
                }
                for (px, py, color) in rest.enumerate_pixels() {
                    if px < 2 * d || px >= (2 + u32::from(width)) * d || py >= 26 * d {
                        assert_eq!(color, hover.get_pixel(px, py));
                    }
                }
            }
        }
    }
}

//! STAR/AMP's native player. Hosts only compose this surface and relay input.
use super::{
    render::{HitTarget, PlayerRenderState},
    GraphicsConfig, Palette,
};
use crate::audio::player::PlayState;
use crate::ui::panels::player::SeekStyle;
use crate::vis::mode::VisMode;
use starcore::native_surface::{HitRegion, Metrics, PixelRect as R, Primitive, Surface};

pub(super) const CACHE_BASE: &str = "#3e424e";
pub(super) const CACHE_DOT: &str = "#6b717e";

#[derive(Clone, Copy)]
pub(super) enum SeekTexture {
    FineDots,
    Checker,
}

/// Compatibility surfaces keep the texture bounded without requiring sprites.
fn cached_bar(s: &mut Surface, rect: R, texture: SeekTexture) {
    s.fill(rect, CACHE_BASE, 0);
    let (mut pitch, budget) = match texture {
        SeekTexture::FineDots => (3u16, 1024),
        SeekTexture::Checker => (1u16, 2048),
    };
    while u32::from(rect.width.div_ceil(pitch)) * u32::from(rect.height.div_ceil(pitch)) > budget {
        pitch += 1;
    }
    for y in (0..rect.height).step_by(usize::from(pitch)) {
        for x in (0..rect.width).step_by(usize::from(pitch)) {
            let side = match texture {
                SeekTexture::FineDots => 1,
                SeekTexture::Checker => {
                    if !(x / pitch + y / pitch).is_multiple_of(2) {
                        continue;
                    }
                    pitch
                }
            };
            s.fill(
                R::new(
                    rect.x + x,
                    rect.y + y,
                    side.min(rect.width - x),
                    side.min(rect.height - y),
                ),
                CACHE_DOT,
                0,
            );
        }
    }
}

fn seek_texture(state: &PlayerRenderState, track: R, buffered: u16) -> (R, SeekTexture) {
    if state.remote_audio {
        (
            R::new(track.x, track.y, buffered, track.height),
            SeekTexture::FineDots,
        )
    } else {
        (track, SeekTexture::Checker)
    }
}

fn seek_track_color(palette: &Palette) -> String {
    hex(std::array::from_fn(|i| {
        ((u16::from(palette.bg[i]) * 3 + u16::from(palette.border[i])) / 4) as u8
    }))
}

fn buffered_width(state: &PlayerRenderState, width: u16) -> u16 {
    if state.duration <= 0. || !state.buffered.is_finite() {
        return 0;
    }
    if state.buffered <= state.position {
        return ((state.position / state.duration).clamp(0., 1.) * f64::from(width)) as u16;
    }
    ((state.buffered.max(state.position) / state.duration).clamp(0., 1.) * f64::from(width)).ceil()
        as u16
}

fn duration_label(state: &PlayerRenderState, width: u16) -> String {
    let time = clock(state.duration);
    if width < 720 || state.duration <= 0. || state.buffered <= state.position + 0.1 {
        return time;
    }
    if state.buffered >= state.duration - 0.05 {
        format!("{time} · cached")
    } else {
        let percent = (state.buffered / state.duration * 100.).clamp(0., 99.) as u16;
        format!("{time} · {percent}% cached")
    }
}

pub(crate) fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}
/// Common title strip for every rack module, including the embedded player.
pub(crate) fn panel_header(
    surface: &mut Surface,
    width: u16,
    colors: &starcore::native_surface::classic::Colors,
) {
    if width < 14 || surface.height < 38 {
        return starcore::native_surface::style::panel_header(surface, width, colors);
    }
    // Keep the 38px folded footprint and the original title centre at y=19.
    let strip = R::new(7, 4, width - 14, 30);
    surface.fill(strip, &colors.title, 2);
    starcore::native_surface::style::heading_depth(surface, strip, &colors.title, &colors.ink);
}
/// A restrained raised edge, independent of the heading's text metrics.
pub(crate) fn heading_depth(surface: &mut Surface, rect: R, background: &str, ink: &str) {
    starcore::native_surface::style::heading_depth(surface, rect, background, ink);
}

/// A single accent stroke follows the unskinned frame's corner geometry.
pub(crate) fn focus_outline(surface: &mut Surface, rect: R, accent: &str, radius: u16) {
    surface.nodes.push(Primitive::Border {
        rect,
        color: accent.into(),
        radius,
    });
}
/// Draw the same centered close mark in player pickers and rack headers.
/// The hit target is larger than the mark and independent of font metrics.
#[cfg(feature = "terminal-graphics")]
pub(crate) fn close_button(
    surface: &mut Surface,
    rect: R,
    colors: &starcore::native_surface::classic::Colors,
    action: &str,
    phase: f32,
    pressed: bool,
    density: Option<u16>,
) {
    const INK: &str = "#ff8996";
    let frame = (phase * 24.).round() as u16;
    if let Some(d) = density.filter(|_| frame > 0 || pressed) {
        let (asset, png) = close_atlas(d);
        surface
            .assets
            .entry(asset.clone())
            .or_insert_with(|| Some(png.clone()));
        let size = rect.width.min(rect.height).min(32);
        let offset = (32 - size) / 2;
        surface.nodes.push(Primitive::Sprite {
            rect: R::new(
                rect.x + (rect.width - size) / 2,
                rect.y + (rect.height - size) / 2,
                size,
                size,
            ),
            asset: asset.clone(),
            source: R::new(
                (32 * frame + offset) * d,
                (32 * u16::from(pressed) + offset) * d,
                size * d,
                size * d,
            ),
            insets: None,
            tint: Some(INK.into()),
        });
    } else {
        let glyph = R::new(
            rect.x + (rect.width - 16) / 2,
            rect.y + (rect.height - 16) / 2,
            16,
            16,
        );
        for points in [[[4, 4], [12, 12]], [[4, 12], [12, 4]]] {
            surface.nodes.push(Primitive::Path {
                rect: glyph,
                points: points.into(),
                color: INK.into(),
                width: 2,
            });
        }
        // Path-only clients have no alpha masks. Blend the brackets into the title.
        if phase > 0. {
            use starcore::theme::color::Rgb;
            let u = phase * phase * (3. - 2. * phase);
            let color = Rgb::parse_hex(&colors.title)
                .unwrap_or(Rgb::new(22, 24, 26))
                .mix(Rgb::new(255, 137, 150), f64::from(u))
                .to_hex();
            let radius = (16. - 5. * u - 1.5 * (std::f32::consts::PI * phase).sin()).round() as u16;
            let r = radius.min(rect.width.min(rect.height) / 2 - 1);
            for x in [rect.width / 2 - r, rect.width / 2 + r] {
                for y in [rect.height / 2 - r, rect.height / 2 + r] {
                    let dx = if x < rect.width / 2 { x + 4 } else { x - 4 };
                    let dy = if y < rect.height / 2 { y + 4 } else { y - 4 };
                    surface.nodes.push(Primitive::Path {
                        rect,
                        points: vec![[dx, y], [x, y], [x, dy]],
                        color: color.clone(),
                        width: 1,
                    });
                }
            }
        }
    }
    surface.hits.push(HitRegion {
        rect,
        action: action.into(),
    });
}

// Cache a single alpha atlas per density. Each column is one step of the
// reversible STAR/WM Viewfinder motion, with pressed frames on the second row.
#[cfg(feature = "terminal-graphics")]
fn close_atlas(density: u16) -> &'static (String, String) {
    use starcore::image::{Rgba, RgbaImage};
    use std::sync::OnceLock;
    static NORMAL: OnceLock<(String, String)> = OnceLock::new();
    static DOUBLE: OnceLock<(String, String)> = OnceLock::new();
    let cache = if density == 2 { &DOUBLE } else { &NORMAL };
    cache.get_or_init(|| {
        let d = u32::from(density);
        let size = 32 * d;
        let image = RgbaImage::from_fn(25 * size, 2 * size, |x, y| {
            let t = (x / size) as f32 / 24.;
            let u = t * t * (3. - 2. * t);
            let peak = (std::f32::consts::PI * t).sin();
            let down = y >= size;
            let press = if down { 0.87 } else { 1. };
            let r = (16. - 5. * u - 1.5 * peak) * press;
            let scale = press * (1. - 0.12 * peak);
            let mut coverage = 0.;
            for i in 0..4 {
                for j in 0..4 {
                    let sample = |p: u32, n: u32| {
                        ((p % size) as f32 + (n as f32 + 0.5) / 4.) / d as f32 - 16.
                    };
                    let a = sample(x, i).abs();
                    let b = (sample(y, j) - if down { 1. } else { 0. }).abs();
                    let arm = |a: f32, b: f32| {
                        (a - r).abs() <= 0.675 * press && b <= r && b >= r - 4. * press
                    };
                    if (a - b).abs() <= 1.28 * scale && a + b <= 8. * scale {
                        coverage += 1.;
                    } else if arm(a, b) || arm(b, a) {
                        coverage += u;
                    }
                }
            }
            Rgba([255, 255, 255, (coverage * 255. / 16.).round() as u8])
        });
        starcore::terminal_graphics::assets::encode_skin(&image)
            .expect("bounded close button atlas")
    })
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

// Round shared boundaries instead of rounding the pitch once. This keeps
// both edges fixed, including when the analyzer width is not a multiple of
// the sample count. Gaps belong between bars only.
fn analyzer_columns(
    width: u16,
    count: usize,
    gap: u16,
    dots: bool,
) -> impl Iterator<Item = (u16, u16)> {
    let count = count.min(usize::from(width)).max(1) as u32;
    let gap = u32::from(gap).min((u32::from(width) / count).saturating_sub(1));
    let boundary = move |i: u32| i * (u32::from(width) + gap) / count;
    (0..count).map(move |i| {
        if dots {
            let size = 2.min(u32::from(width) / count);
            let left = i * (u32::from(width) - size) / (count - 1).max(1);
            (left as u16, size as u16)
        } else {
            let left = boundary(i);
            (left as u16, (boundary(i + 1) - left - gap) as u16)
        }
    })
}

// A single tiled alpha mask keeps the pattern fixed within each segment.
// Tinting it per row preserves the Playtronics gradient at any bar width.
fn lit_segment(
    s: &mut Surface,
    rect: R,
    state: &PlayerRenderState,
    accent: &str,
    row: u16,
    height: u16,
    radius: u16,
) {
    if state.vis_mode == VisMode::Leds {
        if let Some(colors) = &state.led_ramp {
            let ink = &colors[(usize::from(row) * 16 / usize::from(height.max(1))).min(15)];
            #[cfg(feature = "terminal-graphics")]
            {
                static MASK: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
                let (id, png) = MASK.get_or_init(|| {
                    let tile = starcore::image::RgbaImage::from_fn(2, 2, |x, y| {
                        let alpha = if x == y { 255 } else { 148 };
                        starcore::image::Rgba([255, 255, 255, alpha])
                    });
                    starcore::terminal_graphics::assets::encode_skin(&tile)
                        .expect("fixed LED mask is a valid skin asset")
                });
                if !s.assets.contains_key(id) {
                    s.assets.insert(id.clone(), Some(png.clone()));
                }
                s.nodes.push(Primitive::Sprite {
                    rect,
                    asset: id.clone(),
                    source: R::new(0, 0, 2, 2),
                    insets: Some([0; 4]),
                    tint: Some(ink.clone()),
                });
            }
            #[cfg(not(feature = "terminal-graphics"))]
            s.fill(rect, ink, radius);
            return;
        }
    }
    s.fill(rect, accent, radius);
}

/// Indeterminate progress belongs in the display, without covering transport controls.
fn loading_indicator(s: &mut Surface, rect: R, ink: &str, accent: &str, phase: f32, font: u16) {
    let line = (font + 8).min(rect.height);
    s.text(
        R::new(rect.x, rect.y, rect.width, line),
        "LOADING TRACK…",
        ink,
        font,
        true,
    );
    if rect.height > line + 4 && rect.width > 4 {
        let width = (rect.width / 6).max(4);
        let travel = rect.width - width;
        let progress = 1. - (phase.clamp(0., 1.) * 2. - 1.).abs();
        s.fill(
            R::new(
                rect.x + (f32::from(travel) * progress) as u16,
                rect.y + line + 2,
                width,
                3,
            ),
            accent,
            0,
        );
    }
}

pub fn surface(
    width: u16,
    height: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
) -> Surface {
    surface_with_radius(width, height, graphics, palette, state, 8)
}

pub fn surface_with_radius(
    width: u16,
    height: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
    radius: u16,
) -> Surface {
    let minimum = Metrics::from_cell(graphics.cell_width, graphics.cell_height)
        .font
        .saturating_mul(3)
        .saturating_add(132);
    if height.saturating_mul(graphics.cell_height) < minimum {
        return compact_surface(width, height, graphics, palette, state);
    }
    classic_surface(
        width.saturating_mul(graphics.cell_width).min(8192),
        height.saturating_mul(graphics.cell_height).min(2048),
        graphics,
        palette,
        state,
        radius,
    )
}

/// Shared production player for standalone Classic Rack and embedded hosts.
/// Its geometry remains local; hosts never reimplement player controls.
pub fn classic_surface(
    w: u16,
    h: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
    radius: u16,
) -> Surface {
    player_surface(w, h, graphics, palette, state, radius, None)
}

fn player_frame(
    art: Option<&dyn PlayerArtwork>,
    s: &mut Surface,
    r: R,
    c: &starcore::native_surface::classic::Colors,
    radius: u16,
    inset: bool,
) {
    if let Some(art) = art {
        art.frame(s, r, inset);
    } else {
        starcore::native_surface::classic::frame(s, r, c, radius, inset);
    }
}
#[allow(clippy::too_many_arguments)]
fn player_button(
    art: Option<&dyn PlayerArtwork>,
    s: &mut Surface,
    r: R,
    c: &starcore::native_surface::classic::Colors,
    text: &str,
    action: &str,
    size: u16,
    active: bool,
) {
    if let Some(art) = art {
        art.button(s, r, action, active);
        let face = super::skin_palette::button_rect(r);
        if art.fixed_label(s, face, text, &art.button_ink(action, active), true) {
            s.hits.push(HitRegion {
                rect: r,
                action: action.into(),
            });
            return;
        }
        let text_width = (text.chars().count() as u16)
            .saturating_mul(7)
            .saturating_add(6);
        let pad = face
            .width
            .saturating_sub(text_width)
            .saturating_div(2)
            .max(3)
            .min(face.width / 4);
        starcore::native_surface::classic::label(
            s,
            R::new(
                face.x + pad,
                face.y,
                face.width.saturating_sub(pad * 2),
                face.height,
            ),
            text,
            &art.button_ink(action, active),
            11,
            true,
        );
        s.hits.push(HitRegion {
            rect: r,
            action: action.into(),
        });
    } else {
        starcore::native_surface::classic::button(s, r, c, text, action, size, active);
    }
}

pub(super) trait PlayerArtwork {
    fn crossfade(&self) -> Option<bool>;
    fn readout_advance(&self, size: u16) -> Option<u16>;
    fn readout_width(&self, text: &str, size: u16) -> Option<u16>;
    fn readout(&self, s: &mut Surface, rect: R, text: &str, color: &str, size: u16) -> bool;
    fn fixed_label(
        &self,
        s: &mut Surface,
        rect: R,
        text: &str,
        color: &str,
        centered: bool,
    ) -> bool;
    fn cached_bar(&self, s: &mut Surface, rect: R, texture: SeekTexture);
    fn frame(&self, s: &mut Surface, rect: R, inset: bool);
    fn display(&self, s: &mut Surface, rect: R, flip: bool);
    fn button(&self, s: &mut Surface, rect: R, action: &str, active: bool);
    fn button_ink(&self, action: &str, active: bool) -> String;
    fn clock(&self, s: &mut Surface, origin: [u16; 2], value: &str, color: &str, dither: bool);
    fn transport_icon(&self, s: &mut Surface, rect: R, action: &str, active: bool);
}

fn player_readout(
    artwork: Option<&dyn PlayerArtwork>,
    s: &mut Surface,
    rect: R,
    text: &str,
    color: &str,
    size: u16,
) {
    if !artwork.is_some_and(|art| art.readout(s, rect, text, color, size)) {
        starcore::native_surface::classic::label(s, rect, text, color, size, false);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn player_surface(
    w: u16,
    h: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
    radius: u16,
    artwork: Option<&dyn PlayerArtwork>,
) -> Surface {
    use starcore::native_surface::classic::{self, Colors};
    // Fixed chassis controls keep their type within the original artwork boxes.
    // Terminal zoom changes the host allocation, not the 100px toggle faces.
    let mut m = Metrics::from_cell(graphics.cell_width, graphics.cell_height);
    m.font = m.font.min(16);
    let mut c = if artwork.is_some() {
        super::skin_palette::colors(palette)
    } else {
        Colors::new(
            palette.bg,
            palette.fg,
            palette.muted,
            palette.accent,
            palette.border,
        )
    };
    if let Some(inset) = palette.inset_bg {
        c.inset = hex(inset);
    }
    let accent = c.accent.clone();
    let ink = |i: usize| {
        state
            .spectrum
            .map_or_else(|| accent.clone(), |r| r[i].to_hex())
    };
    let clock_ink = ink(8);
    let volume_ink = ink(10);
    let status_ink = match state.state {
        PlayState::Paused => &volume_ink,
        PlayState::Playing => &clock_ink,
        PlayState::Stopped => &accent,
    };
    let header_ink = super::skin_palette::tone(palette, "#bbc6d5", true);
    let led_off = super::skin_palette::inactive_led(palette);
    let fg = c.ink.clone();
    let w = w.min((8_000_000 / u32::from(h.max(1))) as u16);
    let mut s = Surface::new(w, h, hex(palette.bg)).with_physical_text();
    if w < 240 || h < 150 {
        classic::label(&mut s, R::new(0, 0, w, h), &state.title, &fg, m.font, true);
        return s;
    }
    let pad = if artwork.is_some() { 14 } else { 12 };
    player_frame(artwork, &mut s, R::new(0, 0, w, h), &c, radius, false);
    panel_header(&mut s, w, &c);
    let header = 24;
    if !artwork.is_some_and(|art| {
        art.fixed_label(
            &mut s,
            R::new(18, 7, w - 36, 24),
            "s t a r / A M P",
            &header_ink,
            false,
        )
    }) {
        classic::label(
            &mut s,
            R::new(18, 7, w - 36, header),
            "s t a r / A M P",
            &c.ink,
            m.font.saturating_sub(1),
            true,
        );
    }
    if artwork.is_some() && state.bit_perfect {
        classic::label(
            &mut s,
            R::new(w.saturating_sub(218), 5, 94, 30),
            "bit-perfect",
            &c.dim,
            11,
            false,
        );
    }
    let button = 29;
    let controls_y = h - button - pad;
    let seek_y = controls_y - header - 4;
    let display_y = 43;
    let display_h = seek_y.saturating_sub(display_y + if artwork.is_some() { 6 } else { 8 });
    let display = R::new(pad, display_y, w - pad * 2, display_h);
    if let Some(art) = artwork {
        art.display(&mut s, display, state.spectrum.is_some());
    } else {
        classic::frame(&mut s, display, &c, 0, true);
    }
    let clock_w = 174.min(w / 3);
    let clock_h = 54.min(display_h.saturating_sub(40));
    if let Some(art) = artwork {
        art.clock(
            &mut s,
            [40, 63],
            &clock(state.position),
            &clock_ink,
            state.led_ramp.is_some(),
        );
    } else {
        classic::clock(
            &mut s,
            R::new(
                pad + if artwork.is_some() { 14 } else { 12 },
                display_y + if artwork.is_some() { 15 } else { 12 },
                clock_w - 24,
                clock_h,
            ),
            &clock(state.position),
            &clock_ink,
        );
    }
    classic::label(
        &mut s,
        R::new(pad + 12, display_y + display_h - 24, clock_w - 16, 20),
        if state.loading {
            "LOADING"
        } else {
            match state.state {
                PlayState::Playing => "PLAY · STEREO",
                PlayState::Paused => "PAUSE · STEREO",
                PlayState::Stopped => "STOP",
            }
        },
        status_ink,
        m.font.saturating_sub(2).max(1),
        true,
    );
    let x = pad + clock_w + if artwork.is_some() { 2 } else { 0 };
    let width = w.saturating_sub(pad * 2 + x);
    let analyzer_top = display_y + if artwork.is_some() { 9 } else { 8 };
    let analyzer_height = if artwork.is_some() {
        48
    } else {
        display_h.saturating_sub(header * 2 + 16)
    };
    if analyzer_height > 2 {
        if state.loading {
            loading_indicator(
                &mut s,
                R::new(x, analyzer_top, width, analyzer_height),
                &fg,
                &accent,
                state.seek_phase,
                m.font,
            );
        } else if state.vis_mode.needs_waveform() {
            let count = width.clamp(1, 256);
            let mut previous = analyzer_height / 2;
            for (i, (offset, step)) in
                analyzer_columns(width, usize::from(count), 0, false).enumerate()
            {
                let sample = state
                    .wave
                    .get(i * state.wave.len() / usize::from(count))
                    .copied()
                    .unwrap_or(0.)
                    .clamp(-1., 1.);
                let level =
                    ((sample + 1.) * 0.5 * f32::from(analyzer_height.saturating_sub(2))) as u16;
                let top = if state.vis_mode == VisMode::Wave {
                    level.min(previous)
                } else {
                    level
                };
                let height = if state.vis_mode == VisMode::Wave {
                    level.abs_diff(previous).max(2)
                } else {
                    2
                };
                s.fill(
                    R::new(
                        x + offset,
                        analyzer_top + top,
                        step,
                        height.min(analyzer_height - top),
                    ),
                    &accent,
                    0,
                );
                previous = level;
            }
        } else if state.vis_mode != VisMode::Off {
            let bands = if artwork.is_some() {
                56.min((width / 4) as usize).max(1)
            } else {
                state
                    .bars
                    .count(width / graphics.cell_width.max(1))
                    .clamp(1, 128)
            };
            let columns = analyzer_columns(
                width,
                bands,
                if state.vis_mode == VisMode::Leds {
                    3
                } else {
                    2
                },
                state.vis_mode == VisMode::Dots,
            );
            for (i, (offset, bar_width)) in columns.enumerate() {
                let level = state
                    .bands
                    .get(i * state.bands.len() / bands)
                    .copied()
                    .unwrap_or(0.)
                    .clamp(0., 1.);
                let bar_h = ((f32::from(analyzer_height) * level) as u16)
                    .max(2)
                    .min(analyzer_height);
                let bx = x + offset;
                if matches!(state.vis_mode, VisMode::Leds | VisMode::Dots) {
                    let size = 2;
                    let pitch = 3.max(usize::from(analyzer_height) / 32);
                    for dy in (0..analyzer_height).step_by(pitch) {
                        let rect = R::new(
                            bx,
                            analyzer_top + analyzer_height - dy - size.min(analyzer_height - dy),
                            bar_width,
                            size.min(analyzer_height - dy),
                        );
                        if dy < (f32::from(analyzer_height) * level) as u16 {
                            lit_segment(&mut s, rect, state, &accent, dy, analyzer_height, 0);
                        } else {
                            let off = if artwork.is_some() {
                                &led_off
                            } else {
                                &c.title
                            };
                            s.fill(rect, off, 0);
                        }
                    }
                } else {
                    s.fill(
                        R::new(bx, analyzer_top + analyzer_height - bar_h, bar_width, bar_h),
                        &accent,
                        1,
                    );
                }
                if state.vis_mode == VisMode::Peaks {
                    let peak = (f32::from(analyzer_height.saturating_sub(2))
                        * state
                            .peaks
                            .get(i * state.peaks.len() / bands)
                            .copied()
                            .unwrap_or(level)
                            .clamp(0., 1.)) as u16;
                    s.fill(
                        R::new(bx, analyzer_top + analyzer_height - 2 - peak, bar_width, 2),
                        &fg,
                        0,
                    );
                }
            }
        }

        s.hits.push(HitRegion {
            rect: R::new(x, analyzer_top, width, analyzer_height),
            action: "visualizer".into(),
        });
    }
    classic::label(
        &mut s,
        R::new(x, display_y + display_h - header * 2, width, header),
        &state.title,
        &ink(0),
        if artwork.is_some() { 13 } else { m.font },
        false,
    );
    classic::label(
        &mut s,
        R::new(x, display_y + display_h - header, width, header),
        if state.loading {
            "Loading audio · waiting for media".into()
        } else if state.bit_perfect && artwork.is_none() {
            format!("{} · BIT PERFECT", state.tech)
        } else {
            state.tech.clone()
        },
        &c.dim,
        if artwork.is_some() {
            11
        } else {
            m.font.saturating_sub(2).max(1)
        },
        false,
    );
    let pad = if artwork.is_some() { 16 } else { 12 };
    // Skin readouts use their actual bitmap ink bounds, independent of the
    // terminal's font metrics. Both ends of each track meet the same ink gap.
    let text_width = |text: &str, size: u16| {
        artwork
            .and_then(|art| art.readout_width(text, size))
            .unwrap_or_else(|| (text.chars().count() as u16 * size * 3).div_ceil(4) + 2)
    };
    let track_gap = 24;
    let time_font = if artwork.is_some() { 13 } else { m.font };
    let elapsed = clock(state.position);
    let total = duration_label(state, w);
    let elapsed_ink = text_width(&elapsed, time_font).min(w / 5);
    let elapsed_width = artwork
        .and_then(|art| art.readout_advance(time_font))
        .map(|advance| advance * elapsed.chars().count() as u16)
        .unwrap_or(elapsed_ink)
        .max(elapsed_ink)
        .min(w / 5);
    let total_width = if w >= 720 && state.duration > 0. && state.buffered > state.position + 0.1 {
        text_width(
            &format!("{} · 99% cached", clock(state.duration)),
            time_font,
        )
        .min(w / 4)
    } else {
        text_width(&total, time_font).min(w / 5)
    };
    player_readout(
        artwork,
        &mut s,
        R::new(
            pad + elapsed_width - elapsed_ink,
            seek_y,
            elapsed_ink,
            header,
        ),
        &elapsed,
        &c.dim,
        time_font,
    );
    let total_x = w - pad - total_width;
    player_readout(
        artwork,
        &mut s,
        R::new(total_x, seek_y, total_width, header),
        &total,
        &c.dim,
        time_font,
    );
    let seek_x = pad + elapsed_width + track_gap;
    let seek = R::new(seek_x, seek_y, total_x - track_gap - seek_x, header);
    let fraction = if state.duration > 0. {
        (state.position / state.duration).clamp(0., 1.)
    } else {
        0.
    };
    let played = (f64::from(seek.width) * fraction) as u16;
    let buffered = buffered_width(state, seek.width);
    let groove = seek_track_color(palette);
    let thickness = if artwork.is_some() {
        8
    } else if state.seek_style == SeekStyle::THIN {
        6
    } else if state.seek_style == SeekStyle::ANSI {
        4
    } else if state.seek_style == SeekStyle::BLOCKS {
        header.saturating_sub(4).max(1)
    } else {
        8
    }
    .min(header);
    let radius = if matches!(state.seek_style, SeekStyle::BLOCKS | SeekStyle::ANSI) {
        0
    } else {
        2
    };
    let y = seek.y + (header - thickness) / 2;
    s.fill(R::new(seek.x, y, seek.width, thickness), &groove, radius);
    let (textured, texture) =
        seek_texture(state, R::new(seek.x, y, seek.width, thickness), buffered);
    if let Some(art) = artwork {
        art.cached_bar(&mut s, textured, texture);
    } else {
        cached_bar(&mut s, textured, texture);
    }
    s.fill(R::new(seek.x, y, played, thickness), &accent, radius);
    s.hits.push(HitRegion {
        rect: seek,
        action: "seek".into(),
    });
    for (i, name) in ["previous", "play", "stop", "next"].iter().enumerate() {
        let rect = R::new(pad + i as u16 * (button + 6), controls_y, button, button);
        let active = !state.loading && *name == "play" && state.state == PlayState::Playing;
        let icon_name = if *name == "play" && active {
            "pause"
        } else {
            name
        };
        player_button(artwork, &mut s, rect, &c, "", name, m.font, active);
        if let Some(art) = artwork {
            art.transport_icon(&mut s, rect, icon_name, active);
        } else {
            let icon = button.saturating_sub(8);
            s.nodes.push(Primitive::Icon {
                rect: R::new(rect.x + 4, rect.y + 4, icon, icon),
                name: format!("media-{icon_name}"),
                color: artwork
                    .map(|art| art.button_ink(name, active))
                    .unwrap_or_else(|| {
                        if !state.control_enabled(name) {
                            c.dim.clone()
                        } else if active {
                            accent.clone()
                        } else {
                            fg.clone()
                        }
                    }),
            });
        }
        // player_button owns this target, including the shared Play/Pause
        // slot. Changing its icon must not add a second transport target.
    }
    let compact = artwork.is_some() && w < 720;
    let fade = artwork.and_then(|art| art.crossfade()).filter(|_| w >= 560);
    let (gap, step, toggle_width) = if compact && fade.is_some() {
        (4, 77, 74)
    } else if compact {
        (10, 88, 82)
    } else if artwork.is_some() {
        (46, 109, 100)
    } else {
        (24, 108, 100)
    };
    let toggle_x = pad + 4 * (button + 6) + gap;
    if w >= if artwork.is_some() { 560 } else { 801 } {
        for (i, (text, action, active)) in [
            ("SHUFFLE", "shuffle", state.shuffled),
            (
                match state.repeat {
                    crate::playlist::queue::RepeatMode::Off => "REP OFF",
                    crate::playlist::queue::RepeatMode::One => "REP ONE",
                    crate::playlist::queue::RepeatMode::All => "REP ALL",
                },
                "repeat",
                state.repeat != crate::playlist::queue::RepeatMode::Off,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            player_button(
                artwork,
                &mut s,
                R::new(toggle_x + i as u16 * step, controls_y, toggle_width, button),
                &c,
                text,
                action,
                m.font.saturating_sub(2),
                active,
            );
        }
    }
    let mut volume_w = 130.min(w / 5);
    if let Some(on) = fade {
        let x = toggle_x + step + toggle_width + if compact { 4 } else { 9 };
        let width = if compact { 52 } else { 68 };
        player_button(
            artwork,
            &mut s,
            R::new(x, controls_y, width, button),
            &c,
            "FADE",
            "crossfade",
            11,
            on,
        );
        // Reserve both readouts and their gaps before sizing the slider.
        volume_w = volume_w.min(w.saturating_sub(x + width + pad + 90));
    }
    let track_gap = 18;
    let volume_font = if artwork.is_some() {
        11
    } else {
        m.font.saturating_sub(2)
    };
    let value_width = text_width("100", volume_font);
    let volume = R::new(
        w - pad - value_width - track_gap - volume_w,
        controls_y,
        volume_w,
        button,
    );
    if volume.x > pad + 5 * (button + 6) + 24 {
        let caption_width = text_width("VOL", volume_font);
        player_readout(
            artwork,
            &mut s,
            R::new(
                volume.x - track_gap - caption_width,
                controls_y,
                caption_width,
                button,
            ),
            "VOL",
            &c.dim,
            volume_font,
        );
        player_readout(
            artwork,
            &mut s,
            R::new(
                volume.x + volume.width + track_gap,
                controls_y,
                value_width,
                button,
            ),
            &format!("{:.0}", state.volume * 100.),
            &c.ink,
            volume_font,
        );
        s.fill(
            R::new(volume.x, volume.y + button / 2, volume.width, 3),
            &c.shadow,
            0,
        );
        s.fill(
            R::new(
                volume.x,
                volume.y + button / 2,
                (f32::from(volume.width) * state.volume.clamp(0., 1.)) as u16,
                3,
            ),
            &volume_ink,
            0,
        );
        s.hits.push(HitRegion {
            rect: volume,
            action: "volume".into(),
        });
    }
    s.hits.retain(|hit| state.control_enabled(&hit.action));
    s
}

pub fn hit_test(surface: &Surface, x: u16, y: u16, duration: f64) -> Option<HitTarget> {
    let hit = surface.hit(x, y)?;
    let fraction = f64::from(x.saturating_sub(hit.rect.x)) / f64::from(hit.rect.width.max(1));
    Some(match hit.action.as_str() {
        "previous" => HitTarget::Previous,
        "play" => HitTarget::PlayPause,
        "pause" => HitTarget::Pause,
        "stop" => HitTarget::Stop,
        "next" => HitTarget::Next,
        "repeat" => HitTarget::Repeat,
        "shuffle" => HitTarget::Shuffle,
        "seek" => HitTarget::Seek(fraction * duration),
        "volume" => HitTarget::Volume(fraction as f32),
        "visualizer" => HitTarget::Visualizer,
        "fader" => HitTarget::Volume(super::deck::fader_volume(fraction as f32)),
        "mute" => HitTarget::Mute,
        "vis_spectrum" => HitTarget::Spectrum,
        "vis_scope" => HitTarget::Scope,
        _ => return None,
    })
}

// The compact player and external video hosts use CORE's shared controls.
use starcore::media_controls::paint_transport as draw_transport;

fn compact_surface(
    width: u16,
    height: u16,
    graphics: GraphicsConfig,
    palette: &Palette,
    state: &PlayerRenderState,
) -> Surface {
    let w = width.saturating_mul(graphics.cell_width).min(8192);
    let h = height.saturating_mul(graphics.cell_height).min(2048);
    let m = Metrics::from_cell(graphics.cell_width, graphics.cell_height);
    let fg = hex(palette.fg);
    let accent = hex(palette.accent);
    let muted = hex(palette.muted);
    let mut s = Surface::new(w, h, hex(palette.bg));
    if w < 128 || h < 64 {
        let title = if state.loading {
            format!("LOADING… {}", state.title)
        } else {
            state.title.clone()
        };
        s.text(R::new(0, 0, w, h), title, &fg, m.font, false);
        return s;
    }
    // Compact sizes keep title, seeking and transport; the analyzer takes the slack.
    let pad = m.small.min(w / 10).min(h / 10);
    let inner = w.saturating_sub(2 * pad);
    let line = graphics.cell_height.min(h / 4).max(1);
    let control = m.control.min(h / 3).max(1);
    let controls_y = h.saturating_sub(control + pad);
    let seek_y = controls_y.saturating_sub(line + m.small);
    s.text(
        R::new(pad, pad, inner, line),
        if state.loading {
            format!("LOADING… {}", state.title)
        } else {
            state.title.clone()
        },
        &fg,
        m.font,
        true,
    );
    if h >= line * 6 {
        s.text(
            R::new(pad, pad + line, inner, line),
            &state.subtitle,
            &muted,
            m.font,
            false,
        );
    }
    let analyzer_top = (pad + line * 2 + m.small).min(seek_y);
    let analyzer_height = seek_y.saturating_sub(analyzer_top + m.small);
    let clock_w = (m.font * 7).min(inner / 3);
    if analyzer_height >= line {
        s.text(
            R::new(pad, analyzer_top, clock_w, analyzer_height),
            clock(state.position),
            &accent,
            (m.font * 2).min(128),
            false,
        );
        let x = pad + clock_w + m.gap.min(inner / 10);
        let width = w.saturating_sub(pad + x);
        if state.loading {
            loading_indicator(
                &mut s,
                R::new(x, analyzer_top, width, analyzer_height),
                &fg,
                &accent,
                state.seek_phase,
                m.font,
            );
        } else if state.vis_mode.needs_waveform() {
            let count = width.clamp(1, 256);
            let mut previous = analyzer_height / 2;
            for (i, (offset, step)) in
                analyzer_columns(width, usize::from(count), 0, false).enumerate()
            {
                let sample = state
                    .wave
                    .get(i * state.wave.len() / usize::from(count))
                    .copied()
                    .unwrap_or(0.)
                    .clamp(-1., 1.);
                let level =
                    ((sample + 1.) * 0.5 * f32::from(analyzer_height.saturating_sub(2))) as u16;
                let top = if state.vis_mode == VisMode::Wave {
                    level.min(previous)
                } else {
                    level
                };
                let height = if state.vis_mode == VisMode::Wave {
                    level.abs_diff(previous).max(2)
                } else {
                    2
                };
                s.fill(
                    R::new(
                        x + offset,
                        analyzer_top + top,
                        step,
                        height.min(analyzer_height - top),
                    ),
                    &accent,
                    0,
                );
                previous = level;
            }
        } else if state.vis_mode != VisMode::Off {
            let bands = state.bands.len().clamp(1, 64);
            let columns = analyzer_columns(width, bands, 2, state.vis_mode == VisMode::Dots);
            for (i, (offset, bar_width)) in columns.enumerate() {
                let level = state.bands.get(i).copied().unwrap_or(0.).clamp(0., 1.);
                let bar_h = ((f32::from(analyzer_height) * level) as u16)
                    .max(2)
                    .min(analyzer_height);
                let bx = x + offset;
                if matches!(state.vis_mode, VisMode::Leds | VisMode::Dots) {
                    let size = if state.vis_mode == VisMode::Dots {
                        2
                    } else {
                        4
                    };
                    for dy in (0..bar_h).step_by(6.max(usize::from(bar_h) / 32)) {
                        lit_segment(
                            &mut s,
                            R::new(
                                bx,
                                analyzer_top + analyzer_height - bar_h + dy,
                                bar_width,
                                size.min(bar_h - dy),
                            ),
                            state,
                            &accent,
                            bar_h - dy,
                            analyzer_height,
                            1,
                        );
                    }
                } else {
                    s.fill(
                        R::new(bx, analyzer_top + analyzer_height - bar_h, bar_width, bar_h),
                        &accent,
                        1,
                    );
                }
                if state.vis_mode == VisMode::Peaks {
                    let peak = (f32::from(analyzer_height.saturating_sub(2))
                        * state.peaks.get(i).copied().unwrap_or(level).clamp(0., 1.))
                        as u16;
                    s.fill(
                        R::new(bx, analyzer_top + analyzer_height - 2 - peak, bar_width, 2),
                        &fg,
                        0,
                    );
                }
            }
        }
        s.hits.push(HitRegion {
            rect: R::new(x, analyzer_top, width, analyzer_height),
            action: "visualizer".into(),
        });
    }
    let total = duration_label(state, w);
    let time_width = (m.font * 4).min(inner / 4);
    let total_width = if w >= 720 && state.duration > 0. && state.buffered > state.position + 0.1 {
        (m.font * 12).min(inner / 3)
    } else {
        time_width
    };
    s.text(
        R::new(pad, seek_y, time_width, line),
        clock(state.position),
        &muted,
        m.font,
        false,
    );
    s.text(
        R::new(w - pad - total_width, seek_y, total_width, line),
        total,
        &muted,
        m.font,
        false,
    );
    let seek = R::new(
        pad + time_width,
        seek_y,
        inner.saturating_sub(time_width + total_width),
        line,
    );
    let fraction = if state.duration > 0. {
        (state.position / state.duration).clamp(0., 1.)
    } else {
        0.
    };
    // Keep the same seek hit region for every presentation. Styles change
    // native stroke weight, never the position or size of the pointer target.
    let thickness = if state.seek_style == SeekStyle::THIN {
        6
    } else if state.seek_style == SeekStyle::ANSI {
        4
    } else if state.seek_style == SeekStyle::BLOCKS {
        line.saturating_sub(4).max(1)
    } else {
        8
    }
    .min(line);
    let played = (f64::from(seek.width) * fraction) as u16;
    let buffered = buffered_width(state, seek.width);
    let groove = seek_track_color(palette);
    let y = seek.y + (line - thickness) / 2;
    let radius = if matches!(state.seek_style, SeekStyle::BLOCKS | SeekStyle::ANSI) {
        0
    } else {
        2
    };
    s.fill(R::new(seek.x, y, seek.width, thickness), &groove, radius);
    let (textured, texture) =
        seek_texture(state, R::new(seek.x, y, seek.width, thickness), buffered);
    cached_bar(&mut s, textured, texture);
    s.fill(R::new(seek.x, y, played, thickness), &accent, radius);
    s.hits.push(HitRegion {
        rect: seek,
        action: "seek".into(),
    });
    draw_transport(
        &mut s,
        pad,
        control,
        controls_y,
        inner,
        m,
        palette,
        !state.loading && state.state == PlayState::Playing,
        !state.loading && state.state == PlayState::Paused,
        state.volume,
        false,
    );
    // Keep keyboard focus and pointer identity stable as the shared control
    // changes its icon and explicit action between Play and Pause.
    for hit in &mut s.hits {
        if hit.action == "pause" {
            hit.action = "play".into();
        }
    }
    s.hits.retain(|hit| state.control_enabled(&hit.action));
    s
}

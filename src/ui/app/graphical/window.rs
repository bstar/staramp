//! Local window host. Rack still owns all layout, hit testing and playback actions.
//! No terminal frontend, session server, PCM route or second App is created here.
use super::*;
use starcore::image::{imageops, RgbaImage};
use starcore::terminal_graphics::renderer::{Backend, SceneRenderer, SurfaceOverlayRenderer};
use std::{
    num::NonZeroU32,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};
use winit::window::CursorIcon;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowId},
};

// Use the same theme resolver as the desktop when launched without a
// Playtronics system palette (for example, a standalone X11 session).
fn graphite() -> Result<crate::theme::Theme> {
    use starcore::theme::{base16, Resolve, ThemeFile};
    let scheme = base16::parse(
        r##"scheme: Playtronics
base00: "16181a"
base01: "1e2124"
base02: "272b2f"
base03: "3a4046"
base04: "9aa3ab"
base05: "e6e8ea"
base06: "edf0f2"
base07: "ffffff"
base08: "ff93ac"
base09: "ffc399"
base0A: "ffc16c"
base0B: "63d9b0"
base0C: "83dcd5"
base0D: "84d6ff"
base0E: "b9a0ff"
base0F: "ff8585"
"##,
    );
    let source = base16::to_theme_toml(&scheme, "system", "dark");
    Ok(crate::theme::Theme::resolve(&ThemeFile::parse(&source)?))
}

impl App {
    pub fn run_window(&mut self, reduced_motion: bool, dock: bool) -> Result<()> {
        let events = EventLoop::new()?;
        let fx = crate::config::Config::load().unwrap_or_default().fx;
        let reduced_motion = reduced_motion || !fx.enabled || fx.reduced_motion;
        self.native_window = true;
        let mut rack = self.rack()?;
        if rack.reference_colors {
            let system = crate::theme::builtin::resolve_named("system").0;
            rack.app.look.theme = if system.spectrum.is_some() {
                system
            } else {
                graphite()?
            };
            rack.reference_colors = false;
        }
        rack.close_motion.reduced = reduced_motion;
        rack.desktop = true;
        rack.docked = dock;
        rack.skins = true;
        rack.attached();
        let mut host = Host {
            rack,
            dock,
            renderer: SceneRenderer::new(Backend::Cpu)?,
            surfaces: SurfaceOverlayRenderer::new("monospace"),
            display: None,
            error: None,
            cursor: [0; 2],
            inside: false,
            hover: None,
            pressed: None,
            modifiers: ModifiersState::empty(),
            dirty: true,
            next: Instant::now(),
            last: None,
            clock: Default::default(),
            reduced_motion,
        };
        let result = events.run_app(&mut host);
        host.rack.shutdown();
        result?;
        if let Some(error) = host.error {
            return Err(error);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Clock(Option<(f64, Instant)>);
impl Clock {
    // Never advance the authoritative frame counter or run ahead indefinitely
    // when a mirror stops receiving confirmations.
    fn sample(&mut self, at: f64, now: Instant, interpolate: bool) -> f64 {
        if !interpolate {
            self.0 = None;
            return at;
        }
        if let Some((position, when)) = self.0 {
            if position == at {
                return at + now.duration_since(when).as_secs_f64().min(0.12);
            }
        }
        self.0 = Some((at, now));
        at
    }
}

#[derive(PartialEq)]
struct Snapshot {
    checked_albums: usize,
    queue: u64,
    track: u64,
    current: Option<usize>,
    cursor: usize,
    playing: PlayState,
    loading: bool,
    art: Option<u64>,
    theme: String,
    palette: Palette,
    panels: [bool; 4],
    position: Option<u64>,
    notice: Option<Instant>,
    overlay: bool,
    volume: f32,
    relay: bool,
    crossfade: bool,
    eq_enabled: bool,
    filter: String,
}

impl Rack<'_> {
    fn snapshot(&self) -> Snapshot {
        let a = &self.app;
        let st = &a.player.state;
        let (queue, current) = {
            let q = a.player.queue.lock().unwrap();
            (q.revision(), q.current_index())
        };
        Snapshot {
            checked_albums: a.import.as_ref().map_or(0, |mode| mode.checked.len()),
            queue,
            track: st.track_revision.load(Relaxed),
            current,
            cursor: a.queue.cursor,
            playing: st.state(),
            loading: st.is_loading(),
            art: a.art.as_ref().map(|art| art.serial()),
            theme: a.look.theme.name.clone(),
            palette: self.palette(),
            panels: [
                a.panels.eq,
                a.panels.album,
                a.panels.history,
                a.panels.playlist,
            ],
            position: (st.state() != PlayState::Playing).then(|| st.position_frames.load(Relaxed)),
            notice: a
                .status
                .as_ref()
                .filter(|(_, t)| t.elapsed() < Duration::from_secs(4))
                .map(|(_, t)| *t),
            overlay: a.overlay_open(),
            volume: a.player.volume(),
            relay: crate::audio::relay::enabled(),
            crossfade: a.player.crossfade(),
            eq_enabled: a.eq.enabled,
            filter: a.filter_query().to_owned(),
        }
    }

    fn hover_at_window(&self, cursor: [u32; 2], size: PhysicalSize<u32>) -> Option<Hover> {
        let x = rack_pixel(cursor[0], size.width, self.viewport.width) as u16;
        let y = rack_pixel(cursor[1], size.height, self.viewport.height) as u16;
        hover_at(
            self.surface.as_ref()?,
            x.checked_sub(self.inset)?,
            y.checked_sub(self.inset)?,
        )
    }

    fn player_strip(&mut self, clock: &mut Clock, motion: bool) -> Result<Surface> {
        let d = self.density;
        let w = self.viewport.width as u16 / d - 2 * self.padding;
        let mut s = Surface::new(w, self.rack_height() as u16, "transparent".into());
        let mut state = self.player();
        state.position = clock
            .sample(
                state.position,
                Instant::now(),
                motion && state.state == PlayState::Playing && !state.loading,
            )
            .min(state.duration.max(state.position));
        s.height = self.draw_player(&mut s, state);
        s = s.with_physical_text();
        if d > 1 {
            s = s.at_density(d)?;
        }
        Ok(s)
    }
}

// Below the rack's layout floor, keep its artwork and hit regions in one
// coordinate space. Bound supersampling if a tiler forces an extreme aspect.
fn rack_size(size: PhysicalSize<u32>) -> PhysicalSize<u32> {
    let (w, h) = (size.width, size.height);
    let zoom = (f64::from(NATIVE_MIN_WIDTH) / w.max(1) as f64)
        .max(360.0 / h.max(1) as f64)
        .clamp(1.0, 2.0);
    PhysicalSize::new(
        ((w as f64 * zoom).round() as u32).clamp(NATIVE_MIN_WIDTH, 16384),
        ((h as f64 * zoom).round() as u32).clamp(360, 16384),
    )
}

fn rack_pixel(at: u32, extent: u32, scene: u32) -> u32 {
    at.min(extent.saturating_sub(1)) * scene / extent.max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hover {
    rect: R,
    icon: CursorIcon,
    self_painted: bool,
}

fn hover_at(surface: &Surface, x: u16, y: u16) -> Option<Hover> {
    let hit = surface.hit(x, y)?;
    let mut rect = hit.rect;
    let icon = match hit.action.as_str() {
        "modal" | "eq-plot" | "activity-body" => return None,
        a if a.starts_with("focus:") || a.ends_with(":body") || a.ends_with(":dismiss") => {
            return None
        }
        "seek" | "volume" => CursorIcon::EwResize,
        "playlist:scroll-track" => CursorIcon::NsResize,
        "filter:field" | "eq-frequency" | "eq-gain" | "eq-width" | "eq-preamp" => CursorIcon::Text,
        a if a.starts_with("popup:field:") => CursorIcon::Text,
        a if a.starts_with("eq-band:") => CursorIcon::Grab,
        _ => CursorIcon::Pointer,
    };
    // The title strip sits behind independent album and playlist actions.
    // Light only the exposed part containing the pointer.
    if hit.action.starts_with("fold:") {
        let mut end = rect.x + rect.width;
        for other in &surface.hits {
            let r = other.rect;
            if r.y != rect.y || r.height != rect.height || r == rect {
                continue;
            }
            if r.x > x {
                end = end.min(r.x);
            }
            if r.x + r.width <= x {
                rect.x = rect.x.max(r.x + r.width);
            }
        }
        rect.width = end.saturating_sub(rect.x);
    }
    Some(Hover {
        rect,
        icon,
        self_painted: viewfinder::is_close(&hit.action)
            || crate::embed::skin::keycap_action(&hit.action),
    })
}

impl Hover {
    // Tint only the hit rectangle on the freshly rendered frame. The cached
    // skin stays untouched and partial meter updates retain the same feedback.
    fn paint(self, image: &mut RgbaImage, inset: u16, accent: [u8; 3]) {
        if self.self_painted {
            return;
        }
        let r = self.rect;
        let x = u32::from(r.x + inset);
        let y = u32::from(r.y + inset);
        let right = (x + u32::from(r.width)).min(image.width());
        let bottom = (y + u32::from(r.height)).min(image.height());
        for row in y..bottom {
            for col in x..right {
                let pixel = image.get_pixel_mut(col, row);
                let edge = row + 1 == bottom || row == y || col == x || col + 1 == right;
                let weight = if edge { 96u16 } else { 36 };
                for (channel, tint) in pixel.0[..3].iter_mut().zip(accent) {
                    *channel = ((u16::from(*channel) * (256 - weight) + u16::from(tint) * weight)
                        >> 8) as u8;
                }
            }
        }
    }
}

struct Display {
    window: Arc<Window>,
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    pixels: Vec<u32>,
    size: PhysicalSize<u32>,
}

fn platform(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{error}")
}

impl Display {
    fn new(events: &ActiveEventLoop, dock: bool) -> Result<Self> {
        let attributes = Window::default_attributes()
            .with_title("STAR/AMP")
            .with_inner_size(LogicalSize::new(836, 980))
            .with_min_inner_size(LogicalSize::new(364, 230));
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            // STAR/WM attaches a panel on its first Wayland configure. Ordinary
            // launches must keep the desktop file ID even when a panel exists.
            let app_id = if dock {
                "starwm.dock.staramp"
            } else {
                "staramp"
            };
            attributes.with_name(app_id, "staramp")
        };
        let window = Arc::new(events.create_window(attributes)?);
        let ctx = softbuffer::Context::new(window.clone()).map_err(platform)?;
        let surface = softbuffer::Surface::new(&ctx, window.clone()).map_err(platform)?;
        Ok(Self {
            window,
            surface,
            pixels: Vec::new(),
            size: PhysicalSize::new(0, 0),
        })
    }

    fn present(&mut self, image: &RgbaImage, inset: u32) -> Result<()> {
        tracing::trace!(
            width = image.width(),
            height = image.height(),
            inset,
            "native damage"
        );
        let canvas = rack_size(self.size);
        anyhow::ensure!(
            image.width() + inset <= canvas.width && image.height() + inset <= canvas.height,
            "rack exceeds canvas"
        );
        // Transform the damage edges too, so meter ticks still update only the
        // player strip. At normal sizes this path never copies or scales a frame.
        let scaled;
        let (image, x, y) = if canvas == self.size {
            (image, inset, inset)
        } else {
            let project = |p, extent, scene| (p * extent + scene / 2) / scene;
            let px = |p| project(p, self.size.width, canvas.width);
            let py = |p| project(p, self.size.height, canvas.height);
            let (x, y) = (px(inset), py(inset));
            let width = px(inset + image.width()) - x;
            let height = py(inset + image.height()) - y;
            if width == 0 || height == 0 {
                return Ok(());
            }
            scaled = imageops::resize(image, width, height, imageops::FilterType::Triangle);
            (&scaled, x, y)
        };
        let stride = self.size.width as usize;
        let width = image.width() as usize;
        let start = y as usize * stride + x as usize;
        let mut buf = self.surface.buffer_mut().map_err(platform)?;
        // A recycled back buffer may predate the last structural update.
        if inset != 0 && buf.age() != 1 {
            buf.copy_from_slice(&self.pixels);
        }
        for (row, src) in image.rows().enumerate() {
            let i = start + row * stride;
            let dst = &mut self.pixels[i..i + width];
            for (p, rgba) in dst.iter_mut().zip(src) {
                let [r, g, b, a] = rgba.0;
                let mix = |v: u8, bg: u32| {
                    (u32::from(v) * u32::from(a) + bg * u32::from(255 - a) + 127) / 255
                };
                *p = mix(r, 22) << 16 | mix(g, 24) << 8 | mix(b, 26);
            }
            buf[i..i + width].copy_from_slice(dst);
        }
        buf.present_with_damage(&[softbuffer::Rect {
            x,
            y,
            width: NonZeroU32::new(image.width()).unwrap(),
            height: NonZeroU32::new(image.height()).unwrap(),
        }])
        .map_err(platform)
    }
}

struct Host<'a> {
    rack: Rack<'a>,
    dock: bool,
    display: Option<Display>,
    renderer: SceneRenderer,
    surfaces: SurfaceOverlayRenderer,
    error: Option<anyhow::Error>,
    next: Instant,
    dirty: bool,
    cursor: [u32; 2],
    inside: bool,
    hover: Option<Hover>,
    pressed: Option<u8>,
    modifiers: ModifiersState,
    last: Option<Snapshot>,
    clock: Clock,
    reduced_motion: bool,
}

impl Host<'_> {
    fn draw(&mut self) -> Result<()> {
        let Some(d) = self.display.as_mut() else {
            return Ok(());
        };
        let size = d.window.inner_size();
        let (w, h) = (size.width, size.height);
        if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) {
            return Ok(());
        }
        if size != d.size {
            d.surface
                .resize(NonZeroU32::new(w).unwrap(), NonZeroU32::new(h).unwrap())
                .map_err(platform)?;
            d.pixels.resize((w * h) as usize, 0);
            d.size = size;
            self.dirty = true;
        }
        let canvas = rack_size(size);
        let (w, h) = (canvas.width, canvas.height);
        let snap = self.rack.snapshot();
        if self.dirty
            || self.last.as_ref() != Some(&snap)
            || self.rack.overlay
            || self.rack.surface.is_none()
        {
            let scale = if d.window.scale_factor() >= 1.75 && w >= 1472 && h >= 720 {
                2
            } else {
                1
            };
            let mut scene = self.rack.scene(Viewport {
                width: w,
                height: h,
                columns: (w / (8 * scale)) as u16,
                rows: (h / (16 * scale)) as u16,
                generation: 1,
            });
            scene.indicator = None;
            // Use the same text shaper and sprite cache on whole and partial frames.
            let mut frame = match scene.components.as_slice() {
                [Component::Surface { surface, .. }] if scene.background == "transparent" => {
                    self.surfaces.render(&RgbaImage::new(w, h), surface)?
                }
                _ => self.renderer.render(&scene)?,
            };
            if self.inside && self.pressed.is_none() {
                self.hover = self.rack.hover_at_window(self.cursor, size);
                d.window
                    .set_cursor(self.hover.map_or(CursorIcon::Default, |h| h.icon));
            }
            if let Some(h) = self.hover {
                h.paint(&mut frame, self.rack.inset, self.rack.palette().accent);
            }
            d.present(&frame, 0)?;
            self.last = Some(snap);
            self.clock = Clock::default();
            self.dirty = self.rack.close_motion.moving();
            if self.dirty {
                self.next = Instant::now() + Duration::from_millis(16);
            }
        } else {
            let s = self
                .rack
                .player_strip(&mut self.clock, !self.reduced_motion)?;
            let mut image = self
                .surfaces
                .render(&RgbaImage::new(s.width.into(), s.height.into()), &s)?;
            if let Some(h) = self.hover {
                h.paint(&mut image, 0, self.rack.palette().accent);
            }
            d.present(&image, self.rack.inset.into())?;
        }
        Ok(())
    }
    fn send(&mut self, input: Input) {
        self.rack.input(input);
        self.dirty = true;
        if let Some(d) = &self.display {
            d.window.request_redraw();
        }
    }
    fn mods(&self) -> u8 {
        u8::from(self.modifiers.shift_key())
            | u8::from(self.modifiers.control_key()) << 1
            | u8::from(self.modifiers.alt_key()) << 2
    }
    fn pointer(&mut self, action: &str, button: u8) {
        let v = self.rack.viewport;
        let Some(display) = self.display.as_ref() else {
            return;
        };
        let x = rack_pixel(self.cursor[0], display.size.width, v.width);
        let y = rack_pixel(self.cursor[1], display.size.height, v.height);
        let old_hover = self.hover;
        if self.inside && action != "drag" {
            self.hover = self.rack.hover_at_window(self.cursor, display.size);
            let mut icon = self.hover.map_or(CursorIcon::Default, |h| h.icon);
            if icon == CursorIcon::Grab && self.pressed == Some(0) {
                icon = CursorIcon::Grabbing;
            }
            if self.hover != old_hover || action != "move" {
                display.window.set_cursor(icon);
            }
        }
        let old = self.rack.skin.hovered.clone();
        self.rack.input(Input::Pointer {
            action: action.into(),
            button,
            pixel: Some([x, y]),
            x: (x * u32::from(v.columns) / v.width.max(1)) as u16,
            y: (y * u32::from(v.rows) / v.height.max(1)) as u16,
            modifiers: self.mods(),
        });
        if action != "move" || old != self.rack.skin.hovered || old_hover != self.hover {
            self.dirty = true;
            if let Some(d) = &self.display {
                d.window.request_redraw();
            }
        }
    }
}

fn code(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(c) if c.chars().count() == 1 => format!("char:{c}"),
        Key::Named(n) => match n {
            NamedKey::Space => "char: ",
            NamedKey::Enter => "enter",
            NamedKey::Tab => "tab",
            NamedKey::Escape => "escape",
            NamedKey::Backspace => "backspace",
            NamedKey::Delete => "delete",
            NamedKey::ArrowLeft => "left",
            NamedKey::ArrowRight => "right",
            NamedKey::ArrowUp => "up",
            NamedKey::ArrowDown => "down",
            NamedKey::Home => "home",
            NamedKey::End => "end",
            NamedKey::PageUp => "pageup",
            NamedKey::PageDown => "pagedown",
            NamedKey::F1 => "f:1",
            NamedKey::F2 => "f:2",
            NamedKey::F3 => "f:3",
            NamedKey::F4 => "f:4",
            NamedKey::F5 => "f:5",
            NamedKey::F6 => "f:6",
            NamedKey::F7 => "f:7",
            NamedKey::F8 => "f:8",
            NamedKey::F10 => "f:10",
            NamedKey::F11 => "f:11",
            NamedKey::F12 => "f:12",
            _ => return None,
        }
        .into(),
        _ => return None,
    })
}

impl ApplicationHandler for Host<'_> {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.display.is_none() {
            match Display::new(events, self.dock) {
                Ok(d) => self.display = Some(d),
                Err(e) => {
                    self.error = Some(e);
                    events.exit()
                }
            }
        }
    }
    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.dirty = true;
                if let Some(d) = &self.display {
                    d.window.request_redraw()
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.draw() {
                    self.error = Some(e);
                    events.exit()
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                if event.repeat && self.modifiers.alt_key() {
                    return;
                }
                if let Some(code) = code(&event.logical_key) {
                    self.send(Input::Key {
                        code,
                        modifiers: self.mods(),
                    })
                }
            }
            WindowEvent::CursorLeft { .. } | WindowEvent::Focused(false) => {
                self.inside = false;
                self.hover = None;
                if let Some(d) = &self.display {
                    d.window.set_cursor(CursorIcon::Default);
                }
                if matches!(event, WindowEvent::CursorLeft { .. }) && self.pressed.is_some() {
                    self.rack.skin.hovered = None;
                    self.dirty = true;
                    return;
                }
                self.pressed = None;
                self.send(Input::CancelPointer)
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.inside = true;
                self.cursor = [position.x.max(0.) as u32, position.y.max(0.) as u32];
                if let Some(b) = self.pressed {
                    self.pointer("drag", b)
                } else {
                    self.pointer("move", 0)
                }
            }
            WindowEvent::MouseInput { button, state, .. } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    _ => return,
                };
                if state == ElementState::Pressed {
                    self.pressed = Some(b);
                    self.pointer("down", b)
                } else {
                    self.pressed = None;
                    self.pointer("up", b)
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                };
                if y != 0. {
                    self.pointer(if y > 0. { "scroll_up" } else { "scroll_down" }, 0)
                }
            }
            _ => {}
        }
        if self.rack.closed() {
            events.exit()
        }
    }
    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let now = Instant::now();
        if now >= self.next {
            self.rack.tick();
            if self.rack.closed() {
                events.exit();
                return;
            }
            let snap = self.rack.snapshot();
            let running = (snap.playing == PlayState::Playing || snap.loading)
                && !self.rack.overlay
                && self.rack.surface.is_some();
            if running || self.dirty || self.last.as_ref() != Some(&snap) {
                if let Some(d) = &self.display {
                    d.window.request_redraw()
                }
            }
            self.next = now + Duration::from_millis(if running { 50 } else { 160 });
        }
        events.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}

// Runs only from the isolated render-rack regression harness.
pub(super) fn verify_layout(rack: &mut Rack<'_>) -> Result<()> {
    let prior = std::mem::replace(&mut rack.app.look.theme, graphite()?);
    assert!(rack.app.look.theme.led_ramp.is_some());
    rack.reference_colors = false;
    rack.desktop = true;
    let owner = Arc::clone(&rack.app.player);
    let cursor = rack.app.queue.cursor;
    let eq = (rack.app.eq.enabled, rack.app.eq.active().clone());
    let revision = owner.queue.lock().unwrap().revision();
    let at = owner.state.position_frames.load(Relaxed);
    let mut painter = SurfaceOverlayRenderer::new("monospace");
    let padding = rack.padding;
    rack.padding = RACK_PADDING;
    for width in [NATIVE_MIN_WIDTH, 586, 640, 688, 719] {
        rack.scene(Viewport {
            width,
            height: 2124,
            columns: (width / 8) as u16,
            rows: 132,
            generation: 1,
        });
        let surface = rack.surface.as_ref().expect("native compact rack");
        assert!(!surface
            .hits
            .iter()
            .any(|h| matches!(h.action.as_str(), "help" | "theme-next")));
        let (_, top, height) = rack.modules.last().unwrap();
        assert_eq!(*top + i32::from(*height), rack.rack_height());
        surface.validate()?;
        assert_eq!(surface.width as u32, width - 2 * u32::from(RACK_PADDING));
        for name in [
            "shuffle",
            "repeat",
            "crossfade",
            "volume",
            "eq-preamp",
            "eq-save-current",
            "fold:playlist",
        ] {
            let hit = surface
                .hits
                .iter()
                .find(|h| h.action == name)
                .unwrap_or_else(|| panic!("missing {name} at {width}"));
            let r = hit.rect;
            let center = [
                u32::from(r.x + r.width / 2 + rack.inset),
                u32::from(r.y + r.height / 2 + rack.inset),
            ];
            let hover = rack
                .hover_at_window(center, PhysicalSize::new(width, 2124))
                .unwrap();
            assert_eq!(
                hover.icon,
                match name {
                    "volume" => CursorIcon::EwResize,
                    "eq-preamp" => CursorIcon::Text,
                    _ => CursorIcon::Pointer,
                }
            );
            assert!(
                r.width > 0
                    && surface
                        .hit(r.x + r.width / 2, r.y + r.height / 2)
                        .is_some_and(|h| h.action == name),
                "{name} at {width}"
            );
        }
    }
    rack.padding = padding;
    for scale in [1u32, 2] {
        let v = Viewport {
            width: 820 * scale,
            height: 1600 * scale,
            columns: 82,
            rows: 80,
            generation: scale.into(),
        };
        rack.scene(v);
        let original = rack.modules.clone();
        assert_eq!(original.len(), 4);
        let strip = rack.player_strip(&mut Clock::default(), false)?;
        strip.validate()?;
        assert_eq!(u32::from(strip.height), 230 * scale);
        let base = RgbaImage::new(strip.width.into(), strip.height.into());
        let image = painter.render(&base, &strip)?;
        let full = painter.render(
            &RgbaImage::new(v.width, v.height),
            rack.surface.as_ref().unwrap(),
        )?;
        assert!(
            image
                .enumerate_pixels()
                .all(|(x, y, p)| full.get_pixel(x, y) == p),
            "player-only update differs from the full stack"
        );
        let toggle = |rack: &mut Rack<'_>, name: &str| {
            let s = rack.surface.as_ref().unwrap();
            let button = if name == "player" {
                "close:app".to_owned()
            } else {
                format!("close:{name}")
            };
            let r = s.hits.iter().find(|h| h.action == button).unwrap().rect;
            assert_eq!((r.width, r.height), (32 * scale as u16, 32 * scale as u16));
            let settings = s
                .hits
                .iter()
                .find(|h| h.action.starts_with("settings") && h.rect.y == r.y)
                .unwrap()
                .rect;
            assert_eq!(settings.height, r.height);
            assert!(settings.x + settings.width < r.x);
            assert!(
                s.nodes.iter().any(|node| matches!(node,
                    Primitive::Path { rect, color: ink, .. }
                        if ink == "#ff8996" && rect.x + rect.width / 2 == r.x + r.width / 2
                            && rect.y + rect.height / 2 == r.y + r.height / 2
                )),
                "{name} close glyph"
            );
            let r = {
                let title = format!("fold:{name}");
                s.hits.iter().find(|h| h.action == title).unwrap().rect
            };
            let pixel = Some([u32::from(r.x + r.width / 2), u32::from(r.y + r.height / 2)]);
            let was = rack.folded.contains(name);
            rack.input(Input::Pointer {
                action: "down".into(),
                button: 0,
                x: 0,
                y: 0,
                pixel,
                modifiers: 0,
            });
            rack.input(Input::Pointer {
                action: "up".into(),
                button: 0,
                x: 0,
                y: 0,
                pixel,
                modifiers: 0,
            });
            assert_ne!(rack.folded.contains(name), was, "{name}");
            rack.scene(v);
            rack.surface.as_ref().unwrap().validate().unwrap();
        };
        // A -> B, then fold the remaining titles and restore independently.
        toggle(rack, "album");
        toggle(rack, "activity");
        assert_eq!(rack.modules[1].2, 38);
        assert_eq!(rack.modules[2].2, 38);
        assert_eq!(rack.modules[0].2, EQ_HEIGHT);
        assert!(rack.modules[3].2 > original[3].2);
        for name in ["playlist", "eq"] {
            toggle(rack, name)
        }
        assert_eq!(rack.modules[0].1, original[0].1);
        assert!(rack.modules.iter().all(|m| m.2 == 38));
        assert_eq!(
            u32::from(rack.player_strip(&mut Clock::default(), false)?.height),
            230 * scale
        );
        for name in ["activity", "eq", "playlist", "album"] {
            toggle(rack, name)
        }
        assert_eq!(rack.modules, original);
        assert!(rack.folded.is_empty());
        assert!(!strip.hits.iter().any(|h| h.action == "fold:player"));
        rack.action("fold:player", 0, 0);
        {
            rack.input(Input::Key {
                code: "char:1".into(),
                modifiers: KeyModifiers::ALT.bits(),
            });
            rack.scene(v);
            assert!(!rack.folded.contains("player"));
        }
        let snap = rack.snapshot();
        owner.state.position_frames.store(at + 4410, Relaxed);
        assert!(
            rack.snapshot() == snap,
            "meter ticks must leave the static stack intact"
        );
        owner.state.position_frames.store(at, Relaxed);
        assert!(Arc::ptr_eq(&owner, &rack.app.player));
        assert_eq!(rack.app.queue.cursor, cursor);
        assert_eq!(owner.state.position_frames.load(Relaxed), at);
        assert_eq!(owner.state.state(), PlayState::Playing);
        assert_eq!(owner.queue.lock().unwrap().revision(), revision);
        assert_eq!((rack.app.eq.enabled, rack.app.eq.active().clone()), eq);
    }
    rack.desktop = false;
    rack.reference_colors = true;
    rack.app.look.theme = prior;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_keeps_the_rack_surface_clear_and_reserves_controls() {
        let colors = crate::embed::skin::colors(&crate::embed::skin::REFERENCE_PALETTE);
        for width in [480, 650, 675, 760] {
            for perfect in [false, true] {
                for name in [
                    "Output · local",
                    "Studio USB interface · Headphone output · 24-bit / 96 kHz",
                ] {
                    let mut header = Surface::new(width, 38, "#25292c".into());
                    channel_header(&mut header, name, perfect, &colors);
                    for scale in [1, 2] {
                        let s = header.clone().at_density(scale).unwrap();
                        s.validate().unwrap();
                        let mut signals = 0;
                        for node in &s.nodes {
                            let r = node.rect();
                            assert!(r.x + r.width <= (width - 194) * scale);
                            match node {
                                Primitive::Text { text, .. } if text == "bit-perfect" => {
                                    signals += 1
                                }
                                Primitive::Fill { .. } => assert_eq!(r.width, 5 * scale),
                                _ => {}
                            }
                        }
                        assert_eq!(signals, usize::from(perfect));
                        let base = RgbaImage::from_pixel(
                            s.width.into(),
                            s.height.into(),
                            starcore::image::Rgba([37, 41, 44, 255]),
                        );
                        let rendered = SurfaceOverlayRenderer::new("monospace")
                            .render(&base, &s)
                            .unwrap();
                        assert_eq!(rendered.get_pixel(10, 10), base.get_pixel(10, 10));
                        assert!(rendered
                            .pixels()
                            .any(|pixel| pixel.0 == [255, 149, 214, 255]));
                    }
                }
            }
        }
    }

    #[test]
    fn keycaps_keep_pointer_feedback_without_a_second_hover_box() {
        for action in [
            "previous",
            "play",
            "pause",
            "stop",
            "next",
            "shuffle",
            "repeat",
            "crossfade",
        ] {
            let mut surface = Surface::new(80, 40, "#16181a".into());
            surface.hits.push(HitRegion {
                rect: R::new(0, 0, 80, 40),
                action: action.into(),
            });
            let hover = hover_at(&surface, 20, 10).unwrap();
            assert_eq!(hover.icon, CursorIcon::Pointer);
            let mut image = RgbaImage::new(80, 40);
            hover.paint(&mut image, 0, [120, 200, 240]);
            assert!(image.as_raw().iter().all(|&byte| byte == 0), "{action}");
        }
    }

    #[test]
    fn hover_respects_layering_and_stays_inside_the_target() {
        let mut s = Surface::new(100, 100, "#16181a".into());
        for (action, rect) in [
            ("focus:eq", R::new(0, 0, 100, 100)),
            ("fold:eq", R::new(0, 0, 100, 32)),
            ("settings:eq", R::new(60, 0, 40, 32)),
            ("eq-plot", R::new(0, 40, 90, 50)),
            ("eq-band:1", R::new(10, 60, 16, 16)),
        ] {
            s.hits.push(HitRegion {
                rect,
                action: action.into(),
            });
        }
        assert_eq!(hover_at(&s, 40, 10).unwrap().rect.width, 60);
        assert_eq!(hover_at(&s, 80, 10).unwrap().icon, CursorIcon::Pointer);
        assert!(hover_at(&s, 90, 95).is_none());
        assert!(hover_at(&s, 45, 55).is_none());
        let h = hover_at(&s, 12, 64).unwrap();
        assert_eq!(h.icon, CursorIcon::Grab);
        let mut frame = RgbaImage::from_pixel(100, 100, starcore::image::Rgba([0, 0, 0, 255]));
        h.paint(&mut frame, 8, [120, 200, 240]);
        assert_eq!(frame.get_pixel(17, 68)[0], 0);
        assert!(frame.get_pixel(18, 68)[0] > frame.get_pixel(19, 69)[0]);
        assert!(frame.get_pixel(19, 69)[0] > 0);
        assert_eq!(frame.get_pixel(34, 68)[0], 0);
    }

    #[test]
    fn compact_rack_preserves_geometry_and_scales_input() {
        let size = PhysicalSize::new;
        for (window, canvas) in [
            (size(729, 2084), size(729, 2084)),
            (size(720, 360), size(720, 360)),
            (size(586, 2124), size(586, 2124)),
            (size(576, 900), size(576, 900)),
            (size(575, 900), size(576, 902)),
            (size(400, 250), size(576, 360)),
            (size(800, 300), size(960, 360)),
            (size(1, 1), size(576, 360)),
        ] {
            assert_eq!(rack_size(window), canvas);
        }
        assert_eq!(rack_pixel(200, 400, 720), 360);
        assert_eq!(rack_pixel(125, 250, 450), 225);
        assert!(rack_pixel(u32::MAX, 400, 720) < 720);
    }

    #[test]
    fn interpolation_stops_at_stall_pause_seek_and_reduced_motion() {
        let t = Instant::now();
        let mut c = Clock::default();
        assert_eq!(c.sample(3., t, true), 3.);
        assert_eq!(c.sample(3., t + Duration::from_millis(50), true), 3.05);
        assert_eq!(c.sample(3., t + Duration::from_secs(2), true), 3.12);
        assert_eq!(c.sample(1., t, true), 1.);
        assert_eq!(c.sample(1., t + Duration::from_millis(50), false), 1.);
        assert_eq!(c.sample(1., t + Duration::from_secs(1), true), 1.);
    }
}

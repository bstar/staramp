//! Refresh a selected system palette without touching playback or saved settings.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{base16, color::Rgb, system, Theme};
use starcore::theme::{Resolve, ThemeFile};

#[derive(PartialEq, Eq)]
enum Snapshot {
    /// A base16 palette from Stylix, Omarchy or COSMIC.
    Palette {
        name: Option<String>,
        colors: BTreeMap<String, Rgb>,
        dark: bool,
    },
    /// A STAR/WM desktop's own theme, by id: taken whole, chrome and all.
    Desktop(String),
}

#[derive(Default)]
pub struct SystemThemeWatch {
    last_check: Option<Instant>,
    snapshot: Option<Snapshot>,
}

impl SystemThemeWatch {
    pub fn poll(&mut self, selected: &str, now: Instant) -> Option<Theme> {
        if !selected.eq_ignore_ascii_case("system") && !selected.eq_ignore_ascii_case("auto") {
            self.last_check = None;
            self.snapshot = None;
            return None;
        }
        if self
            .last_check
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return None;
        }
        self.last_check = Some(now);
        if let Some(desktop) = starcore::theme::desktop::current() {
            return self.update_desktop(&desktop.theme);
        }
        self.update(system::detect().0, system::prefers_dark())
    }

    fn update_desktop(&mut self, id: &str) -> Option<Theme> {
        let snapshot = Snapshot::Desktop(id.to_owned());
        if self.snapshot.as_ref() == Some(&snapshot) {
            return None;
        }
        let theme = super::builtin::load(id)?;
        self.snapshot = Some(snapshot);
        Some(theme)
    }

    fn update(&mut self, scheme: Option<base16::Base16Scheme>, dark: bool) -> Option<Theme> {
        // Keep the last usable palette while a source is missing or being replaced.
        let scheme = scheme.filter(base16::Base16Scheme::is_complete)?;
        let snapshot = Snapshot::Palette {
            name: scheme.name.clone(),
            colors: scheme.colors.clone(),
            dark,
        };
        if self.snapshot.as_ref() == Some(&snapshot) {
            return None;
        }
        let source = base16::to_theme_toml(&scheme, "system", if dark { "dark" } else { "light" });
        let file = ThemeFile::parse(&source).ok()?;
        let theme = Theme::resolve(&file);
        self.snapshot = Some(snapshot);
        Some(theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette(background: &str) -> base16::Base16Scheme {
        let mut source = (0..16)
            .map(|n| format!("base{n:02X}: \"#a9b665\"\n"))
            .collect::<String>();
        source.push_str(&format!("base00: \"{background}\"\nbase05: \"#d4be98\"\n"));
        base16::parse(&source)
    }

    #[test]
    fn playtronics_uses_dark_panel_slate_and_keeps_the_original_eq_plot() {
        let mut watch = SystemThemeWatch::default();
        let mut scheme = palette("#16181a");
        scheme.name = Some("Playtronics".into());
        let slate = Rgb::new(30, 33, 36);
        scheme.colors.insert("base01".into(), slate);
        let theme = watch.update(Some(scheme.clone()), true).unwrap();
        assert_eq!(theme.bg, slate);
        assert_eq!(theme.panel_bg, slate);
        assert!(theme.header_bg.luminance() > slate.luminance());
        assert!(theme.row_selected_bg.luminance() > theme.header_bg.luminance());
        assert_eq!(theme.eq_plot_bg, Some(Rgb::new(22, 24, 26).darken(0.06)));
        scheme.name = Some("Other".into());
        let other = watch.update(Some(scheme), true).unwrap();
        assert_eq!(other.bg, Rgb::new(22, 24, 26));
        assert!(other.eq_plot_bg.is_none());
    }

    #[test]
    fn playtronics_leds_get_brighter_without_changing_the_ui_spectrum() {
        let mut watch = SystemThemeWatch::default();
        let mut scheme = palette("#16181a");
        scheme.name = Some("Playtronics".into());
        let violet = Rgb::new(185, 160, 255);
        let rose = Rgb::new(255, 147, 172);
        // Exercise the actual Playtronics transitions, including amber to rose.
        for (key, color) in [
            ("base08", rose),
            ("base09", Rgb::new(255, 195, 153)),
            ("base0a", Rgb::new(255, 193, 108)),
            ("base0b", Rgb::new(99, 217, 176)),
            ("base0c", Rgb::new(131, 220, 213)),
            ("base0d", Rgb::new(132, 214, 255)),
            ("base0e", violet),
        ] {
            scheme.colors.insert(key.into(), color);
        }
        let theme = watch.update(Some(scheme.clone()), true).unwrap();
        let leds = theme.led_ramp.unwrap();
        let ui = theme.spectrum.unwrap();
        assert_eq!((ui[0], ui[15]), (violet, rose));
        assert!(leds[0].luminance() < violet.luminance());
        assert!(leds[15].luminance() > rose.luminance());
        assert!(leds.windows(2).all(|w| w[0].luminance() < w[1].luminance()));
        assert_eq!(theme.vis_ramp[15], theme.fg);
        scheme.name = Some("Other".into());
        assert!(watch.update(Some(scheme), true).unwrap().led_ramp.is_none());
    }

    #[test]
    fn a_changed_system_palette_updates_the_player_colors() {
        let mut watch = SystemThemeWatch::default();
        let first = watch.update(Some(palette("#282828")), true).unwrap();
        assert!(watch.update(Some(palette("#282828")), true).is_none());
        let changed = watch.update(Some(palette("#1f1f28")), true).unwrap();
        assert_ne!(first.bg, changed.bg);
        assert_eq!(changed.bg, Rgb::new(31, 31, 40));
        assert!(watch.update(Some(palette("#1f1f28")), true).is_none());
    }

    #[test]
    fn missing_or_partial_sources_keep_the_last_good_palette() {
        let mut watch = SystemThemeWatch::default();
        watch.update(Some(palette("#282828")), true).unwrap();
        assert!(watch.update(None, true).is_none());
        assert!(watch
            .update(Some(base16::parse("base00: '#111111'")), true)
            .is_none());
        assert!(watch.update(Some(palette("#282828")), true).is_none());
        assert!(watch.update(Some(palette("#1f1f28")), true).is_some());
    }

    #[test]
    fn a_desktop_theme_is_taken_whole_and_followed() {
        let mut watch = SystemThemeWatch::default();
        let warp = watch.update_desktop("os2-warp").unwrap();
        assert_eq!(warp.id, "os2-warp", "the builtin, not a base16 copy");
        assert!(watch.update_desktop("os2-warp").is_none());
        assert_eq!(watch.update_desktop("nextstep").unwrap().id, "nextstep");
        // Off the desktop, a palette takes over again.
        assert!(watch.update(Some(palette("#282828")), true).is_some());
        assert!(
            watch.update_desktop("amiga").is_none(),
            "no such theme: keep the last"
        );
    }

    #[test]
    fn explicit_themes_stop_following_the_system() {
        let mut watch = SystemThemeWatch::default();
        watch.update(Some(palette("#282828")), true).unwrap();
        assert!(watch.poll("nord", Instant::now()).is_none());
        assert!(watch.snapshot.is_none());
        assert!(watch.update(Some(palette("#282828")), true).is_some());
    }

    #[test]
    fn system_polling_is_throttled() {
        let now = Instant::now();
        let mut watch = SystemThemeWatch {
            last_check: Some(now),
            ..Default::default()
        };
        assert!(watch
            .poll("system", now + Duration::from_millis(500))
            .is_none());
        assert_eq!(watch.last_check, Some(now));
    }
}

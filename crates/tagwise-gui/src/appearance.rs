use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Window};
use serde::{Deserialize, Serialize};

pub const PREFERENCES_KEY: &str = "desktop_appearance";

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const CHOICES: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "Follow system",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    fn mode(self, window: &Window) -> ThemeMode {
        match self {
            Self::System => window.appearance().into(),
            Self::Light => ThemeMode::Light,
            Self::Dark => ThemeMode::Dark,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Palette {
    #[default]
    Default,
    Ayu,
    Catppuccin,
}

impl Palette {
    pub const CHOICES: [Self; 3] = [Self::Default, Self::Ayu, Self::Catppuccin];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Ayu => "Ayu",
            Self::Catppuccin => "Catppuccin",
        }
    }

    fn theme_names(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Default => None,
            Self::Ayu => Some(("Ayu Light", "Ayu Dark")),
            Self::Catppuccin => Some(("Catppuccin Latte", "Catppuccin Mocha")),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ThemePreferences {
    pub appearance: Appearance,
    pub palette: Palette,
}

impl ThemePreferences {
    pub fn apply(self, window: &Window, cx: &mut App) {
        let registry = ThemeRegistry::global(cx);
        let (light, dark) = self
            .palette
            .theme_names()
            .and_then(|(light, dark)| {
                registry
                    .themes()
                    .get(light)
                    .zip(registry.themes().get(dark))
            })
            .unwrap_or_else(|| {
                (
                    registry.default_light_theme(),
                    registry.default_dark_theme(),
                )
            });
        let (light, dark) = (light.clone(), dark.clone());
        let mode = self.appearance.mode(window);
        Theme::update(cx, |theme| {
            theme.apply_config(if mode.is_dark() { &dark } else { &light });
            theme.light_theme = light;
            theme.dark_theme = dark;
        });
    }

    pub fn system_changed(self, window: &Window, cx: &mut App) {
        if self.appearance == Appearance::System {
            let mode = self.appearance.mode(window);
            if Theme::global(cx).mode != mode {
                Theme::change(mode, None, cx);
            }
        }
    }
}

pub fn register_palettes(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    for content in [
        include_str!("../themes/ayu.json"),
        include_str!("../themes/catppuccin.json"),
    ] {
        registry
            .load_themes_from_str(content)
            .expect("bundled GPUI Kit theme");
    }
}

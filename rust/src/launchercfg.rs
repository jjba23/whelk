// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The launcher configuration WheLK reads from Scheme and hands to Flit.
//!
//! The launcher program owns its card, modes and ranking.  The shell owns the
//! settings language, so it reads `(launcher-settings ...)` and the first bar's
//! palette, and writes them into the snapshot Flit loads.  Only the geometry and
//! the skin cross the boundary; the overlay itself belongs to the other process.

use crate::bar::BarSettings;

/// The launcher's modes, in the order its key map lists them.  Flit owns the
/// search; the shell owns the preference fields that name a mode, so the list
/// travels with the settings contract.
pub const MODES: [&str; 10] = [
    "app",
    "window",
    "run",
    "calc",
    "file",
    "web",
    "ssh",
    "quit",
    "clipboard",
    "menuitem",
];

/// The key that selects each mode before the user changes one.  `app` has no
/// prefix: it is what is left when nothing else is typed.
pub const DEFAULT_PREFIXES: [&str; 10] = ["", "@", ">", "=", "/", "?", "%", "!", ";", ":"];

/// Whether `mode` is one the launcher knows.
pub fn is_mode(mode: &str) -> bool {
    MODES.contains(&mode)
}

/// The configured key for `mode`: the built-in one until a preference replaces
/// it.
pub fn default_prefix(mode: &str) -> &'static str {
    MODES
        .iter()
        .position(|candidate| *candidate == mode)
        .map(|index| DEFAULT_PREFIXES[index])
        .unwrap_or("")
}

/// The card's geometry, as `(launcher-settings ...)` described it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherSettings {
    pub width: i32,
    pub height: i32,
    pub icon_size: i32,
    pub font_scale: i32,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            width: 660,
            height: 640,
            icon_size: 24,
            font_scale: 100,
        }
    }
}

/// The palette and material the first bar gives the launcher card.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LauncherStyle {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub accent: Option<String>,
    pub border_color: Option<String>,
    pub radius: i32,
    pub opacity: f64,
    pub blur: i32,
    pub shine: f64,
    pub reflection: f64,
    pub flare: f64,
    pub font: Option<String>,
    pub font_size: Option<String>,
    pub icon_font: Option<String>,
    pub css: Option<String>,
    pub settings: LauncherSettings,
}

impl LauncherStyle {
    pub fn with_settings(mut self, settings: LauncherSettings) -> Self {
        self.settings = settings;

        self
    }

    /// The launcher's skin as the bar shape Flit renders it with, so the card
    /// and the bar use one stylesheet generator.
    pub fn bar(&self) -> BarSettings {
        BarSettings {
            foreground: self.foreground.clone(),
            background: self.background.clone(),
            accent: self.accent.clone(),
            border_color: self.border_color.clone(),
            // A launcher card is a card: the bar's own radius is for a strip,
            // and a radius under 16 turns the card back into a rectangle.
            radius: self.radius.max(16),
            opacity: self.opacity,
            blur: self.blur,
            shine: self.shine,
            reflection: self.reflection,
            flare: self.flare,
            font: self.font.clone(),
            font_size: self.font_size.clone(),
            icon_font: self.icon_font.clone(),
            css: self.css.clone(),
            ..BarSettings::default()
        }
    }
}

/// The first bar's palette, with the launcher's own geometry.
pub fn launcher_style(bar: &BarSettings, settings: LauncherSettings) -> LauncherStyle {
    LauncherStyle {
        foreground: bar.foreground.clone(),
        background: bar.background.clone(),
        accent: bar.accent.clone(),
        border_color: bar.border_color.clone(),
        radius: bar.radius,
        opacity: bar.opacity,
        blur: bar.blur,
        shine: bar.shine,
        reflection: bar.reflection,
        flare: bar.flare,
        font: bar.font.clone(),
        font_size: bar.font_size.clone(),
        icon_font: bar.icon_font.clone(),
        css: bar.css.clone(),
        settings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launcher_takes_the_bar_palette_and_its_own_geometry() {
        let bar = BarSettings {
            foreground: Some("#fff".to_owned()),
            radius: 4,
            ..BarSettings::default()
        };
        let style = launcher_style(&bar, LauncherSettings::default());

        assert_eq!(style.foreground.as_deref(), Some("#fff"));
        assert_eq!(style.settings.width, 660);
        // A card keeps a card's corner even when the bar is square.
        assert_eq!(style.bar().radius, 16);
    }
}

// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The desktop-card configuration WheLK reads from Scheme and hands to Bibelot.
//!
//! Only the placement contract lives here: a card's kind, where it goes and how
//! big it is.  The card itself -- its readings, its widgets, its drag state --
//! belongs to the Bibelot program, which receives this shape as JSON over the
//! bus.  Keeping the type here means the settings language can describe a card
//! without WheLK linking the card engine.

use crate::bar::{ModuleSpec, SchemeValue};

/// The smallest a card may be, in either direction.
pub const MIN_SIZE: i32 = 100;

/// The grid a dragged card snaps to.
pub const GRID: i32 = 8;

/// Where a card without a configured position starts.
pub const DEFAULT_X: i32 = 48;
pub const DEFAULT_Y: i32 = 64;

/// The three card families.  A card's family scales the size its kind takes by
/// default, which is how a settings file says "the big weather card" without
/// writing pixels that then have to be maintained by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SizeFamily {
    Small,
    #[default]
    Medium,
    Large,
}

impl SizeFamily {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "small" => Some(Self::Small),
            "medium" => Some(Self::Medium),
            "large" => Some(Self::Large),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    /// The multiplier a family applies to its kind's standard size.
    pub fn scale(self) -> f64 {
        match self {
            Self::Small => 0.75,
            Self::Medium => 1.0,
            Self::Large => 1.5,
        }
    }
}

fn snapped(value: i32) -> i32 {
    let steps = (f64::from(value) / f64::from(GRID)).round() as i32;

    (steps * GRID).max(MIN_SIZE)
}

/// A card's size in FAMILY: its kind's standard size scaled, snapped to the
/// grid and never smaller than [`MIN_SIZE`].
pub fn family_size(standard: (i32, i32), family: SizeFamily) -> (i32, i32) {
    // Medium is the kind's own size, untouched: snapping it would move every
    // card anyone already placed, for no gain.  The other two families are new
    // sizes, so they land on the grid a drag snaps to.
    if family == SizeFamily::Medium {
        return (standard.0.max(MIN_SIZE), standard.1.max(MIN_SIZE));
    }

    let scale = family.scale();

    (
        snapped((f64::from(standard.0) * scale).round() as i32),
        snapped((f64::from(standard.1) * scale).round() as i32),
    )
}

/// Where a card is pinned.  A pinned card keeps its distance from its edges
/// when the output is a different size, which is what a card in a corner is
/// for: `top-right` at 24 pixels is 24 pixels from the right on any screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    #[default]
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "top-left" => Some(Self::TopLeft),
            "top" => Some(Self::Top),
            "top-right" => Some(Self::TopRight),
            "left" => Some(Self::Left),
            "center" | "centre" => Some(Self::Center),
            "right" => Some(Self::Right),
            "bottom-left" => Some(Self::BottomLeft),
            "bottom" => Some(Self::Bottom),
            "bottom-right" => Some(Self::BottomRight),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::Top => "top",
            Self::TopRight => "top-right",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::Bottom => "bottom",
            Self::BottomRight => "bottom-right",
        }
    }
}

/// One of the card kinds the widget engine knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    Clock,
    Calendar,
    Weather,
    Battery,
    Notes,
    Reminders,
    WorldClock,
    Stocks,
    NowPlaying,
    Visualizer,
    Media,
    Photos,
    Files,
    News,
    System,
    Custom,
}

impl WidgetKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "clock" => Some(Self::Clock),
            "calendar" => Some(Self::Calendar),
            "weather" => Some(Self::Weather),
            "battery" => Some(Self::Battery),
            "notes" => Some(Self::Notes),
            "reminders" => Some(Self::Reminders),
            "world-clock" => Some(Self::WorldClock),
            "stocks" => Some(Self::Stocks),
            "now-playing" | "music" => Some(Self::NowPlaying),
            "visualizer" | "spectrum" => Some(Self::Visualizer),
            "media" | "media-controls" => Some(Self::Media),
            "photos" => Some(Self::Photos),
            "files" => Some(Self::Files),
            "news" => Some(Self::News),
            "system" => Some(Self::System),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Calendar => "calendar",
            Self::Weather => "weather",
            Self::Battery => "battery",
            Self::Notes => "notes",
            Self::Reminders => "reminders",
            Self::WorldClock => "world-clock",
            Self::Stocks => "stocks",
            Self::NowPlaying => "now-playing",
            Self::Visualizer => "visualizer",
            Self::Media => "media",
            Self::Photos => "photos",
            Self::Files => "files",
            Self::News => "news",
            Self::System => "system",
            Self::Custom => "custom",
        }
    }

    /// The standard size this kind's card gets, from `%widget-sizes` in
    /// `(whelk state)`.  A kind of the configuration's own gets the generic
    /// card size.
    pub fn standard_size(self) -> (i32, i32) {
        match self {
            Self::Clock => (220, 240),
            Self::Calendar => (340, 330),
            Self::Weather => (340, 220),
            Self::Battery => (240, 180),
            Self::Notes => (340, 260),
            Self::Reminders => (340, 300),
            Self::WorldClock => (260, 260),
            Self::Stocks => (340, 280),
            Self::NowPlaying => (340, 220),
            Self::Visualizer => (360, 220),
            Self::Media => (360, 260),
            Self::Photos => (280, 260),
            Self::Files => (320, 260),
            Self::News => (340, 300),
            Self::System => (280, 280),
            Self::Custom => (320, 220),
        }
    }

    /// The size this kind takes in FAMILY.
    pub fn family_size(self, family: SizeFamily) -> (i32, i32) {
        family_size(self.standard_size(), family)
    }

    /// The heading a card of this kind wears when the settings file names none.
    pub fn default_title(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Calendar => "Calendar",
            Self::Weather => "Weather",
            Self::Battery => "Batteries",
            Self::Notes => "Notes",
            Self::Reminders => "Reminders",
            Self::WorldClock => "World Clock",
            Self::Stocks => "Stocks",
            Self::NowPlaying => "Now Playing",
            Self::Visualizer => "Visualizer",
            Self::Media => "Media",
            Self::Photos => "Photos",
            Self::Files => "Files",
            Self::News => "News",
            Self::System => "System",
            Self::Custom => "Widget",
        }
    }
}

/// One floating card, as the settings file described it.
#[derive(Debug, Clone, PartialEq)]
pub struct WidgetConfig {
    /// The kind and its options, the same shape a bar module has.
    pub spec: ModuleSpec,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// `"default"` or a connector name such as `"DP-1"`.
    pub monitor: String,
    /// The family the card belongs to: what a bare size is derived from.
    pub size: SizeFamily,
    /// The edge the card is pinned to.
    pub anchor: Anchor,
}

impl WidgetConfig {
    /// Apply the `(desktop-widget ...)` defaults: kind sizes when the settings
    /// file gave none, a non-negative origin, a card at least [`MIN_SIZE`] in
    /// each direction, and `"default"` for a monitor nobody named.
    pub fn new(
        spec: ModuleSpec,
        x: i32,
        y: i32,
        width: Option<i32>,
        height: Option<i32>,
        monitor: &str,
    ) -> Self {
        let kind = WidgetKind::from_name(&spec.kind);
        let (standard_width, standard_height) =
            kind.map(WidgetKind::standard_size).unwrap_or((320, 220));

        Self {
            spec,
            x: x.max(0),
            y: y.max(0),
            width: width.unwrap_or(standard_width).max(MIN_SIZE),
            height: height.unwrap_or(standard_height).max(MIN_SIZE),
            monitor: if monitor.is_empty() {
                "default".to_owned()
            } else {
                monitor.to_owned()
            },
            size: SizeFamily::Medium,
            anchor: Anchor::TopLeft,
        }
    }

    /// The card's size in FAMILY, for a builder that asks before it has pixels.
    pub fn in_family(mut self, family: SizeFamily) -> Self {
        if let Some(kind) = WidgetKind::from_name(&self.spec.kind) {
            let (width, height) = kind.family_size(family);

            self.width = width;
            self.height = height;
        }

        self.size = family;

        self
    }

    /// The card pinned to ANCHOR.
    pub fn anchored(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;

        self
    }

    /// Read one `shell-widgets->alists` row.
    pub fn from_alist(entries: &[(String, SchemeValue)]) -> Option<Self> {
        let mut kind = None;
        let mut x = DEFAULT_X;
        let mut y = DEFAULT_Y;
        let mut width = None;
        let mut height = None;
        let mut monitor = "default".to_owned();
        let mut size = SizeFamily::Medium;
        let mut anchor = Anchor::TopLeft;
        let mut options = std::collections::BTreeMap::new();

        for (key, value) in entries {
            match key.as_str() {
                "kind" => kind = value_text(value),
                "x" => x = value_int(value).unwrap_or(x),
                "y" => y = value_int(value).unwrap_or(y),
                "width" => width = value_int(value),
                "height" => height = value_int(value),
                "monitor" => monitor = value_text(value).unwrap_or(monitor),
                "size" => {
                    size = value_text(value)
                        .as_deref()
                        .and_then(SizeFamily::from_name)
                        .unwrap_or(SizeFamily::Medium);
                }
                "anchor" => {
                    anchor = value_text(value)
                        .as_deref()
                        .and_then(Anchor::from_name)
                        .unwrap_or(Anchor::TopLeft);
                }
                "options" => {
                    if let SchemeValue::Alist(values) = value {
                        options = values.iter().cloned().collect();
                    }
                }
                _ => {}
            }
        }

        let mut card = Self::new(
            ModuleSpec {
                kind: kind?,
                options,
            },
            x,
            y,
            width,
            height,
            &monitor,
        );

        // A family only decides the size nobody wrote down: an explicit width
        // or height is the configuration's word.
        if width.is_none() && height.is_none() {
            card = card.in_family(size);
        } else {
            card.size = size;
        }

        Some(card.anchored(anchor))
    }

    pub fn kind(&self) -> Option<WidgetKind> {
        WidgetKind::from_name(&self.spec.kind)
    }

    /// The card's heading: its configured title, or its kind's own.
    pub fn title(&self) -> String {
        self.spec
            .text("title")
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| {
                self.kind()
                    .map(WidgetKind::default_title)
                    .unwrap_or("Widget")
                    .to_owned()
            })
    }
}

fn value_text(value: &SchemeValue) -> Option<String> {
    match value {
        SchemeValue::Text(text) | SchemeValue::Symbol(text) => Some(text.clone()),
        _ => None,
    }
}

fn value_int(value: &SchemeValue) -> Option<i32> {
    match value {
        SchemeValue::Integer(number) => i32::try_from(*number).ok(),
        SchemeValue::Number(number) if number.fract() == 0.0 => Some(*number as i32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: &str) -> ModuleSpec {
        ModuleSpec {
            kind: kind.to_owned(),
            options: Default::default(),
        }
    }

    #[test]
    fn a_card_without_a_size_takes_its_kind_size() {
        let card = WidgetConfig::new(spec("weather"), 10, 20, None, None, "");

        assert_eq!((card.width, card.height), (340, 220));
        assert_eq!(card.monitor, "default");
        assert_eq!(card.anchor, Anchor::TopLeft);
    }

    #[test]
    fn a_family_scales_only_the_size_nobody_wrote() {
        let small =
            WidgetConfig::new(spec("clock"), 0, 0, None, None, "DP-1").in_family(SizeFamily::Small);

        // 220x240 scaled by 0.75 is 165x180, snapped to the eight-pixel grid.
        assert_eq!((small.width, small.height), (168, 184));

        let explicit = WidgetConfig::new(spec("clock"), 0, 0, Some(400), Some(300), "DP-1");

        assert_eq!((explicit.width, explicit.height), (400, 300));
    }

    #[test]
    fn an_alist_row_reads_placement_and_options() {
        let entries = vec![
            ("kind".to_owned(), SchemeValue::Text("weather".to_owned())),
            ("x".to_owned(), SchemeValue::Integer(64)),
            (
                "anchor".to_owned(),
                SchemeValue::Symbol("bottom-right".to_owned()),
            ),
            (
                "options".to_owned(),
                SchemeValue::Alist(vec![(
                    "cities".to_owned(),
                    SchemeValue::Text("Berlin".to_owned()),
                )]),
            ),
        ];
        let card = WidgetConfig::from_alist(&entries).expect("a card");

        assert_eq!(card.x, 64);
        assert_eq!(card.y, DEFAULT_Y);
        assert_eq!(card.anchor, Anchor::BottomRight);
        assert_eq!(card.spec.options.len(), 1);
        assert_eq!(card.width, 340);
    }

    #[test]
    fn a_row_without_a_kind_is_not_a_card() {
        assert!(WidgetConfig::from_alist(&[]).is_none());
    }

    #[test]
    fn every_kind_round_trips_through_its_name() {
        for kind in [
            WidgetKind::Clock,
            WidgetKind::Calendar,
            WidgetKind::Weather,
            WidgetKind::Battery,
            WidgetKind::Notes,
            WidgetKind::Reminders,
            WidgetKind::WorldClock,
            WidgetKind::Stocks,
            WidgetKind::NowPlaying,
            WidgetKind::Visualizer,
            WidgetKind::Media,
            WidgetKind::Photos,
            WidgetKind::Files,
            WidgetKind::News,
            WidgetKind::System,
            WidgetKind::Custom,
        ] {
            assert_eq!(WidgetKind::from_name(kind.name()), Some(kind));
        }
    }
}

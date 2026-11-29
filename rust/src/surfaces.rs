// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The surfaces WheLK does not draw.
//!
//! The bar (Sill), the launcher (Flit) and the desktop cards (Bibelot) are
//! separate programs with their own projects, their own releases and their own
//! lifecycles.  WheLK still owns the one thing they all need: the evaluated
//! settings.  This module turns a loaded configuration into the three snapshots
//! in the runtime directory, starts each program beside the control bus, and
//! tells the running ones when a snapshot changed.
//!
//! Nothing here links a surface crate.  The contract is the JSON in
//! `docs/ipc.org`: a program is given `--bus SOCKET --settings FILE`, reads the
//! snapshot once, and from then on hears `config-changed` on the bus and asks
//! the shell for the services it cannot own (the clipboard, the focused
//! application's menus, a shell action).
//!
//! A surface that is not installed is not an error.  The shell logs where it
//! looked once and keeps running; every other surface and every shell-owned
//! pane is unaffected.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::bar::{BarSettings, ModuleSpec, SchemeValue};
use crate::bus::{self, Bus, ROLE_BAR, ROLE_LAUNCHER, ROLE_WIDGETS, Reply, Responder};
use crate::config::LoadedConfig;
use crate::json::Json;
use crate::launchercfg::LauncherStyle;
use crate::posix;
use crate::widgets::WidgetConfig;

/// The protocol version of the snapshots.  A surface that reads a version it
/// does not know refuses the file instead of guessing at missing fields.
pub const SNAPSHOT_VERSION: i64 = 1;

/// The three snapshot files, by name.
pub const BAR_SNAPSHOT: &str = "bar.json";
pub const WIDGETS_SNAPSHOT: &str = "widgets.json";
pub const LAUNCHER_SNAPSHOT: &str = "launcher.json";

/// The programs a shell can start, in the order the status lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceKind {
    Bar,
    Launcher,
    Widgets,
}

impl SurfaceKind {
    pub fn role(self) -> &'static str {
        match self {
            Self::Bar => ROLE_BAR,
            Self::Launcher => ROLE_LAUNCHER,
            Self::Widgets => ROLE_WIDGETS,
        }
    }

    /// The environment variable that names the binary, then the name on PATH.
    pub fn environment(self) -> &'static str {
        match self {
            Self::Bar => "SILL_BIN",
            Self::Launcher => "FLIT_BIN",
            Self::Widgets => "BIBELOT_BIN",
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Self::Bar => "sill",
            Self::Launcher => "flit",
            Self::Widgets => "bibelot",
        }
    }
}

/// One running surface program.
struct Running {
    child: Child,
    /// The executable's path, for the log line that names what was started.
    binary: PathBuf,
}

impl Running {
    /// The child when it is still running, after reaping it when it is not.
    fn alive(&mut self) -> Option<&mut Child> {
        match self.child.try_wait() {
            Ok(None) => Some(&mut self.child),
            Ok(Some(status)) => {
                eprintln!(
                    "whelk: {} exited ({status}); the next reload starts it again",
                    self.binary.display()
                );

                None
            }
            Err(error) => {
                eprintln!(
                    "whelk: could not ask about {}: {error}",
                    self.binary.display()
                );

                None
            }
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The snapshot paths, so a caller can name a file without recomputing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotPaths {
    pub bar: PathBuf,
    pub widgets: PathBuf,
    pub launcher: PathBuf,
}

impl SnapshotPaths {
    pub fn in_directory(directory: &Path) -> Self {
        Self {
            bar: directory.join(BAR_SNAPSHOT),
            widgets: directory.join(WIDGETS_SNAPSHOT),
            launcher: directory.join(LAUNCHER_SNAPSHOT),
        }
    }

    pub fn of(&self, kind: SurfaceKind) -> &Path {
        match kind {
            SurfaceKind::Bar => &self.bar,
            SurfaceKind::Launcher => &self.launcher,
            SurfaceKind::Widgets => &self.widgets,
        }
    }

    /// The file name `kind` is written to, for a message that has no path yet.
    pub fn name_of(kind: SurfaceKind) -> &'static str {
        match kind {
            SurfaceKind::Bar => BAR_SNAPSHOT,
            SurfaceKind::Launcher => LAUNCHER_SNAPSHOT,
            SurfaceKind::Widgets => WIDGETS_SNAPSHOT,
        }
    }
}

/// The shell's three surface programs and the snapshots they read.
pub struct Surfaces {
    directory: PathBuf,
    paths: SnapshotPaths,
    bus: Option<Bus>,
    generation: u64,
    bar: Option<Running>,
    launcher: Option<Running>,
    widgets: Option<Running>,
    /// Whether writing a snapshot already failed once, so a reload that keeps
    /// failing does not repeat the same warning for every settings save.
    write_warned: bool,
}

impl Surfaces {
    /// Create the runtime directory and put the bus in it.
    ///
    /// A bus that cannot start is reported and the shell runs without surfaces;
    /// the settings, the clipboard, the panels and the lock screen do not
    /// depend on one.
    pub fn start(responder: Responder) -> Self {
        let directory = bus::prepare_runtime_dir().unwrap_or_else(|error| {
            eprintln!("whelk: could not create the runtime directory: {error}");

            bus::runtime_dir()
        });

        Self::start_in(&directory, responder)
    }

    /// Create the snapshots and the bus in `directory`, which the caller owns.
    /// The shell uses the session's runtime directory; a test uses a tempdir.
    pub fn start_in(directory: &Path, responder: Responder) -> Self {
        let bus = match Bus::start_at(directory, responder) {
            Ok(bus) => Some(bus),
            Err(error) => {
                eprintln!(
                    "whelk: the control bus at {} is unavailable: {error}; \
                     the bar, launcher and cards will not start",
                    bus::socket_path().display()
                );

                None
            }
        };

        Self {
            paths: SnapshotPaths::in_directory(directory),
            directory: directory.to_path_buf(),
            bus,
            generation: 0,
            bar: None,
            launcher: None,
            widgets: None,
            write_warned: false,
        }
    }

    pub fn paths(&self) -> &SnapshotPaths {
        &self.paths
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The current snapshot generation.  `0` means nothing has been published.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The bus, when it started.
    pub fn bus(&self) -> Option<&Bus> {
        self.bus.as_ref()
    }

    /// Write every snapshot for `loaded` and tell the running surfaces.
    ///
    /// The bar is started here because it is part of the shell's own startup; the
    /// launcher and the cards start on their first use, so a shell nobody opens
    /// a launcher in pays for no launcher process.
    pub fn publish(&mut self, loaded: &LoadedConfig, config_label: &str) {
        self.generation += 1;

        let generation = self.generation;
        let bar_css = bar_styles(&loaded.bars);
        let bar = bar_snapshot(&loaded.bars, &bar_css, config_label, generation);
        let widgets = widgets_snapshot(loaded, config_label, generation);
        let launcher = launcher_snapshot(loaded, config_label, generation, &bar_css);

        let written = [
            (SurfaceKind::Bar, bar),
            (SurfaceKind::Widgets, widgets),
            (SurfaceKind::Launcher, launcher),
        ]
        .into_iter()
        .try_for_each(|(kind, document)| {
            write_snapshot(self.paths.of(kind), &document).map_err(|error| {
                if !self.write_warned {
                    eprintln!(
                        "whelk: could not write {}: {error}",
                        self.paths.of(kind).display()
                    );
                }

                error
            })
        });

        self.write_warned = written.is_err();

        if let Some(bus) = self.bus.as_ref() {
            bus.set_generation(generation);
            bus.emit(
                "config-changed",
                Json::object_of(vec![
                    ("generation", Json::from(generation)),
                    ("bar", Json::from(self.paths.bar.display().to_string())),
                    (
                        "widgets",
                        Json::from(self.paths.widgets.display().to_string()),
                    ),
                    (
                        "launcher",
                        Json::from(self.paths.launcher.display().to_string()),
                    ),
                ]),
            );
        }

        self.ensure(SurfaceKind::Bar, &[]);
    }

    /// Start a surface program when it is not running and the bus is up.
    ///
    /// `arguments` are the program's own options, used by a first start that is
    /// already a command (`flit --mode app`).  A program that is already running
    /// receives the command as a bus event instead, so one launcher serves every
    /// keybinding.
    fn ensure(&mut self, kind: SurfaceKind, arguments: &[String]) -> bool {
        if self.running(kind).is_some() {
            return true;
        }

        let Some(bus) = self.bus.as_ref() else {
            return false;
        };

        let settings = self.paths.of(kind).to_path_buf();

        if !settings.is_file() {
            eprintln!(
                "whelk: {} has no settings snapshot yet; not starting {}",
                settings.display(),
                kind.program()
            );

            return false;
        }

        let binary = binary_path(kind);
        let mut command = Command::new(&binary);

        command
            .arg("--bus")
            .arg(bus.path())
            .arg("--settings")
            .arg(&settings)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        // A surface is part of the shell's session: when the shell stops, the
        // surfaces stop with it instead of leaving orphan layer surfaces on the
        // compositor.
        posix::die_with_parent(&mut command);

        match command.spawn() {
            Ok(child) => {
                let running = Running {
                    child,
                    binary: binary.clone(),
                };

                match kind {
                    SurfaceKind::Bar => self.bar = Some(running),
                    SurfaceKind::Launcher => self.launcher = Some(running),
                    SurfaceKind::Widgets => self.widgets = Some(running),
                }

                true
            }
            Err(error) => {
                eprintln!(
                    "whelk: could not start {} ({}): {error}; \
                     install it or set {} to its path",
                    kind.program(),
                    binary.display(),
                    kind.environment()
                );

                false
            }
        }
    }

    fn running(&mut self, kind: SurfaceKind) -> Option<&mut Child> {
        let slot = match kind {
            SurfaceKind::Bar => &mut self.bar,
            SurfaceKind::Launcher => &mut self.launcher,
            SurfaceKind::Widgets => &mut self.widgets,
        };

        let alive = slot.as_mut().and_then(Running::alive).is_some();

        if !alive {
            *slot = None;
        }

        match slot {
            Some(running) => Some(&mut running.child),
            None => None,
        }
    }

    /// Send a command to a surface, starting it when it is not running.
    fn command(&mut self, kind: SurfaceKind, name: &str, argument: Option<&str>, first: &[String]) {
        if let Some(bus) = self.bus.as_ref() {
            let mut params = vec![("name", Json::from(name))];

            if let Some(argument) = argument {
                params.push(("argument", Json::from(argument)));
            }

            if bus.emit_to(kind.role(), "command", Json::object_of(params)) > 0 {
                return;
            }
        }

        self.ensure(kind, first);
    }

    /// Open the launcher, in `mode` when one was named.
    pub fn open_launcher(&mut self, mode: Option<&str>) {
        let mode = mode.filter(|mode| !mode.is_empty());
        let first = mode
            .map(|mode| vec!["--mode".to_owned(), mode.to_owned()])
            .unwrap_or_default();

        self.command(SurfaceKind::Launcher, "launcher", mode, &first);
    }

    /// Open the launcher on one of the shell's own menus.
    pub fn open_menu(&mut self, command: &str) {
        let first = vec!["--menu".to_owned(), command.to_owned()];

        self.command(SurfaceKind::Launcher, "menu", Some(command), &first);
    }

    pub fn open_session_menu(&mut self) {
        let first = vec!["--session-menu".to_owned()];

        self.command(SurfaceKind::Launcher, "session-menu", None, &first);
    }

    /// Show or hide the desktop cards.
    pub fn toggle_widgets(&mut self) {
        self.command(SurfaceKind::Widgets, "widgets.toggle", None, &[]);
    }

    pub fn show_widgets(&mut self) {
        self.command(SurfaceKind::Widgets, "widgets.show", None, &[]);
    }

    pub fn hide_widgets(&mut self) {
        self.command(SurfaceKind::Widgets, "widgets.hide", None, &[]);
    }

    /// Bring every auto-hiding bar on screen.
    pub fn reveal_bar(&mut self) {
        if let Some(bus) = self.bus.as_ref() {
            bus.emit_to(ROLE_BAR, "bar.reveal", Json::Null);
        }
    }

    /// Tell every surface the shell is going away.
    pub fn quit(&mut self) {
        if let Some(bus) = self.bus.as_ref() {
            bus.emit("quit", Json::Null);
        }

        for running in [&mut self.bar, &mut self.launcher, &mut self.widgets]
            .into_iter()
            .flatten()
        {
            running.stop();
        }

        self.bar = None;
        self.launcher = None;
        self.widgets = None;

        // Dropping the bus unlinks the socket, so a shell that quit leaves no
        // live-looking path for the next one to refuse.
        self.bus.take();
    }
}

impl Drop for Surfaces {
    fn drop(&mut self) {
        self.quit();
    }
}

/// The binary a surface starts from: `$SILL_BIN` and friends, a sibling of the
/// running shell, then `PATH`.
fn binary_path(kind: SurfaceKind) -> PathBuf {
    if let Some(path) = std::env::var_os(kind.environment()).filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }

    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        let sibling = directory.join(kind.program());

        if sibling.is_file() {
            return sibling;
        }
    }

    PathBuf::from(kind.program())
}

fn write_snapshot(path: &Path, document: &Json) -> std::io::Result<()> {
    // Write beside the target and rename: a surface that reads while the shell
    // saves sees either the old snapshot or the new one, never half of one.
    let temporary = path.with_extension(format!("json.{}", posix::process_id()));

    std::fs::write(&temporary, document.line())?;
    std::fs::rename(&temporary, path)
}

/// The generated stylesheet for each bar, in bar order, with the CSS id it
/// belongs to.
fn bar_styles(bars: &[BarSettings]) -> Vec<(String, String)> {
    let ids = crate::style::unique_widget_ids(bars);

    bars.iter()
        .enumerate()
        .map(|(index, bar)| {
            let id = ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| "whelk-main".to_owned());
            let css = crate::style::css(&id, bar, "sill", bar.css.as_deref());

            (id, css)
        })
        .collect()
}

fn bar_snapshot(
    bars: &[BarSettings],
    styles: &[(String, String)],
    config_label: &str,
    generation: u64,
) -> Json {
    let entries = bars
        .iter()
        .enumerate()
        .map(|(index, bar)| {
            let (widget_id, css) = styles
                .get(index)
                .cloned()
                .unwrap_or_else(|| ("whelk-main".to_owned(), String::new()));
            let mut value = bar_value(bar);

            if let Json::Object(entries) = &mut value {
                entries.push(("widget_id".to_owned(), Json::from(widget_id)));
                entries.push(("host_css".to_owned(), Json::from(css)));
            }

            value
        })
        .collect();

    Json::object_of(vec![
        ("version", Json::from(SNAPSHOT_VERSION)),
        ("generation", Json::from(generation)),
        ("whelk", Json::from(env!("CARGO_PKG_VERSION"))),
        ("config", Json::from(config_label)),
        ("bars", Json::Array(entries)),
    ])
}

/// One bar as the wire shape Sill decodes.
fn bar_value(bar: &BarSettings) -> Json {
    Json::object_of(vec![
        ("name", Json::from(bar.name.as_str())),
        (
            "theme",
            Json::optional(bar.theme.as_deref().map(Json::from)),
        ),
        ("edge", Json::from(bar.edge.name())),
        ("layer", Json::from(bar.layer.name())),
        ("monitor", Json::from(bar.monitor.as_str())),
        (
            "monitors",
            Json::Array(
                bar.monitors
                    .iter()
                    .map(|monitor| Json::from(monitor.as_str()))
                    .collect(),
            ),
        ),
        ("when", Json::from(bar.when.name())),
        ("native_network", Json::from(bar.native_network)),
        ("native_bluetooth", Json::from(bar.native_bluetooth)),
        ("height", Json::from(bar.height)),
        ("margin_top", Json::from(bar.margin_top)),
        ("margin_right", Json::from(bar.margin_right)),
        ("margin_bottom", Json::from(bar.margin_bottom)),
        ("margin_left", Json::from(bar.margin_left)),
        ("exclusive", Json::from(bar.exclusive)),
        ("auto_hide", Json::from(bar.auto_hide)),
        ("keyboard", Json::from(bar.keyboard)),
        ("auto_hide_delay_ms", Json::from(bar.auto_hide_delay_ms)),
        ("spacing", Json::from(bar.spacing)),
        ("padding", Json::from(bar.padding)),
        ("font", Json::optional(bar.font.as_deref().map(Json::from))),
        (
            "font_size",
            Json::optional(bar.font_size.as_deref().map(Json::from)),
        ),
        (
            "icon_font",
            Json::optional(bar.icon_font.as_deref().map(Json::from)),
        ),
        (
            "foreground",
            Json::optional(bar.foreground.as_deref().map(Json::from)),
        ),
        (
            "background",
            Json::optional(bar.background.as_deref().map(Json::from)),
        ),
        (
            "accent",
            Json::optional(bar.accent.as_deref().map(Json::from)),
        ),
        (
            "border_color",
            Json::optional(bar.border_color.as_deref().map(Json::from)),
        ),
        ("radius", Json::from(bar.radius)),
        ("opacity", Json::from(bar.opacity)),
        ("blur", Json::from(bar.blur)),
        ("shine", Json::from(bar.shine)),
        ("reflection", Json::from(bar.reflection)),
        ("flare", Json::from(bar.flare)),
        ("css", Json::optional(bar.css.as_deref().map(Json::from))),
        ("left", modules_value(&bar.left)),
        ("center", modules_value(&bar.center)),
        ("right", modules_value(&bar.right)),
        ("overflow", modules_value(&bar.overflow)),
        ("overflow_expanded", Json::from(bar.overflow_expanded)),
    ])
}

fn modules_value(modules: &[ModuleSpec]) -> Json {
    Json::Array(modules.iter().map(module_value).collect())
}

fn module_value(module: &ModuleSpec) -> Json {
    let options = module
        .options
        .iter()
        .map(|(key, value)| (key.clone(), scheme_value(value)))
        .collect();

    Json::object_of(vec![
        ("kind", Json::from(module.kind.as_str())),
        ("options", Json::Object(options)),
    ])
}

/// A Scheme value as JSON.  A symbol and a text are both strings: every reader
/// of a module option accepts either, and the distinction never travels.
fn scheme_value(value: &SchemeValue) -> Json {
    match value {
        SchemeValue::Bool(value) => Json::Bool(*value),
        SchemeValue::Integer(value) => Json::from(*value),
        SchemeValue::Number(value) => Json::from(*value),
        SchemeValue::Text(value) | SchemeValue::Symbol(value) => Json::from(value.as_str()),
        SchemeValue::List(values) => Json::Array(values.iter().map(scheme_value).collect()),
        SchemeValue::Alist(entries) => Json::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), scheme_value(value)))
                .collect(),
        ),
        SchemeValue::Other => Json::Null,
    }
}

fn widgets_snapshot(loaded: &LoadedConfig, config_label: &str, generation: u64) -> Json {
    let cards = loaded.widgets.iter().map(widget_value).collect();

    Json::object_of(vec![
        ("version", Json::from(SNAPSHOT_VERSION)),
        ("generation", Json::from(generation)),
        ("whelk", Json::from(env!("CARGO_PKG_VERSION"))),
        ("config", Json::from(config_label)),
        ("cards", Json::Array(cards)),
        (
            "skin",
            skin_value(&loaded.bars.first().cloned().unwrap_or_default()),
        ),
    ])
}

fn widget_value(card: &WidgetConfig) -> Json {
    Json::object_of(vec![
        ("spec", module_value(&card.spec)),
        ("x", Json::from(card.x)),
        ("y", Json::from(card.y)),
        ("width", Json::from(card.width)),
        ("height", Json::from(card.height)),
        ("monitor", Json::from(card.monitor.as_str())),
        ("size", Json::from(card.size.name())),
        ("anchor", Json::from(card.anchor.name())),
    ])
}

/// The first bar's palette as a card skin, frosted-glass finish included.
fn skin_value(bar: &BarSettings) -> Json {
    let frost = crate::frost::current();

    Json::object_of(vec![
        (
            "foreground",
            Json::optional(bar.foreground.as_deref().map(Json::from)),
        ),
        (
            "background",
            Json::optional(bar.background.as_deref().map(Json::from)),
        ),
        (
            "accent",
            Json::optional(bar.accent.as_deref().map(Json::from)),
        ),
        (
            "border_color",
            Json::optional(bar.border_color.as_deref().map(Json::from)),
        ),
        ("radius", Json::from(bar.radius)),
        ("opacity", Json::from(bar.opacity)),
        ("blur", Json::from(bar.blur)),
        ("shine", Json::from(bar.shine)),
        ("reflection", Json::from(bar.reflection)),
        ("flare", Json::from(bar.flare)),
        ("font", Json::optional(bar.font.as_deref().map(Json::from))),
        (
            "font_size",
            Json::optional(bar.font_size.as_deref().map(Json::from)),
        ),
        (
            "frost",
            Json::object_of(vec![
                ("enabled", Json::from(frost.enabled)),
                ("tint", Json::from(frost.tint.as_str())),
                ("opacity", Json::from(frost.opacity)),
                ("warmth", Json::from(frost.warmth)),
                ("grain", Json::from(frost.grain)),
                ("highlight", Json::from(frost.highlight)),
                ("shadow", Json::from(frost.shadow)),
            ]),
        ),
    ])
}

fn launcher_snapshot(
    loaded: &LoadedConfig,
    config_label: &str,
    generation: u64,
    styles: &[(String, String)],
) -> Json {
    let bar = loaded.bars.first().cloned().unwrap_or_default();
    let style = crate::launchercfg::launcher_style(&bar, loaded.launcher);
    let widget_id = styles
        .first()
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| "whelk-main".to_owned());
    let css = launcher_css(&style, &widget_id);

    Json::object_of(vec![
        ("version", Json::from(SNAPSHOT_VERSION)),
        ("generation", Json::from(generation)),
        ("whelk", Json::from(env!("CARGO_PKG_VERSION"))),
        ("config", Json::from(config_label)),
        ("style", launcher_style_value(&style)),
        ("host_css", Json::from(css)),
    ])
}

fn launcher_css(style: &LauncherStyle, widget_id: &str) -> String {
    // The launcher is a card, so its radius comes from the launcher's own skin
    // rather than from the strip the first bar is.
    crate::style::css(
        &crate::style::widget_id(&format!("flit-{widget_id}")),
        &style.bar(),
        "flit",
        None,
    )
}

fn launcher_style_value(style: &LauncherStyle) -> Json {
    Json::object_of(vec![
        (
            "foreground",
            Json::optional(style.foreground.as_deref().map(Json::from)),
        ),
        (
            "background",
            Json::optional(style.background.as_deref().map(Json::from)),
        ),
        (
            "accent",
            Json::optional(style.accent.as_deref().map(Json::from)),
        ),
        (
            "border_color",
            Json::optional(style.border_color.as_deref().map(Json::from)),
        ),
        ("radius", Json::from(style.radius)),
        ("opacity", Json::from(style.opacity)),
        ("blur", Json::from(style.blur)),
        ("shine", Json::from(style.shine)),
        ("reflection", Json::from(style.reflection)),
        ("flare", Json::from(style.flare)),
        (
            "font",
            Json::optional(style.font.as_deref().map(Json::from)),
        ),
        (
            "font_size",
            Json::optional(style.font_size.as_deref().map(Json::from)),
        ),
        (
            "icon_font",
            Json::optional(style.icon_font.as_deref().map(Json::from)),
        ),
        ("css", Json::optional(style.css.as_deref().map(Json::from))),
        (
            "settings",
            Json::object_of(vec![
                ("width", Json::from(style.settings.width)),
                ("height", Json::from(style.settings.height)),
                ("icon_size", Json::from(style.settings.icon_size)),
                ("font_scale", Json::from(style.settings.font_scale)),
            ]),
        ),
    ])
}

/// The reply for a surface that asks the shell something it does not own.
///
/// This is the shape `ui.rs` fills in with the live clipboard and menu; keeping
/// the method names in one place means the surface programs and the shell cannot
/// drift apart silently.
pub mod method {
    pub const HELLO: &str = "hello";
    pub const COMMAND: &str = "command";
    pub const CLIPBOARD_STATUS: &str = "clipboard.status";
    pub const CLIPBOARD_ROWS: &str = "clipboard.rows";
    pub const CLIPBOARD_COPY: &str = "clipboard.copy";
    pub const CLIPBOARD_RESTORE: &str = "clipboard.restore";
    pub const CLIPBOARD_PIN: &str = "clipboard.pin";
    pub const CLIPBOARD_REMOVE: &str = "clipboard.remove";
    pub const CLIPBOARD_UNDO: &str = "clipboard.undo";
    pub const MENU_SNAPSHOT: &str = "menu.snapshot";
    pub const MENU_ACTIVATE: &str = "menu.activate";
    pub const PING: &str = "ping";
}

/// The reply to `hello`, which every surface sends once it is connected.
///
/// The generation is deliberately not part of it: the bus adds its own current
/// one to every hello answer, so a surface that reconnects after a shell restart
/// always learns the number that is live rather than the one this process read.
pub fn hello_reply(paths: &SnapshotPaths, socket: &Path) -> Reply {
    Reply::ok(Json::object_of(vec![
        ("version", Json::from(env!("CARGO_PKG_VERSION"))),
        ("socket", Json::from(socket.display().to_string())),
        ("bar", Json::from(paths.bar.display().to_string())),
        ("widgets", Json::from(paths.widgets.display().to_string())),
        ("launcher", Json::from(paths.launcher.display().to_string())),
    ]))
}

pub fn ping_reply() -> Reply {
    Reply::ok(Json::object_of(vec![("pong", Json::Bool(true))]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::{Edge, Layer, When};
    use crate::widgets::{Anchor, SizeFamily};

    fn bar() -> BarSettings {
        BarSettings {
            name: "main".to_owned(),
            edge: Edge::Bottom,
            layer: Layer::Overlay,
            when: When::Multi,
            native_network: true,
            height: 40,
            ..BarSettings::default()
        }
    }

    #[test]
    fn a_bar_value_carries_every_field_the_program_decodes() {
        let value = bar_value(&bar());

        assert_eq!(value.get_str("name"), Some("main"));
        assert_eq!(value.get_str("edge"), Some("bottom"));
        assert_eq!(value.get_str("layer"), Some("overlay"));
        assert_eq!(value.get_str("when"), Some("multi"));
        assert!(value.get_bool("native_network", false));
        assert_eq!(value.get("height").and_then(Json::as_i64), Some(40));
        assert_eq!(value.get("radius").and_then(Json::as_i64), Some(0));
        assert!(value.get_bool("exclusive", false));
        assert!(value.get("left").is_some());
    }

    #[test]
    fn options_keep_nested_lists_and_alists() {
        let mut module = ModuleSpec {
            kind: "custom".to_owned(),
            options: Default::default(),
        };

        module.options.insert(
            "command".to_owned(),
            SchemeValue::List(vec![
                SchemeValue::Text("sh".to_owned()),
                SchemeValue::Text("-c".to_owned()),
            ]),
        );
        module
            .options
            .insert("keep?".to_owned(), SchemeValue::Bool(true));
        module
            .options
            .insert("priority".to_owned(), SchemeValue::Integer(100));
        module.options.insert(
            "format".to_owned(),
            SchemeValue::Symbol("percent".to_owned()),
        );
        module.options.insert(
            "actions".to_owned(),
            SchemeValue::Alist(vec![(
                "Reload".to_owned(),
                SchemeValue::Text("whelk --reload".to_owned()),
            )]),
        );

        let rendered = module_value(&module).render();

        assert!(rendered.contains(r#""kind":"custom""#));
        assert!(rendered.contains(r#""command":["sh","-c"]"#));
        assert!(rendered.contains(r#""keep?":true"#));
        assert!(rendered.contains(r#""priority":100"#));
        // A symbol travels as a string.
        assert!(rendered.contains(r#""format":"percent""#));
        assert!(rendered.contains(r#""actions":{"Reload":"whelk --reload"}"#));
    }

    #[test]
    fn a_widget_value_describes_placement_not_a_widget() {
        let card = WidgetConfig::new(
            ModuleSpec {
                kind: "weather".to_owned(),
                options: Default::default(),
            },
            32,
            48,
            None,
            None,
            "DP-1",
        )
        .in_family(SizeFamily::Large)
        .anchored(Anchor::BottomRight);
        let value = widget_value(&card);

        assert_eq!(value.get_str("monitor"), Some("DP-1"));
        assert_eq!(value.get_str("size"), Some("large"));
        assert_eq!(value.get_str("anchor"), Some("bottom-right"));
        assert_eq!(
            value.get("spec").and_then(|spec| spec.get_str("kind")),
            Some("weather")
        );
    }

    #[test]
    fn the_snapshot_names_its_version_and_generation() {
        let document = bar_snapshot(&[bar()], &bar_styles(&[bar()]), "settings.scm", 7);

        assert_eq!(
            document.get("version").and_then(Json::as_i64),
            Some(SNAPSHOT_VERSION)
        );
        assert_eq!(document.get("generation").and_then(Json::as_i64), Some(7));
        assert_eq!(document.get_str("config"), Some("settings.scm"));
        assert_eq!(document.get("bars").map(Json::len), Some(1));
    }

    #[test]
    fn a_bar_snapshot_carries_its_widget_id_and_generated_css() {
        let styles = bar_styles(&[bar()]);
        let document = bar_snapshot(&[bar()], &styles, "settings.scm", 1);
        let value = document
            .get("bars")
            .and_then(|bars| bars.at(0))
            .expect("one bar");

        assert_eq!(value.get_str("widget_id"), Some("whelk-main"));
        assert!(value.get_str("host_css").is_some_and(|css| !css.is_empty()));
    }

    #[test]
    fn the_binary_prefers_the_environment_then_a_sibling() {
        let path = binary_path(SurfaceKind::Bar);

        assert!(path.ends_with("sill"));
    }

    #[test]
    fn a_snapshot_write_replaces_the_file_atomically() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("snapshot.json");

        write_snapshot(&path, &Json::object_of(vec![("a", Json::from(1))])).expect("first write");
        write_snapshot(&path, &Json::object_of(vec![("a", Json::from(2))])).expect("second write");

        let text = std::fs::read_to_string(&path).expect("the file is readable");

        assert_eq!(text.trim_end(), r#"{"a":2}"#);
        // The temporary file is gone.
        assert_eq!(
            std::fs::read_dir(directory.path())
                .expect("readable")
                .count(),
            1
        );
    }

    #[test]
    fn every_surface_names_a_role_a_program_and_a_snapshot() {
        let expected = [
            (SurfaceKind::Bar, "bar", "sill", "SILL_BIN", BAR_SNAPSHOT),
            (
                SurfaceKind::Launcher,
                "launcher",
                "flit",
                "FLIT_BIN",
                LAUNCHER_SNAPSHOT,
            ),
            (
                SurfaceKind::Widgets,
                "widgets",
                "bibelot",
                "BIBELOT_BIN",
                WIDGETS_SNAPSHOT,
            ),
        ];

        for (kind, role, program, environment, snapshot) in expected {
            assert_eq!(kind.role(), role);
            assert_eq!(kind.program(), program);
            assert_eq!(kind.environment(), environment);
            assert_eq!(SnapshotPaths::name_of(kind), snapshot);
        }
    }
}

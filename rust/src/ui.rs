// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The shell process: one application, the shell's own panes, and the bus.
//!
//! The bar, the launcher and the desktop cards are separate programs (Sill,
//! Flit and Bibelot) that WheLK starts and feeds through the runtime snapshots
//! and the control socket.  What stays in this process is what the shell owns:
//! the evaluated settings, the clipboard, the idle and logind policy, the
//! network panel, the volume and brightness HUD, the desktop menu, the settings
//! window, the sessions daemon supervision and the lock screen's trigger.
//!
//! A surface that is not installed, or that crashed, is not a broken shell: its
//! commands degrade to a message and every shell-owned pane keeps working.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::gio::prelude::ApplicationCommandLineExt;
use gtk::prelude::*;
use gtk4 as gtk;

use crate::about;
use crate::bus::{Reply, Request, Responder};
use crate::cli::{FORWARDED_OPTIONS, Request as CliRequest, Requests};
use crate::clipboard::{self, Clipboard};
use crate::command;
use crate::config::{ConfigLoader, LoadedConfig};
use crate::daemons::Daemons;
use crate::desktopmenu::{self, DesktopCommand, DesktopMenu, DesktopMenuState};
use crate::frost;
use crate::idle::Idle;
use crate::json::Json;
use crate::networkpanel::NetworkPanel;
use crate::osd::Osd;
use crate::preferences::{self, PreferenceValue, Preferences, ReadFn, ReloadFn, SaveFn, Snapshot};
use crate::sources;
use crate::surfaces::{self, Surfaces, method};

/// How long a surface waits for the shell to answer a bus request before it is
/// told the shell is busy.  The answer path is a main-loop hop, so this is the
/// time a frozen UI takes to become an explicit error instead of a hang.
const BUS_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

const CONFIG_RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);

thread_local! {
    /// One manager owns the idle timer and its logind inhibitor for as long as
    /// the shell runs.
    static IDLE: std::cell::RefCell<Option<Idle>> = const { std::cell::RefCell::new(None) };
    /// The running shell, for the bus responder.  The bus answers on a
    /// connection thread; `MainContext::invoke` hops to this thread, and this
    /// slot is what the closure finds when it gets there.
    static SHELL: std::cell::RefCell<Option<ShellRef>> = const { std::cell::RefCell::new(None) };
}

struct Bootstrap {
    loader: ConfigLoader,
    loaded: LoadedConfig,
    config_label: String,
    hold: gtk::gio::ApplicationHoldGuard,
    surfaces: Surfaces,
}

type ShellRef = Rc<RefCell<Shell>>;
type ShellSlot = Rc<RefCell<Option<ShellRef>>>;

pub fn run(mut loader: ConfigLoader, config_label: String) -> gtk::glib::ExitCode {
    let mut flags = gtk::gio::ApplicationFlags::HANDLES_COMMAND_LINE;

    // Integration tests run a second shell beside the real one.  The C shell
    // has the same escape hatch.
    if std::env::var_os("WHELK_TEST_NON_UNIQUE").is_some() {
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE;
    }

    let application = gtk::Application::builder()
        .application_id("org.jointhefreeworld.whelk")
        .flags(flags)
        .build();

    for option in FORWARDED_OPTIONS {
        let short = option
            .short
            .map(|character| gtk::glib::Char::from(character as u8))
            .unwrap_or(gtk::glib::Char::from(0));
        let argument = if option.value.is_some() {
            gtk::glib::OptionArg::String
        } else {
            gtk::glib::OptionArg::None
        };

        application.add_main_option(
            option.long,
            short,
            gtk::glib::OptionFlags::NONE,
            argument,
            option.description,
            option.value,
        );
    }

    // Install the handlers before registering.  The supervisor forwards a
    // termination signal as soon as the child exists, and a signal that
    // arrives during registration must still take the ordinary shutdown path
    // instead of killing the UI before it can flush the clipboard.
    if let Err(error) = crate::signals::install() {
        eprintln!("whelk: could not install termination handlers: {error}");
    }

    let _termination = crate::signals::quit_source(&application);

    // Register before reading the configuration.  A second invocation only
    // forwards its command line to the first shell, so a broken settings file
    // must not stop `whelk --quit` or `--reload` from reaching the shell
    // that is already running.  The C shell has the same ordering.
    if let Err(error) = application.register(None::<&gtk::gio::Cancellable>) {
        eprintln!("whelk: could not register the application: {error}");

        return gtk::glib::ExitCode::FAILURE;
    }

    let bootstrap = Rc::new(RefCell::new(None));

    if !application.is_remote() {
        let loaded = match loader.load() {
            Ok(loaded) => loaded,
            Err(error) => {
                eprintln!("whelk: {error}");

                return gtk::glib::ExitCode::FAILURE;
            }
        };

        // A configuration can intentionally have no bar on the current outputs
        // (a named external connector, or `#:when 'multi`).  Hold the
        // application so it can wait for the monitor that makes the rule true.
        let hold = application.hold();

        // The bus exists before the first surface starts, so a program that
        // connects immediately is answered by the shell that owns it.
        let surfaces = Surfaces::start(bus_responder());

        *bootstrap.borrow_mut() = Some(Bootstrap {
            loader,
            loaded,
            config_label,
            hold,
            surfaces,
        });
    }

    let slot: ShellSlot = Rc::new(RefCell::new(None));

    let activate_slot = slot.clone();
    let activate_bootstrap = bootstrap.clone();
    application.connect_activate(move |application| {
        if activate_slot.borrow().is_some() {
            return;
        }

        let Some(bootstrap) = activate_bootstrap.borrow_mut().take() else {
            return;
        };
        let shell = Shell::present(
            application,
            bootstrap.loader,
            bootstrap.loaded,
            bootstrap.config_label,
            bootstrap.hold,
            bootstrap.surfaces,
        );

        *activate_slot.borrow_mut() = Some(shell);
    });

    let shutdown_slot = slot.clone();
    application.connect_shutdown(move |_application| {
        if let Some(shell) = shutdown_slot.borrow_mut().take() {
            shell.borrow_mut().teardown();
        }
    });

    // A second invocation is forwarded here by GApplication.  When this is
    // the first one, `activate` is ours to call: a handled command line does
    // not activate the application by itself.
    let command_line_slot = slot.clone();
    application.connect_command_line(move |application, command_line| {
        if command_line_slot.borrow().is_none() {
            application.activate();
        }

        let requests = requests_from(command_line);

        if let Some(shell) = command_line_slot.borrow().clone() {
            for request in requests.commands() {
                if !perform(application, &shell, request, Some(command_line)) {
                    break;
                }
            }
        }

        gtk::glib::ExitCode::SUCCESS
    });

    add_quit_action(&application);
    add_simple_action(&application, &slot, "reload", CliRequest::Reload);
    add_simple_action(&application, &slot, "reveal-bar", CliRequest::Reveal);
    add_simple_action(&application, &slot, "settings", CliRequest::Settings);
    add_simple_action(
        &application,
        &slot,
        "notifications",
        CliRequest::Notifications,
    );
    add_simple_action(&application, &slot, "night-light", CliRequest::NightLight);
    add_simple_action(&application, &slot, "inhibit", CliRequest::Inhibit(None));
    add_string_action(&application, &slot, "launcher", |value| {
        CliRequest::Launcher((!value.is_empty()).then_some(value))
    });
    add_string_action(&application, &slot, "menu", CliRequest::Menu);
    add_string_action(&application, &slot, "network", |value| {
        CliRequest::Network(Some(value))
    });

    // The real command line is handed to GApplication, not replaced with a
    // synthetic program name: a second `whelk --launcher` must be parsed
    // and forwarded instead of starting a second shell.
    application.run()
}

/// The bus responder: hop to the main loop, answer from the live shell, and give
/// up after [`BUS_ANSWER_TIMEOUT`] rather than block a surface forever.
fn bus_responder() -> Responder {
    Arc::new(move |request: Request| {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let context = gtk::glib::MainContext::default();

        context.invoke(move || {
            let reply = answer(&request);

            let _ = sender.send(reply);
        });

        receiver
            .recv_timeout(BUS_ANSWER_TIMEOUT)
            .unwrap_or_else(|_| {
                Reply::error("the shell did not answer in time (is its main loop blocked?)")
            })
    })
}

/// Answer one request from a surface program.  Runs on the shell's thread.
fn answer(request: &Request) -> Reply {
    let Some(shell) = SHELL.with(|slot| slot.borrow().clone()) else {
        return Reply::error("the shell is starting");
    };

    match request.method.as_str() {
        method::HELLO => {
            let shell = shell.borrow();
            let socket = shell
                .surfaces
                .bus()
                .map(|bus| bus.path().to_path_buf())
                .unwrap_or_default();

            surfaces::hello_reply(shell.surfaces.paths(), &socket)
        }
        method::PING => surfaces::ping_reply(),
        method::COMMAND => command_answer(&shell, request),
        method::CLIPBOARD_STATUS => clipboard_status(),
        method::CLIPBOARD_ROWS => clipboard_rows(&shell),
        method::CLIPBOARD_COPY => clipboard_action(&shell, |clipboard| {
            clipboard.copy(request.string("text").unwrap_or_default())
        }),
        method::CLIPBOARD_RESTORE => clipboard_action(&shell, |clipboard| {
            clipboard.restore(request.string("id").unwrap_or_default())
        }),
        method::CLIPBOARD_PIN => clipboard_action(&shell, |clipboard| {
            clipboard.toggle_pin(request.string("id").unwrap_or_default())
        }),
        method::CLIPBOARD_REMOVE => clipboard_action(&shell, |clipboard| {
            clipboard.remove(request.string("id").unwrap_or_default())
        }),
        method::CLIPBOARD_UNDO => {
            clipboard_action(&shell, |clipboard: Clipboard| clipboard.undo_remove())
        }
        // The focused application's menu producer lives with the bar (Sill),
        // which owns the AT-SPI and DBusMenu chain.  Until Flit can ask Sill
        // directly, the snapshot is empty and the launcher shows its named
        // empty state instead of a stale menu.
        method::MENU_SNAPSHOT => Reply::ok(Json::object_of(vec![
            ("app_name", Json::from("")),
            ("rows", Json::Array(Vec::new())),
        ])),
        method::MENU_ACTIVATE => Reply::error("the menu producer is not served by the shell"),
        "preference.set" => preference_set(&shell, request),
        "bar.reveal" => {
            shell.borrow_mut().surfaces.reveal_bar();

            Reply::done()
        }
        "widgets.toggle" => {
            shell.borrow_mut().toggle_widgets();

            Reply::done()
        }
        other => Reply::error(format!("unknown method {other:?}")),
    }
}

fn command_answer(shell: &ShellRef, request: &Request) -> Reply {
    let Some(application) = shell.borrow().application.upgrade() else {
        return Reply::error("the shell is shutting down");
    };
    let Some(command) = request.string("name") else {
        return Reply::error("a command needs a 'name'");
    };
    let argument = request.string("argument").map(str::to_owned);

    let parsed = match command {
        "launcher" => CliRequest::Launcher(argument.filter(|value| !value.is_empty())),
        "menu" => CliRequest::Menu(argument.unwrap_or_default()),
        "session-menu" => CliRequest::SessionMenu,
        "clipboard" => CliRequest::Clipboard,
        "settings" => CliRequest::Settings,
        "about" => CliRequest::About,
        "lock" => CliRequest::Lock,
        "network" => CliRequest::Network(argument),
        "reload" => CliRequest::Reload,
        "quit" => CliRequest::Quit,
        "notifications" => CliRequest::Notifications,
        "night-light" => CliRequest::NightLight,
        "inhibit" => CliRequest::Inhibit(argument),
        "idle-status" => CliRequest::IdleStatus,
        "preset" => CliRequest::Preset(argument),
        "reveal-bar" => CliRequest::Reveal,
        other => return Reply::error(format!("unknown command {other:?}")),
    };

    perform(&application, shell, parsed, None);

    Reply::done()
}

fn clipboard_status() -> Reply {
    let Some(clipboard) = Clipboard::current() else {
        return Reply::error("the clipboard service is unavailable");
    };

    Reply::ok(Json::object_of(vec![
        ("paused", Json::from(clipboard.is_paused())),
        ("text", Json::from(clipboard.status_line())),
        ("count", Json::from(clipboard.entries().len())),
    ]))
}

fn clipboard_rows(_shell: &ShellRef) -> Reply {
    let Some(clipboard) = Clipboard::current() else {
        return Reply::error("the clipboard service is unavailable");
    };

    let rows = clipboard
        .entries()
        .into_iter()
        .map(|entry| {
            Json::object_of(vec![
                ("id", Json::from(entry.id.clone())),
                ("label", Json::from(clipboard::entry_label(&entry))),
                ("detail", Json::from(clipboard::entry_detail(&entry))),
                ("pinned", Json::from(entry.pinned)),
            ])
        })
        .collect();

    Reply::ok(Json::object_of(vec![("rows", Json::Array(rows))]))
}

fn clipboard_action(_shell: &ShellRef, action: impl Fn(Clipboard) -> bool) -> Reply {
    let Some(clipboard) = Clipboard::current() else {
        return Reply::error("the clipboard service is unavailable");
    };

    if action(clipboard) {
        Reply::done()
    } else {
        Reply::error("the clipboard refused the request")
    }
}

/// Save one GUI preference on a surface's behalf: the bar remembers whether its
/// overflow shelf is open the same way the settings window does.
fn preference_set(shell: &ShellRef, request: &Request) -> Reply {
    let Some(key) = request.string("key") else {
        return Reply::error("preference.set needs a 'key'");
    };
    let Some(value) = request.params.get("value") else {
        return Reply::error("preference.set needs a 'value'");
    };

    let value = match value {
        Json::Bool(value) => PreferenceValue::Bool(*value),
        Json::String(value) => PreferenceValue::Text(value.clone()),
        Json::Number(value) if value.fract() == 0.0 => PreferenceValue::Integer(*value as i64),
        Json::Number(value) => PreferenceValue::Decimal(*value),
        _ => return Reply::error("preference.set accepts a boolean, number or string"),
    };

    match shell.borrow_mut().loader.save_preference(key, &value) {
        Ok(()) => Reply::done(),
        Err(error) => Reply::error(format!("could not save '{key}': {error}")),
    }
}

/// Read the options GApplication parsed for this invocation.  `--config` is
/// read by `main` before the application exists and intentionally ignored
/// here: a second invocation cannot change the first one's configuration.
fn requests_from(command_line: &gtk::gio::ApplicationCommandLine) -> Requests {
    let options = command_line.options_dict();
    let flag = |name: &str| options.lookup::<bool>(name).ok().flatten().unwrap_or(false);
    let text = |name: &str| options.lookup::<String>(name).ok().flatten();

    Requests {
        launcher: flag("launcher"),
        launcher_mode: text("launcher-mode"),
        clipboard: flag("clipboard"),
        clipboard_status: flag("clipboard-status"),
        clipboard_pause: flag("clipboard-pause"),
        clipboard_clear: flag("clipboard-clear"),
        clipboard_clear_unpinned: flag("clipboard-clear-unpinned"),
        clipboard_restart: flag("clipboard-restart"),
        menu: text("menu"),
        session_menu: flag("session-menu"),
        settings: flag("settings"),
        about: flag("about"),
        notifications: flag("notifications"),
        night_light: flag("night-light"),
        reveal: flag("reveal-bar"),
        preset: text("preset"),
        inhibit: flag("inhibit"),
        inhibit_reason: text("inhibit-reason"),
        idle_status: flag("idle-status"),
        network: text("network"),
        lock: flag("lock"),
        reload: flag("reload"),
        quit: flag("quit"),
    }
}

fn add_quit_action(application: &gtk::Application) {
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let weak = application.downgrade();

    quit.connect_activate(move |_, _| {
        if let Some(application) = weak.upgrade() {
            application.quit();
        }
    });

    application.add_action(&quit);
    application.set_accels_for_action("app.quit", &["<Control>q"]);
}

fn add_simple_action(
    application: &gtk::Application,
    slot: &ShellSlot,
    name: &str,
    request: CliRequest,
) {
    let action = gtk::gio::SimpleAction::new(name, None);
    let slot = slot.clone();
    let weak = application.downgrade();

    action.connect_activate(move |_, _| {
        if let (Some(application), Some(shell)) = (weak.upgrade(), slot.borrow().clone()) {
            perform(&application, &shell, request.clone(), None);
        }
    });

    application.add_action(&action);
}

fn add_string_action(
    application: &gtk::Application,
    slot: &ShellSlot,
    name: &str,
    request: fn(String) -> CliRequest,
) {
    let action = gtk::gio::SimpleAction::new(name, Some(gtk::glib::VariantTy::STRING));
    let slot = slot.clone();
    let weak = application.downgrade();

    action.connect_activate(move |_, parameter| {
        let value = parameter
            .and_then(|parameter| parameter.get::<String>())
            .unwrap_or_default();

        if let (Some(application), Some(shell)) = (weak.upgrade(), slot.borrow().clone()) {
            perform(&application, &shell, request(value), None);
        }
    });

    application.add_action(&action);
}

/// Perform one forwarded request.  `false` means the application is quitting
/// and no later request should run.
fn perform(
    application: &gtk::Application,
    shell: &ShellRef,
    request: CliRequest,
    command_line: Option<&gtk::gio::ApplicationCommandLine>,
) -> bool {
    match request {
        CliRequest::Quit => {
            application.quit();

            return false;
        }
        CliRequest::Reload => shell.borrow_mut().reload(),
        CliRequest::Settings => present_preferences(shell),
        CliRequest::About => {
            let style = shell
                .borrow()
                .loaded
                .bars
                .first()
                .cloned()
                .unwrap_or_default();
            let label = shell.borrow().config_label.clone();

            about::show_program(&style, &label);
        }
        CliRequest::Lock => crate::hasp::lock(),
        CliRequest::Menu(command) => shell.borrow_mut().surfaces.open_menu(&command),
        CliRequest::SessionMenu => shell.borrow_mut().surfaces.open_session_menu(),
        CliRequest::Launcher(mode) => shell
            .borrow_mut()
            .surfaces
            .open_launcher(mode.as_deref().filter(|mode| !mode.is_empty())),
        CliRequest::Clipboard => shell.borrow_mut().surfaces.open_launcher(Some("clipboard")),
        CliRequest::ClipboardStatus => {
            if let Some(clipboard) = Clipboard::current() {
                say(command_line, &format!("{}\n", clipboard.status_line()));
            }
        }
        CliRequest::ClipboardPause => {
            if let Some(clipboard) = Clipboard::current() {
                clipboard.set_paused(!clipboard.is_paused());
            }
        }
        CliRequest::ClipboardClear => {
            if let Some(clipboard) = Clipboard::current() {
                clipboard.clear();
            }
        }
        CliRequest::ClipboardClearUnpinned => {
            if let Some(clipboard) = Clipboard::current() {
                clipboard.clear_unpinned();
            }
        }
        CliRequest::ClipboardRestart => {
            if let Some(clipboard) = Clipboard::current() {
                clipboard.restart();
            }
        }
        CliRequest::Notifications => crate::daemons::toggle_chime(),
        CliRequest::NightLight => {
            let enabled = shell.borrow_mut().toggle_night_light();

            match enabled {
                Some(enabled) => say(
                    command_line,
                    &format!("night light: {}\n", if enabled { "on" } else { "off" }),
                ),
                None => say(
                    command_line,
                    "night light: unchanged (the override could not be saved)\n",
                ),
            }
        }
        CliRequest::Preset(name) => {
            // "forget" is the one word that means "no preset": it clears the
            // remembered choice and lets the settings file decide again, which
            // is the only way back out of a bundle without editing a file.
            let forget = name
                .as_deref()
                .is_none_or(|name| name.eq_ignore_ascii_case("forget"));

            if shell
                .borrow_mut()
                .switch_preset(if forget { None } else { name.as_deref() })
            {
                say(
                    command_line,
                    &match (forget, name.as_deref()) {
                        (true, _) => "preset: following the settings file again\n".to_owned(),
                        (false, Some(name)) => format!("preset: {name}\n"),
                        (false, None) => "preset: unchanged\n".to_owned(),
                    },
                );
            } else {
                say(
                    command_line,
                    "preset: unchanged (unknown preset, or the choice could not be saved)\n",
                );
            }
        }
        CliRequest::Reveal => shell.borrow_mut().surfaces.reveal_bar(),
        CliRequest::Inhibit(reason) => toggle_inhibit(reason.as_deref()),
        CliRequest::IdleStatus => say(command_line, &idle_status()),
        CliRequest::Network(page) => {
            NetworkPanel::show_current(page.as_deref().unwrap_or(""));
        }
    }

    true
}

/// Perform one row of the desktop context menu.  Every arm borrows the shell
/// for no longer than the call it makes, so a command that reloads (and
/// therefore republishes every snapshot) can never run under an outstanding
/// borrow.
fn perform_desktop_command(
    shell: &ShellRef,
    application: &gtk::Application,
    command: DesktopCommand,
) {
    match command {
        DesktopCommand::Launcher(mode) => shell.borrow_mut().surfaces.open_launcher(Some(mode)),
        DesktopCommand::Clipboard => shell.borrow_mut().surfaces.open_launcher(Some("clipboard")),
        DesktopCommand::Notifications => crate::daemons::toggle_chime(),
        DesktopCommand::Settings => present_preferences(shell),
        DesktopCommand::About => {
            let (style, label) = {
                let state = shell.borrow();

                (
                    state.loaded.bars.first().cloned().unwrap_or_default(),
                    state.config_label.clone(),
                )
            };

            about::show_program(&style, &label);
        }
        DesktopCommand::SessionMenu => shell.borrow_mut().surfaces.open_session_menu(),
        DesktopCommand::Lock => crate::hasp::lock(),
        DesktopCommand::Power(action) => command::spawn(action.command()),
        DesktopCommand::NightLight => {
            shell.borrow_mut().toggle_night_light();
        }
        DesktopCommand::Inhibit => toggle_inhibit(None),
        DesktopCommand::Reload => shell.borrow_mut().reload(),
        DesktopCommand::Quit => application.quit(),
        DesktopCommand::ToggleWidgets => {
            shell.borrow_mut().toggle_widgets();
        }
    }
}

/// Write a reply for the invoking process.  GApplication sends it back over
/// the command-line connection, so `whelk --clipboard-status` in a script
/// reads its answer from stdout even though the shell owns the service.
fn say(command_line: Option<&gtk::gio::ApplicationCommandLine>, text: &str) {
    if let Some(command_line) = command_line {
        command_line.print_literal(text);
    }
}

struct Shell {
    application: gtk::glib::WeakRef<gtk::Application>,
    loader: ConfigLoader,
    loaded: LoadedConfig,
    config_label: String,
    /// The bar, launcher and card programs, and the bus they speak to.
    surfaces: Surfaces,
    /// Whether the desktop cards are shown.  The cards themselves belong to
    /// Bibelot; this is the shell's answer for the menu row and the toggle.
    widgets_visible: bool,
    config_watch: Option<(gtk::gio::FileMonitor, gtk::glib::SignalHandlerId)>,
    monitor_watch: Option<(gtk::gio::ListModel, gtk::glib::SignalHandlerId)>,
    reload_source: Option<gtk::glib::SourceId>,
    monitor_rebuild_pending: bool,
    clipboard: Option<Clipboard>,
    daemons: Daemons,
    network: Option<NetworkPanel>,
    osd: Option<Osd>,
    desktop_menu: Option<DesktopMenu>,
    desktop: Vec<gtk::Window>,
    preferences: Option<Preferences>,
    _hold: gtk::gio::ApplicationHoldGuard,
}

impl Shell {
    #[allow(clippy::too_many_arguments)]
    fn present(
        application: &gtk::Application,
        loader: ConfigLoader,
        loaded: LoadedConfig,
        config_label: String,
        hold: gtk::gio::ApplicationHoldGuard,
        surfaces: Surfaces,
    ) -> ShellRef {
        // Every surface below paints its skin with the finish in force, so it
        // is installed before the first pane exists.
        frost::install(loaded.frost.clone());

        // The C shell prepares the locker at startup, before a `--lock` or a
        // logind signal can arrive; the Rust shell watches logind at the same
        // point and starts `whelk --lock` when a trigger fires.
        crate::hasp::watch_logind();
        start_idle(loaded.idle_lock_after);

        // The clipboard starts before the first surface so the launcher's
        // history is live from its first open.
        let clipboard = Clipboard::new(loaded.clipboard.clone());

        clipboard.start();
        Clipboard::install(Some(clipboard.clone()));

        let shell_style = loaded.bars.first().cloned().unwrap_or_default();
        let network = NetworkPanel::new(application, &shell_style);
        let osd = Osd::new(application, &shell_style);
        let daemons = Daemons::start(&loaded, &shell_style);

        NetworkPanel::install(Some(network.clone()));
        Osd::install(Some(osd.clone()));

        let shell = Rc::new(RefCell::new(Self {
            application: application.downgrade(),
            loader,
            loaded,
            config_label,
            surfaces,
            widgets_visible: true,
            config_watch: None,
            monitor_watch: None,
            reload_source: None,
            monitor_rebuild_pending: false,
            clipboard: Some(clipboard),
            daemons,
            network: Some(network),
            osd: Some(osd),
            desktop_menu: None,
            desktop: Vec::new(),
            preferences: None,
            _hold: hold,
        }));

        {
            let mut state = shell.borrow_mut();

            state.rebuild();
        }

        // The desktop's own menu: the same surface a right click on the empty
        // desktop opens.  Its state is read when it opens, so a switch flipped
        // from a bar or the command line is never a stale row.
        {
            let state_shell = Rc::downgrade(&shell);
            let state: Rc<dyn Fn() -> DesktopMenuState> = Rc::new(move || {
                let Some(shell) = state_shell.upgrade() else {
                    return DesktopMenuState::default();
                };
                let shell = shell.borrow();
                let idle = idle();

                DesktopMenuState {
                    night_light: shell.loaded.night_light.enabled,
                    inhibited: idle
                        .as_ref()
                        .map(|idle| idle.is_inhibited())
                        .unwrap_or(false),
                    widgets_visible: shell.widgets_visible,
                    widget_count: shell.loaded.widgets.len(),
                }
            });
            let command_shell = Rc::downgrade(&shell);
            let command_application = application.clone();
            let on_command: Rc<dyn Fn(DesktopCommand)> = Rc::new(move |command| {
                if let Some(shell) = command_shell.upgrade() {
                    perform_desktop_command(&shell, &command_application, command);
                }
            });
            let style = shell
                .borrow()
                .loaded
                .bars
                .first()
                .cloned()
                .unwrap_or_default();
            let menu = DesktopMenu::new(application, &style, state, on_command);

            desktopmenu::install(Some(menu.clone()));
            shell.borrow_mut().desktop_menu = Some(menu);
        }

        // The bus answers from the main loop, and this is the shell it reaches.
        SHELL.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&shell)));

        watch_config(&shell);
        watch_monitors(&shell);

        shell
    }

    /// Publish the snapshots the surfaces read and rebuild the shell's own
    /// desktop surfaces.  This is the only rebuild path: a monitor change and a
    /// settings save both land here.
    fn rebuild(&mut self) {
        let (monitors, _connectors) = monitor_snapshot();

        self.surfaces.publish(&self.loaded, &self.config_label);

        let Some(application) = self.application.upgrade() else {
            return;
        };

        // The desktop's input half: one transparent surface per output, so a
        // right click on an empty desktop can offer the shell menu.
        self.desktop = crate::desktop::present(&application, &monitors);
    }

    /// The values the settings window draws: the first bar's material and
    /// modules, the night light Scheme reads, and the themes it knows.
    fn preferences_snapshot(&mut self) -> Snapshot {
        Snapshot {
            bar: self.loaded.bars.first().cloned().unwrap_or_default(),
            launcher: self.loaded.launcher,
            night_light: self.loader.night_light().unwrap_or_default(),
            themes: self.loader.theme_names(),
        }
    }

    fn reload(&mut self) {
        match self.loader.load() {
            Ok(loaded) => {
                self.loaded = loaded;
                self.config_label = self.loader.label();
                // A new finish repaints every pane below; a reload that did not
                // touch it installs the same value and costs one clone.
                frost::install(self.loaded.frost.clone());
                start_idle(self.loaded.idle_lock_after);

                let style = self.loaded.bars.first().cloned().unwrap_or_default();

                if let Some(network) = self.network.as_ref() {
                    network.set_style(&style);
                }

                if let Some(clipboard) = self.clipboard.as_ref() {
                    clipboard.apply_settings(&self.loaded.clipboard);
                }

                if let Some(osd) = self.osd.as_ref() {
                    osd.set_style(&style);
                }

                if let Some(menu) = self.desktop_menu.as_ref() {
                    menu.set_style(&style);
                }

                self.rebuild();
                self.daemons.update(&self.loaded, &style);
            }
            Err(error) => {
                eprintln!(
                    "whelk: configuration reload failed: {error}; keeping the previous settings"
                );
            }
        }
    }

    /// Flip the night-light GUI preference and reload the shell, as the C
    /// `--night-light` handler does.  `None` means the override was not saved.
    fn toggle_night_light(&mut self) -> Option<bool> {
        let enabled = !self.loaded.night_light.enabled;
        let value = PreferenceValue::Bool(enabled);

        if let Err(error) = self.loader.save_preference("night-light-enabled?", &value) {
            eprintln!("whelk: could not save the night-light switch: {error}");

            return None;
        }

        self.reload();

        Some(enabled)
    }

    /// Switch the shell to a preset by name, or forget the remembered choice
    /// when NAME is `None`.
    ///
    /// The preset is applied by the loader, so the switch is a reload: the bar,
    /// the cards and the launcher it brings arrive through the same path a
    /// settings edit takes, and nothing has to know two ways to build a shell.
    fn switch_preset(&mut self, name: Option<&str>) -> bool {
        match self.loader.choose_preset(name) {
            Ok(true) => {
                self.reload();

                true
            }
            Ok(false) => false,
            Err(error) => {
                eprintln!("whelk: could not switch preset: {error}");

                false
            }
        }
    }

    /// Show or hide every desktop card.  The cards keep running: Bibelot owns
    /// them, and hiding a card does not stop its timer.
    fn toggle_widgets(&mut self) {
        self.widgets_visible = !self.widgets_visible;

        if self.widgets_visible {
            self.surfaces.show_widgets();
        } else {
            self.surfaces.hide_widgets();
        }
    }

    fn teardown(&mut self) {
        Osd::install(None);
        NetworkPanel::install(None);
        Clipboard::install(None);

        self.daemons.stop();
        self.surfaces.quit();

        SHELL.with(|slot| *slot.borrow_mut() = None);

        self.preferences.take();

        desktopmenu::install(None);
        self.desktop_menu.take();

        for window in self.desktop.drain(..) {
            window.set_visible(false);
            window.destroy();
        }
        self.network.take();
        self.osd.take();

        if let Some(source) = self.reload_source.take() {
            sources::remove(source);
        }

        if let Some((monitor, handler)) = self.config_watch.take() {
            monitor.disconnect(handler);
        }

        if let Some((model, handler)) = self.monitor_watch.take() {
            model.disconnect(handler);
        }

        // The history flushes synchronously when the service's last reference
        // goes away.
        if let Some(clipboard) = self.clipboard.take() {
            clipboard.shutdown();
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.teardown();
    }
}

fn monitor_snapshot() -> (Vec<gtk::gdk::Monitor>, Vec<String>) {
    let Some(display) = gtk::gdk::Display::default() else {
        return (Vec::new(), Vec::new());
    };
    let model = display.monitors();
    let mut monitors = Vec::new();
    let mut connectors = Vec::new();

    for index in 0..model.n_items() {
        let Some(monitor) = model.item(index).and_downcast::<gtk::gdk::Monitor>() else {
            continue;
        };
        let connector = monitor.connector().unwrap_or_default().to_string();

        monitors.push(monitor);
        connectors.push(connector);
    }

    (monitors, connectors)
}

/// Create the settings window on first use and bring it forward after that.
///
/// Building it at startup would read every launcher prefix and theme name
/// through Guile for a window most runs never open.  The C shell builds its
/// singleton on the first `whelk_preferences_show` too; a later open still
/// redraws from a fresh snapshot, so no field is stale.
fn present_preferences(shell: &ShellRef) {
    let Some(application) = shell.borrow().application.upgrade() else {
        return;
    };

    if shell.borrow().preferences.is_some() {
        let snapshot = shell.borrow_mut().preferences_snapshot();

        if let Some(preferences) = shell.borrow().preferences.as_ref() {
            preferences.show(snapshot);
        }

        return;
    }

    let save_weak = Rc::downgrade(shell);
    let save: SaveFn = Rc::new(move |key, value| {
        let Some(shell) = save_weak.upgrade() else {
            return false;
        };
        let mut state = shell.borrow_mut();

        match state.loader.save_preference(key, value) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("whelk: could not save '{key}': {error}");

                false
            }
        }
    });
    let reset_weak = Rc::downgrade(shell);
    let reset: Rc<dyn Fn() -> bool> = Rc::new(move || {
        let Some(shell) = reset_weak.upgrade() else {
            return false;
        };
        let mut state = shell.borrow_mut();

        match state.loader.reset_preferences() {
            Ok(answer) => answer,
            Err(error) => {
                eprintln!("whelk: could not reset the GUI preferences: {error}");

                false
            }
        }
    });
    let read_weak = Rc::downgrade(shell);
    let read: ReadFn = Rc::new(move |key| {
        let shell = read_weak.upgrade()?;
        let mut state = shell.borrow_mut();

        state.loader.preference_text(key)
    });
    let reload_weak = Rc::downgrade(shell);
    let reload: ReloadFn = Rc::new(move || {
        let Some(shell) = reload_weak.upgrade() else {
            return Snapshot::fallback();
        };
        let mut state = shell.borrow_mut();

        state.reload();
        state.preferences_snapshot()
    });
    let callbacks = Rc::new(preferences::Callbacks {
        save,
        reset,
        read,
        reload,
    });
    let (config_path, snapshot) = {
        let mut state = shell.borrow_mut();

        (state.loader.path().to_owned(), state.preferences_snapshot())
    };
    let preferences = Preferences::new(&application, config_path, snapshot, callbacks);

    shell.borrow_mut().preferences = Some(preferences);

    // `Preferences::new` already drew this snapshot; only present it.
    if let Some(preferences) = shell.borrow().preferences.as_ref() {
        preferences.present();
    }
}

fn watch_config(shell: &ShellRef) {
    let path = shell.borrow().loader.path().to_owned();
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    if let Err(error) = std::fs::create_dir_all(directory) {
        eprintln!(
            "whelk: cannot create the configuration directory '{}': {error}",
            directory.display()
        );

        return;
    }

    let directory = gtk::gio::File::for_path(directory);
    let monitor = match directory.monitor_directory(
        gtk::gio::FileMonitorFlags::NONE,
        None::<&gtk::gio::Cancellable>,
    ) {
        Ok(monitor) => monitor,
        Err(error) => {
            eprintln!("whelk: cannot watch the configuration directory: {error}");

            return;
        }
    };
    let weak = Rc::downgrade(shell);
    let watched = path.clone();
    let handler = monitor.connect_changed(move |_, file, _, _| {
        // The watch is on the directory, so an unrelated write -- a rotated log,
        // an editor's lock file -- would otherwise re-evaluate the settings and
        // republish every snapshot.  A `.scm` in this directory is
        // configuration, and a render that renames a temporary file over the
        // settings file is seen as the settings file itself.
        if let Some(changed) = file.path()
            && changed != watched
            && !changed
                .extension()
                .is_some_and(|extension| extension == "scm")
        {
            return;
        }

        if let Some(shell) = weak.upgrade() {
            schedule_reload(&shell);
        }
    });

    shell.borrow_mut().config_watch = Some((monitor, handler));
}

fn schedule_reload(shell: &ShellRef) {
    let mut state = shell.borrow_mut();

    if let Some(source) = state.reload_source.take() {
        sources::remove(source);
    }

    let weak = Rc::downgrade(shell);

    state.reload_source = Some(gtk::glib::timeout_add_local_once(
        CONFIG_RELOAD_DEBOUNCE,
        move || {
            if let Some(shell) = weak.upgrade() {
                let mut state = shell.borrow_mut();

                state.reload_source = None;
                state.reload();
            }
        },
    ));
}

fn watch_monitors(shell: &ShellRef) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let model = display.monitors();
    let weak = Rc::downgrade(shell);
    let handler = model.connect_items_changed(move |_, _, _, _| {
        if let Some(shell) = weak.upgrade() {
            schedule_monitor_rebuild(&shell);
        }
    });

    shell.borrow_mut().monitor_watch = Some((model, handler));
}

fn schedule_monitor_rebuild(shell: &ShellRef) {
    let mut state = shell.borrow_mut();

    if state.monitor_rebuild_pending {
        return;
    }

    state.monitor_rebuild_pending = true;
    let weak = Rc::downgrade(shell);

    // Rebuilding while the monitor model is still emitting is reentrancy-prone.
    // The idle runs after the model has settled, just like the C shell's
    // monitor idle.
    gtk::glib::idle_add_local_once(move || {
        if let Some(shell) = weak.upgrade() {
            let mut state = shell.borrow_mut();

            state.monitor_rebuild_pending = false;
            state.rebuild();
        }
    });
}

/// Starts the idle manager once; a later reload only updates the policy, so a
/// second activation does not start a second logind session lookup.
fn start_idle(lock_after: i32) {
    IDLE.with(|slot| {
        let mut slot = slot.borrow_mut();

        if let Some(idle) = slot.as_ref() {
            idle.set_lock_after(lock_after);

            return;
        }

        let idle = Idle::new();

        idle.set_lock_action(crate::hasp::lock);
        idle.set_lock_after(lock_after);
        idle.start();

        *slot = Some(idle);
    });
}

/// Take or release the logind presentation inhibitor, with the C default
/// reason when the command line did not supply one.
fn toggle_inhibit(reason: Option<&str>) {
    let Some(idle) = idle() else {
        return;
    };
    let reason = reason
        .filter(|reason| !reason.is_empty())
        .unwrap_or("presentation mode");

    if !idle.set_inhibited(!idle.is_inhibited(), reason) {
        eprintln!("whelk: could not change the presentation inhibitor");
    }
}

/// The idle manager's own account of its timer and inhibitor state.
fn idle_status() -> String {
    idle()
        .map(|idle| idle.describe())
        .unwrap_or_else(|| "idle manager unavailable\n".to_owned())
}

fn idle() -> Option<Idle> {
    IDLE.with(|slot| slot.borrow().clone())
}

/// Whether the compositor offers `wlr-layer-shell`.  The shell's own panels and
/// the surfaces all need it; a session without it is reported by `--status`.
pub(crate) fn layer_shell_available() -> bool {
    gtk4_layer_shell::is_supported()
}

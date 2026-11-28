// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The external desktop daemons: Dusk for the night light, Mural for the
//! wallpaper and Chime for notifications.
//!
//! Each one is a separate program with its own service and state.  WheLK only
//! translates its settings into a command line, starts the program and restarts
//! it when the matching settings change.  No daemon code is linked here.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::bar::BarSettings;
use crate::config::LoadedConfig;
use crate::settings::{NightLightMode, NightLightSettings, WallpaperSettings};

pub struct Daemons {
    dusk: Option<Child>,
    mural: Option<Child>,
    chime: Option<Child>,
    chime_css: Option<PathBuf>,
    chime_style: BarSettings,
    night_light: NightLightSettings,
    wallpaper: WallpaperSettings,
}

impl Daemons {
    pub fn start(loaded: &LoadedConfig, style: &BarSettings) -> Self {
        let mut daemons = Self {
            dusk: None,
            mural: None,
            chime: None,
            chime_css: None,
            chime_style: style.clone(),
            night_light: loaded.night_light.clone(),
            wallpaper: loaded.wallpaper.clone(),
        };

        daemons.start_chime(style);
        daemons.restart_night_light(&loaded.night_light);
        daemons.restart_wallpaper(&loaded.wallpaper);

        daemons
    }

    pub fn update(&mut self, loaded: &LoadedConfig, style: &BarSettings) {
        if self.chime_style != *style {
            self.stop_chime();
            self.start_chime(style);
        }

        if self.night_light != loaded.night_light {
            self.restart_night_light(&loaded.night_light);
        }

        if self.wallpaper != loaded.wallpaper {
            self.restart_wallpaper(&loaded.wallpaper);
        }
    }

    pub fn stop(&mut self) {
        stop(&mut self.dusk);
        stop(&mut self.mural);
        self.stop_chime();
    }

    fn restart_night_light(&mut self, settings: &NightLightSettings) {
        stop(&mut self.dusk);
        self.night_light = settings.clone();

        if !settings.enabled {
            return;
        }

        let mut args = vec![
            "--enabled".to_owned(),
            "--mode".to_owned(),
            match settings.mode {
                NightLightMode::Always => "always".to_owned(),
                NightLightMode::Scheduled => "scheduled".to_owned(),
            },
            "--temperature".to_owned(),
            settings.temperature.to_string(),
            "--transition".to_owned(),
            settings.transition_minutes.to_string(),
        ];

        if settings.mode == NightLightMode::Scheduled {
            args.extend([
                "--start".to_owned(),
                clock(settings.start_minute),
                "--end".to_owned(),
                clock(settings.end_minute),
            ]);
        }

        self.dusk = spawn("DUSK_BIN", "dusk", &args);
    }

    fn restart_wallpaper(&mut self, settings: &WallpaperSettings) {
        stop(&mut self.mural);
        self.wallpaper = settings.clone();

        if !settings.enabled {
            return;
        }

        let mut args = Vec::new();

        for path in &settings.paths {
            args.push("--path".to_owned());
            args.push(path.display().to_string());
        }

        if let Some(current) = settings.current.as_ref() {
            args.push("--current".to_owned());
            args.push(current.display().to_string());
        }

        args.extend([
            "--interval".to_owned(),
            settings.interval_seconds.to_string(),
            if settings.shuffle {
                "--shuffle".to_owned()
            } else {
                "--no-shuffle".to_owned()
            },
            "--animation".to_owned(),
            settings.animation.name().to_owned(),
            "--animation-duration".to_owned(),
            settings.animation_ms.to_string(),
            "--fit".to_owned(),
            settings.fit.name().to_owned(),
        ]);

        args.push(if settings.ken_burns {
            "--ken-burns".to_owned()
        } else {
            "--no-ken-burns".to_owned()
        });
        args.push(if settings.video {
            "--video".to_owned()
        } else {
            "--no-video".to_owned()
        });
        args.push(if settings.mute_video {
            "--mute-video".to_owned()
        } else {
            "--unmute-video".to_owned()
        });

        self.mural = spawn("MURAL_BIN", "mural", &args);
    }

    fn start_chime(&mut self, style: &BarSettings) {
        self.chime_style = style.clone();

        let mut args = Vec::new();

        if let Some(path) = chime_stylesheet(style) {
            args.push("--style-css".to_owned());
            args.push(path.display().to_string());
            self.chime_css = Some(path);
        }

        self.chime = spawn("CHIME_BIN", "chime", &args);
    }

    fn stop_chime(&mut self) {
        stop(&mut self.chime);

        if let Some(path) = self.chime_css.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Daemons {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ask the running Chime to show or hide its centre.  If Chime is not running,
/// this starts it with the centre open; either way WheLK does not own a second
/// notification store.
pub fn toggle_chime() {
    if let Some(mut child) = spawn_detached("CHIME_BIN", "chime", &["--toggle".to_owned()]) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn spawn(env: &str, program: &str, args: &[String]) -> Option<Child> {
    let binary = binary_path(env, program);
    let mut command = Command::new(&binary);

    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match command.spawn() {
        Ok(child) => Some(child),
        Err(error) => {
            eprintln!(
                "whelk: could not start {} ({}): {error}",
                program,
                binary.display()
            );

            None
        }
    }
}

fn spawn_detached(env: &str, program: &str, args: &[String]) -> Option<Child> {
    let binary = binary_path(env, program);
    let mut command = Command::new(&binary);

    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match command.spawn() {
        Ok(child) => Some(child),
        Err(error) => {
            eprintln!(
                "whelk: could not start {} ({}): {error}",
                program,
                binary.display()
            );

            None
        }
    }
}

fn binary_path(env: &str, program: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(env).filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }

    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        let sibling = directory.join(program);

        if sibling.is_file() {
            return sibling;
        }
    }

    PathBuf::from(program)
}

fn stop(child: &mut Option<Child>) {
    if let Some(mut child) = child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn clock(minutes: i32) -> String {
    let minutes = minutes.clamp(0, 1_439);

    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn chime_stylesheet(style: &BarSettings) -> Option<PathBuf> {
    let foreground = style.foreground.as_deref().unwrap_or("#f2f0eb");
    let background = style.background.as_deref().unwrap_or("#181b22");
    let border = style
        .border_color
        .as_deref()
        .unwrap_or("rgba(255, 255, 255, 0.10)");
    let font = style
        .font
        .as_deref()
        .map(|font| format!("font-family: \"{font}\";"))
        .unwrap_or_default();
    let font_size = style
        .font_size
        .as_deref()
        .map(|size| format!("font-size: {size};"))
        .unwrap_or_default();
    let css = format!(
        "window#chime-notifications .chime-panel,\n\
         window#chime-toasts .chime-toast-stack {{\n\
           color: {foreground};\n\
           background-color: {background};\n\
           border: 1px solid {border};\n\
           border-radius: {}px;\n\
           {font}\n\
           {font_size}\n\
         }}\n",
        style.radius.max(0)
    );
    let path = std::env::temp_dir().join(format!("whelk-chime-{}.css", std::process::id()));

    std::fs::write(&path, css).ok()?;

    Some(path)
}

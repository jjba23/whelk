// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The background programs WheLK starts, and the verbs it forwards to them.
//!
//! Dusk (the night light), Mural (the wallpaper) and Chime (notifications) each
//! read their own Scheme settings and are started with no arguments at all.
//! WheLK does not translate its own configuration into their command lines any
//! more: it starts them if they are not already running, and gets out of the
//! way.  A settings change is theirs to notice, not a reason for the shell to
//! restart them.
//!
//! The one thing the shell still does is forward a verb a keybinding or a
//! desktop-menu row asks for -- `chime --toggle`, `dusk --toggle` -- and print
//! the program's own answer.  No daemon code is linked here.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub struct Daemons {
    dusk: Option<Child>,
    mural: Option<Child>,
    chime: Option<Child>,
}

impl Daemons {
    /// Start each program that is not already running.
    pub fn start() -> Self {
        Self {
            dusk: spawn("DUSK_BIN", "dusk"),
            mural: spawn("MURAL_BIN", "mural"),
            chime: spawn("CHIME_BIN", "chime"),
        }
    }

    pub fn stop(&mut self) {
        stop(&mut self.dusk);
        stop(&mut self.mural);
        stop(&mut self.chime);
    }
}

impl Drop for Daemons {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Ask the running Chime to show or hide its centre.
pub fn toggle_chime() {
    if let Some(mut child) = spawn_with("CHIME_BIN", "chime", &["--toggle".to_owned()]) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Ask the running Dusk to flip its filter, and return the answer it gave.
///
/// The night light is Dusk's own setting now: this forwards the verb and
/// reports what the daemon said, including "no dusk is running" when there is
/// none, rather than pretending the shell knows the state.
pub fn toggle_dusk() -> String {
    let binary = binary_path("DUSK_BIN", "dusk");
    let output = Command::new(&binary)
        .arg("--toggle")
        .stdin(Stdio::null())
        .output();

    match output {
        Ok(output) => {
            let text = if output.status.success() {
                &output.stdout
            } else {
                &output.stderr
            };
            let text = String::from_utf8_lossy(text).trim().to_owned();

            if text.is_empty() {
                if output.status.success() {
                    "night light: toggled\n".to_owned()
                } else {
                    format!("night light: dusk exited ({})\n", output.status)
                }
            } else {
                format!("{text}\n")
            }
        }
        Err(error) => format!(
            "night light: could not run {} ({}): {error}\n",
            binary.display(),
            binary.display()
        ),
    }
}

fn spawn(env: &str, program: &str) -> Option<Child> {
    spawn_with(env, program, &[])
}

fn spawn_with(env: &str, program: &str, args: &[String]) -> Option<Child> {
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

#[cfg(test)]
mod tests {
    use super::binary_path;

    #[test]
    fn a_program_is_found_through_its_environment_or_on_path() {
        let path = binary_path("CHIME_BIN_THAT_IS_NOT_SET", "chime");

        // No environment override in the test, so the name is what a PATH
        // lookup would receive.
        assert_eq!(path, std::path::PathBuf::from("chime"));
    }
}

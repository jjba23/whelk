// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! whelk's Rust shell.
//!
//! The crate is the whole installed shell: a GTK4 layer-shell surface set, a
//! small audited Guile boundary, the process supervisor and the policy modules
//! behind every bar reading.  The C implementation has been removed; the
//! configuration language and its data files are unchanged.

#![deny(unsafe_op_in_unsafe_fn)]

mod posix;

pub mod about;
pub mod bar;
pub mod bus;
pub mod cli;
pub mod clipboard;
pub mod command;
pub mod config;
pub mod daemons;
pub mod desktop;
pub mod desktopmenu;
pub mod format;
pub mod frost;
pub mod guile;
pub mod hasp;
pub mod hostinfo;
pub mod idle;
pub mod idlepolicy;
pub mod inhibitors;
pub mod json;
pub mod launchercfg;
pub mod level;
pub mod logind;
pub mod networkpanel;
pub mod nmcli;
pub mod osd;
pub mod power;
pub mod preferences;
pub mod session;
pub mod settings;
pub mod signals;
pub mod sources;
pub mod startmenu;
pub mod status;
pub mod style;
pub mod supervisor;
pub mod surfaces;
pub mod ui;
pub mod widgets;

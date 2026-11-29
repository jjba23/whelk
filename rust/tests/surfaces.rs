// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The shell side of [[file:docs/ipc.org][the control bus]].
//!
//! These tests exercise what a surface program would see: the three snapshots
//! in the runtime directory, the generation on `hello`, and the
//! `config-changed` event a reload pushes.  They need no display, no compositor
//! and no installed surface program, so they run in every gate.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use whelk_rs::bar::BarSettings;
use whelk_rs::bus::{ROLE_BAR, ROLE_LAUNCHER, ROLE_WIDGETS, Reply, Request, Responder};
use whelk_rs::config::LoadedConfig;
use whelk_rs::json::Json;
use whelk_rs::surfaces::{BAR_SNAPSHOT, LAUNCHER_SNAPSHOT, Surfaces, WIDGETS_SNAPSHOT};

fn responder(directory: &std::path::Path) -> Responder {
    let paths = whelk_rs::surfaces::SnapshotPaths::in_directory(directory);
    let socket = directory.join("bus.sock");

    Arc::new(move |request: Request| match request.method.as_str() {
        "hello" => whelk_rs::surfaces::hello_reply(&paths, &socket),
        "ping" => Reply::ok(Json::object_of(vec![("pong", Json::Bool(true))])),
        _ => Reply::error("unknown"),
    })
}

fn snapshot(directory: &std::path::Path, name: &str) -> Json {
    let text = std::fs::read_to_string(directory.join(name))
        .unwrap_or_else(|error| panic!("could not read {name}: {error}"));

    Json::parse(text.trim_end()).unwrap_or_else(|error| panic!("{name} is not JSON: {error}"))
}

fn send(stream: &mut UnixStream, request: &str) -> Json {
    stream
        .write_all(format!("{request}\n").as_bytes())
        .expect("the request is written");
    stream.flush().expect("the request is flushed");

    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let mut line = String::new();

    reader.read_line(&mut line).expect("a frame arrives");
    Json::parse(line.trim_end()).expect("the frame is JSON")
}

#[test]
fn publishing_writes_the_three_snapshots_with_one_generation() {
    let directory = tempfile::tempdir().expect("a runtime directory");
    let mut surfaces = Surfaces::start_in(directory.path(), responder(directory.path()));
    let mut loaded = LoadedConfig::fallback();

    loaded.bars = vec![BarSettings {
        name: "smoke".to_owned(),
        height: 40,
        ..BarSettings::default()
    }];

    surfaces.publish(&loaded, "/tmp/settings.scm");

    assert_eq!(surfaces.generation(), 1);

    for name in [BAR_SNAPSHOT, WIDGETS_SNAPSHOT, LAUNCHER_SNAPSHOT] {
        let document = snapshot(directory.path(), name);

        assert_eq!(
            document.get("version").and_then(Json::as_i64),
            Some(1),
            "{name} names its protocol version"
        );
        assert_eq!(
            document.get("generation").and_then(Json::as_i64),
            Some(1),
            "{name} carries the generation"
        );
        assert_eq!(document.get_str("config"), Some("/tmp/settings.scm"));
        assert_eq!(document.get_str("whelk"), Some(env!("CARGO_PKG_VERSION")));
    }

    let bar = snapshot(directory.path(), BAR_SNAPSHOT);
    let first = bar
        .get("bars")
        .and_then(|bars| bars.at(0))
        .expect("one bar");

    assert_eq!(first.get_str("name"), Some("smoke"));
    assert_eq!(first.get("height").and_then(Json::as_i64), Some(40));
    assert_eq!(first.get_str("widget_id"), Some("whelk-smoke"));
    assert!(
        first
            .get_str("host_css")
            .is_some_and(|css| css.contains("whelk-smoke"))
    );
}

#[test]
fn a_reload_bumps_the_generation_and_moves_the_snapshot() {
    let directory = tempfile::tempdir().expect("a runtime directory");
    let mut surfaces = Surfaces::start_in(directory.path(), responder(directory.path()));
    let loaded = LoadedConfig::fallback();

    surfaces.publish(&loaded, "one.scm");
    surfaces.publish(&loaded, "two.scm");

    assert_eq!(surfaces.generation(), 2);
    assert_eq!(
        snapshot(directory.path(), BAR_SNAPSHOT)
            .get("generation")
            .and_then(Json::as_i64),
        Some(2)
    );
    assert_eq!(
        snapshot(directory.path(), BAR_SNAPSHOT).get_str("config"),
        Some("two.scm")
    );
}

#[test]
fn hello_answers_with_the_generation_and_every_snapshot_path() {
    let directory = tempfile::tempdir().expect("a runtime directory");
    let mut surfaces = Surfaces::start_in(directory.path(), responder(directory.path()));

    surfaces.publish(&LoadedConfig::fallback(), "settings.scm");

    let socket = surfaces.paths().bar.with_file_name("bus.sock");
    let mut stream = UnixStream::connect(&socket).expect("the bus accepts");

    let reply = send(
        &mut stream,
        r#"{"id":1,"method":"hello","params":{"role":"bar"}}"#,
    );

    assert!(reply.get_bool("ok", false));

    let result = reply.get("result").expect("a result");

    // The bus fills in the shell's generation when the responder does not.
    assert_eq!(result.get("generation").and_then(Json::as_i64), Some(1));
    assert_eq!(
        result.get_str("bar"),
        Some(surfaces.paths().bar.to_str().expect("a UTF-8 path"))
    );
    assert!(result.get_str("launcher").is_some());
    assert!(result.get_str("widgets").is_some());
    assert!(surfaces.bus().expect("a bus").has_role(ROLE_BAR));
    assert!(!surfaces.bus().expect("a bus").has_role(ROLE_LAUNCHER));
    assert!(!surfaces.bus().expect("a bus").has_role(ROLE_WIDGETS));
}

#[test]
fn a_connected_bar_hears_the_reload() {
    let directory = tempfile::tempdir().expect("a runtime directory");
    let mut surfaces = Surfaces::start_in(directory.path(), responder(directory.path()));

    surfaces.publish(&LoadedConfig::fallback(), "settings.scm");

    let socket = surfaces.paths().bar.with_file_name("bus.sock");
    let mut stream = UnixStream::connect(&socket).expect("the bus accepts");

    send(
        &mut stream,
        r#"{"id":1,"method":"hello","params":{"role":"bar"}}"#,
    );

    surfaces.publish(&LoadedConfig::fallback(), "settings.scm");

    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let mut line = String::new();

    reader.read_line(&mut line).expect("the event arrives");

    let event = Json::parse(line.trim_end()).expect("the event is JSON");

    assert_eq!(event.get_str("event"), Some("config-changed"));
    assert_eq!(
        event
            .get("data")
            .and_then(|data| data.get("generation"))
            .and_then(Json::as_i64),
        Some(2)
    );
    assert_eq!(
        event.get("data").and_then(|data| data.get_str("bar")),
        Some(directory.path().join(BAR_SNAPSHOT).to_str().expect("UTF-8"))
    );
}

#[test]
fn quitting_stops_the_bus_and_leaves_nothing_running() {
    let directory = tempfile::tempdir().expect("a runtime directory");
    let mut surfaces = Surfaces::start_in(directory.path(), responder(directory.path()));
    let socket = directory.path().join("bus.sock");

    assert!(socket.exists());

    surfaces.quit();

    assert!(!socket.exists());
    assert!(surfaces.bus().is_none() || !surfaces.bus().expect("a bus").path().exists());
}

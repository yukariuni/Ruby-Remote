//! `ruby-remote` = panel, `view <number> <layout>` = viewer, `serve <layout>` = controlled side.
//! The panel starts both. `serve` writes H.264 in FLV on stdout and reads 5-byte input messages
//! [kind, a: u16 LE, b: u16 LE] on stdin; `net` carries them between the two PCs.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod client;
mod net;
mod panel;
#[cfg(unix)]
mod server;
#[cfg(windows)]
#[path = "server_windows.rs"]
mod server;
mod theme;

/// a, b = position on the screen, 0..=65535.
const MOTION: u8 = 0;
/// a = evdev code, b = pressed.
const BUTTON: u8 = 1;
/// a = axis (0 vertical, 1 horizontal), b = i16, 120 per wheel notch.
const SCROLL: u8 = 2;
/// a = evdev code, b = pressed.
const KEY: u8 = 3;
/// Let go of everything still held.
const RELEASE: u8 = 4;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["view", number, layout] => client::run(number, layout),
        ["serve", layout] => server::run(layout),
        [] => panel::run(),
        _ => Err("unknown command".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

//! One binary for the guest's varmint programs.
//!
//! `vm` is the user-facing command. The agent and the clipboard and cursor
//! helpers are hidden subcommands, so systemd, Hyprland and the host ui can
//! reach them without extra files or symlinks in the image.
use varmint_guest::{agent, clipboard, cursor, vm};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = arguments.first().cloned();
    let code = match command.as_deref() {
        Some("agent") => match agent::run() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("varmint-agent: {error}");
                1
            }
        },
        Some("clipboard") => clipboard::run(),
        Some("cursor") => match cursor::run() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("varmint-cursor: {error}");
                1
            }
        },
        _ => vm::run(arguments),
    };
    std::process::exit(code);
}

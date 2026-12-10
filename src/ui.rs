#![allow(dead_code)]

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use comfy_table::{Cell, ContentArrangement, Table, presets::ASCII_FULL_CONDENSED};

use crate::config::ColorMode;

/// The whole interface is deliberately ASCII: no box-drawing characters, no
/// icons, no Unicode arrows. It has to look right in a Linux TTY, over SSH, in
/// `script`, and in CI logs.
static COLOR: AtomicBool = AtomicBool::new(false);

pub fn init(no_color: bool) {
    let enabled = !no_color && std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal();
    COLOR.store(enabled, Ordering::Relaxed);
}

/// Apply the `[ui] color` setting after the configuration has been read.
/// `--no-color` and `NO_COLOR` always win.
pub fn apply_mode(mode: ColorMode, no_color: bool) {
    let enabled = if no_color || std::env::var_os("NO_COLOR").is_some() {
        false
    } else {
        match mode {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => io::stdout().is_terminal(),
        }
    };
    COLOR.store(enabled, Ordering::Relaxed);
}

fn paint(code: &str, text: &str) -> String {
    if COLOR.load(Ordering::Relaxed) {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(text: &str) -> String {
    paint("1", text)
}

pub fn brand(text: &str) -> String {
    bold(text)
}

pub fn accent(text: &str) -> String {
    paint("1;34", text)
}

pub fn dim(text: &str) -> String {
    paint("2", text)
}

/// Pad a label to a visible width, then dim it. Padding has to happen before
/// the escape sequences are added or the columns will drift.
pub fn label(text: &str, width: usize) -> String {
    dim(&format!("{text:<width$}"))
}

pub fn green(text: &str) -> String {
    paint("32", text)
}

pub fn yellow(text: &str) -> String {
    paint("33", text)
}

pub fn red(text: &str) -> String {
    paint("1;31", text)
}

pub fn cyan(text: &str) -> String {
    paint("36", text)
}

pub fn header() {
    println!(
        "{} {}",
        brand("rias"),
        dim(concat!("v", env!("CARGO_PKG_VERSION")))
    );
}

pub fn section(title: &str) {
    println!("\n{} {}", accent("==>"), bold(title));
}

pub fn ok(msg: &str) {
    println!("{} {}", green("  ok"), msg);
}

pub fn warn(msg: &str) {
    println!("{} {}", yellow("warn"), msg);
}

pub fn error(msg: &str) {
    eprintln!("{} {}", red("fail"), msg);
}

pub fn info(msg: &str) {
    println!("{} {}", accent("  ->"), msg);
}

pub fn human_size(bytes: i64) -> String {
    if bytes <= 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", units[unit])
    } else if value >= 100.0 {
        format!("{value:.0} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

pub fn human_time(ts: i64) -> String {
    if ts <= 0 {
        return "-".to_string();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// Truncate by characters, not bytes, so tables do not break on non-ASCII
/// descriptions.
pub fn truncate(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (index, character) in text.chars().enumerate() {
        if index >= max {
            out.push_str("...");
            break;
        }
        out.push(character);
    }
    out
}

pub fn terminal_width() -> u16 {
    terminal_size::terminal_size()
        .map(|(w, _)| w.0)
        .unwrap_or(100)
        .max(40)
}

pub fn new_table(headers: &[&str]) -> Table {
    let mut table = Table::new();
    table
        .load_preset(ASCII_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_width(terminal_width());
    table.set_header(headers.iter().map(|h| Cell::new(*h)).collect::<Vec<_>>());
    table
}

pub fn print_table(table: &Table) {
    println!("{table}");
}

pub fn prompt(text: &str) -> String {
    print!("{text}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    line.trim().to_string()
}

pub fn confirm(text: &str, default: bool) -> bool {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let answer = prompt(&format!("{} {} ", bold(text), hint));
        let answer = answer.trim().to_lowercase();
        if answer.is_empty() {
            return default;
        }
        match answer.as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => warn("please answer y or n"),
        }
    }
}

pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub fn require_yes(yes: bool, text: &str) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !is_interactive() {
        bail!("{text} (pass --yes to continue non-interactively)");
    }
    Ok(confirm(text, false))
}

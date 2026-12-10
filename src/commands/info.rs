use std::process::ExitCode;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::channel;
use crate::config::Config;
use crate::index::{Index, Package};
use crate::paths::RiasPaths;
use crate::ui;

#[derive(Debug, Serialize)]
struct InfoOutput {
    channel: String,
    package: Package,
}

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    package: &str,
    channel_arg: Option<&str>,
    json: bool,
) -> Result<ExitCode> {
    let term = package
        .trim()
        .strip_prefix("nixpkgs#")
        .unwrap_or(package.trim());
    if term.is_empty() {
        bail!("info needs a package name");
    }

    let channels = channel::channels_for(config, channel_arg)?;
    let mut missing = Vec::new();
    let mut found = None;

    for channel in &channels {
        let path = paths.channel_index(channel);
        if !path.is_file() {
            missing.push(channel.clone());
            continue;
        }
        let index = Index::open(&path)?;
        if let Some(package) = index.info(term)? {
            found = Some((channel.clone(), package));
            break;
        }
    }

    let Some((channel, package)) = found else {
        if missing.len() == channels.len() {
            bail!("no package indexes are synced; run `rias sync`");
        }
        bail!(
            "package {:?} was not found in {}",
            term,
            channels.join(", ")
        );
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&InfoOutput { channel, package })?
        );
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    ui::section(&package.attr);
    field("name", package.name.as_deref().unwrap_or("-"));
    field("version", package.version.as_deref().unwrap_or("-"));
    field("channel", &channel);
    field("description", package.description.as_deref().unwrap_or("-"));
    field("homepage", package.homepage.as_deref().unwrap_or("-"));
    field("license", package.license.as_deref().unwrap_or("-"));
    field(
        "main program",
        package.main_program.as_deref().unwrap_or("-"),
    );
    field("system", package.system.as_deref().unwrap_or("-"));
    field("outputs", &package.outputs_to_install.join(", "));
    field("position", package.position.as_deref().unwrap_or("-"));
    field("status", &status(&package));
    Ok(ExitCode::SUCCESS)
}

fn field(label: &str, value: &str) {
    println!("{} {}", ui::label(label, 14), value);
}

fn status(package: &Package) -> String {
    let mut flags = Vec::new();
    if !package.available {
        flags.push("unavailable");
    }
    if package.broken {
        flags.push("broken");
    }
    if package.unfree {
        flags.push("unfree");
    }
    if package.insecure {
        flags.push("insecure");
    }
    if package.unsupported {
        flags.push("unsupported");
    }
    if flags.is_empty() {
        "ok".to_string()
    } else {
        flags.join(", ")
    }
}

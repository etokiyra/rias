use std::process::ExitCode;

use anyhow::Result;

use crate::config::Config;
use crate::env;
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, State};
use crate::ui;

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    package: &str,
    download: bool,
    json: bool,
) -> Result<ExitCode> {
    let term = package
        .trim()
        .strip_prefix("nixpkgs#")
        .unwrap_or(package.trim());
    let state = State::open(paths, &config.env.name)?;
    let packages = state.current_packages(&config.env.name)?;
    let found = find_installed(&packages, term).ok_or_else(|| {
        if download {
            anyhow::anyhow!("{term:?} is not installed; run `rias install {term}` first")
        } else {
            anyhow::anyhow!("{term:?} is not installed")
        }
    })?;

    let files = env::package_files(found)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&files)?);
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    ui::section(&format!(
        "{} {}",
        found.attr,
        found.version.as_deref().unwrap_or("")
    ));
    for file in &files {
        println!("{file}");
    }
    ui::info(&format!("{} file(s)", files.len()));
    Ok(ExitCode::SUCCESS)
}

fn find_installed<'a>(
    packages: &'a [InstalledPackage],
    term: &str,
) -> Option<&'a InstalledPackage> {
    if let Some(package) = packages.iter().find(|package| package.attr == term) {
        return Some(package);
    }
    packages.iter().find(|package| {
        package
            .name
            .as_deref()
            .map(|name| {
                name == term
                    || name
                        .strip_prefix(term)
                        .is_some_and(|rest| rest.starts_with('-'))
            })
            .unwrap_or(false)
    })
}

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::config::Config;
use crate::env;
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, State};
use crate::ui;

#[derive(Debug, Serialize)]
struct OwnerOutput {
    path: String,
    package: InstalledPackage,
}

pub fn run(config: &Config, paths: &RiasPaths, path: &str, json: bool) -> Result<ExitCode> {
    let state = State::open(paths, &config.env.name)?;
    let packages = state.current_packages(&config.env.name)?;
    let query = Path::new(path);
    let mut candidates = vec![query.to_path_buf()];
    if query.is_relative() {
        candidates.push(paths.env_current(&config.env.name).join(query));
        candidates.push(PathBuf::from("/").join(query));
    }

    let mut owner = None;
    for candidate in &candidates {
        if let Some(package) = env::owner_of(&packages, candidate) {
            owner = Some(package);
            break;
        }
    }

    let Some(package) = owner else {
        bail!("no installed package owns {path:?}");
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&OwnerOutput {
                path: path.to_string(),
                package: package.clone(),
            })?
        );
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    ui::section("owner");
    println!("{} {}", ui::label("package", 10), package.attr);
    println!(
        "{} {}",
        ui::label("version", 10),
        package.version.as_deref().unwrap_or("-")
    );
    println!("{} {}", ui::label("store", 10), package.store_path);
    Ok(ExitCode::SUCCESS)
}

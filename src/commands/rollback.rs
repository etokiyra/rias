use std::path::Path;
use std::process::ExitCode;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::commands::install::add_gc_roots;
use crate::config::Config;
use crate::env;
use crate::nix::Nix;
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, State, StateLock};
use crate::ui;

#[derive(Debug, Serialize)]
struct RollbackReport {
    generation: Option<i64>,
    target: i64,
    dry_run: bool,
    packages: Vec<InstalledPackage>,
}

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    target: Option<u32>,
    yes: bool,
    dry_run: bool,
    json: bool,
) -> Result<ExitCode> {
    let _lock = StateLock::acquire(&paths.lock_file)?;
    let env_name = config.env.name.as_str();
    let mut state = State::open(paths, env_name)?;
    let current = state.current_generation(env_name)?;
    let target = match target {
        Some(target) => i64::from(target),
        None => current - 1,
    };

    if target <= 0 || target == current {
        bail!("no older generation to roll back to (current is {current})");
    }
    if !state.generation_exists(env_name, target)? {
        bail!("generation {target} does not exist");
    }

    let packages = state.generation_packages(env_name, target)?;
    for package in &packages {
        for output in package.outputs.values() {
            if !Path::new(output).exists() {
                bail!("cannot roll back: {} is missing from the store", output);
            }
        }
    }

    if !json {
        ui::header();
        ui::section("rollback plan");
        let mut table = ui::new_table(&["Package", "Version", "Channel"]);
        for package in &packages {
            table.add_row(vec![
                package.attr.clone(),
                package.version.clone().unwrap_or_default(),
                package.channel.clone(),
            ]);
        }
        ui::print_table(&table);
    }

    if dry_run {
        if json {
            print_report(&RollbackReport {
                generation: None,
                target,
                dry_run: true,
                packages,
            })?;
        } else {
            ui::info("dry run; nothing was changed");
        }
        return Ok(ExitCode::SUCCESS);
    }

    if !ui::require_yes(yes, &format!("switch to generation {target}?"))? {
        ui::info("cancelled");
        return Ok(ExitCode::SUCCESS);
    }

    let generation_id = state.next_generation(env_name)?;
    let generation = env::build_generation(paths, env_name, generation_id, &packages, config)?;
    let old_links = state.links(env_name)?;
    env::swap_current(paths, env_name, &generation.dir)?;
    let link_warnings =
        env::reconcile_links(paths, env_name, &old_links, &generation.links, false)?;
    let gc_warnings = Nix::detect(paths, config)
        .map(|nix| add_gc_roots(&nix, paths, env_name, generation_id, &packages))
        .unwrap_or_else(|error| vec![format!("could not add GC roots after rollback: {error:#}")]);
    let committed = state.commit(
        env_name,
        &packages,
        &generation.links,
        "rollback",
        Some(&format!("rolled back to generation {target}")),
    )?;

    if json {
        print_report(&RollbackReport {
            generation: Some(committed),
            target,
            dry_run: false,
            packages,
        })?;
    } else {
        for warning in link_warnings.into_iter().chain(gc_warnings) {
            ui::warn(&warning);
        }
        ui::section("rolled back");
        ui::ok(&format!("generation {committed} (from {target})"));
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &RollbackReport) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    Ok(())
}

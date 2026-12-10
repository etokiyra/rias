use std::fs;
use std::process::ExitCode;

use anyhow::Result;
use serde::Serialize;

use crate::commands::install::add_gc_roots;
use crate::config::Config;
use crate::nix::Nix;
use crate::paths::RiasPaths;
use crate::state::{State, StateLock};
use crate::ui;

#[derive(Debug, Serialize)]
struct GcReport {
    dry_run: bool,
    pruned_generations: Vec<i64>,
    dead_paths: Vec<String>,
}

pub fn clean(
    config: &Config,
    paths: &RiasPaths,
    all: bool,
    yes: bool,
    dry_run: bool,
    json: bool,
) -> Result<ExitCode> {
    let keep = if all {
        1
    } else {
        config.gc.keep_generations.max(1)
    };
    run_gc(config, paths, keep, yes, dry_run, json, "clean")
}

pub fn autoremove(
    config: &Config,
    paths: &RiasPaths,
    yes: bool,
    dry_run: bool,
    json: bool,
) -> Result<ExitCode> {
    run_gc(
        config,
        paths,
        config.gc.keep_generations.max(1),
        yes,
        dry_run,
        json,
        "autoremove",
    )
}

fn run_gc(
    config: &Config,
    paths: &RiasPaths,
    keep: usize,
    yes: bool,
    dry_run: bool,
    json: bool,
    command: &str,
) -> Result<ExitCode> {
    let nix = Nix::detect(paths, config)?;
    let _lock = StateLock::acquire(&paths.lock_file)?;
    let env_name = config.env.name.as_str();
    let mut state = State::open(paths, env_name)?;
    let prunable = state.prunable_generations(env_name, keep)?;

    if dry_run {
        let dead = nix.gc(true)?;
        if json {
            print_report(&GcReport {
                dry_run: true,
                pruned_generations: prunable,
                dead_paths: dead,
            })?;
        } else {
            ui::header();
            ui::section(&format!("{command} (dry run)"));
            ui::info(&format!("would prune {} generation(s)", prunable.len()));
            for path in &dead {
                println!("{path}");
            }
            ui::info(&format!("{} dead store path(s)", dead.len()));
        }
        return Ok(ExitCode::SUCCESS);
    }

    if !ui::require_yes(
        yes,
        &format!(
            "collect garbage and prune {} old generation(s)?",
            prunable.len()
        ),
    )? {
        ui::info("cancelled");
        return Ok(ExitCode::SUCCESS);
    }

    // Make sure the current generation has its own roots before old
    // generations (and their roots) are removed.
    let current_generation = state.current_generation(env_name)?;
    let current_packages = state.current_packages(env_name)?;
    let mut warnings = add_gc_roots(&nix, paths, env_name, current_generation, &current_packages);

    let pruned = state.prune_generations(env_name, keep)?;
    for generation in &pruned {
        let generation_dir = paths.env_generations(env_name).join(generation.to_string());
        let roots_dir = paths.gcroots_env(env_name).join(generation.to_string());
        let _ = fs::remove_dir_all(generation_dir);
        let _ = fs::remove_dir_all(roots_dir);
    }

    let dead = nix.gc(true)?;
    nix.gc(false)?;

    if json {
        print_report(&GcReport {
            dry_run: false,
            pruned_generations: pruned,
            dead_paths: dead,
        })?;
    } else {
        ui::header();
        ui::section(command);
        for warning in &warnings {
            ui::warn(warning);
        }
        warnings.clear();
        ui::ok(&format!("pruned {} generation(s)", pruned.len()));
        ui::ok(&format!("collected {} dead store path(s)", dead.len()));
    }
    Ok(ExitCode::SUCCESS)
}

pub fn orphans(config: &Config, paths: &RiasPaths, json: bool) -> Result<ExitCode> {
    let nix = Nix::detect(paths, config)?;
    let dead = nix.gc(true)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&dead)?);
        return Ok(ExitCode::SUCCESS);
    }
    ui::header();
    ui::section("orphans");
    for path in &dead {
        println!("{path}");
    }
    ui::info(&format!("{} dead store path(s)", dead.len()));
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &GcReport) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    Ok(())
}

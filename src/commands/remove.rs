use std::collections::HashSet;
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
struct RemoveReport {
    generation: Option<i64>,
    dry_run: bool,
    removed: Vec<InstalledPackage>,
}

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    packages: &[String],
    yes: bool,
    dry_run: bool,
    json: bool,
) -> Result<ExitCode> {
    let _lock = StateLock::acquire(&paths.lock_file)?;
    let env_name = config.env.name.as_str();
    let mut state = State::open(paths, env_name)?;
    let current = state.current_packages(env_name)?;

    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    for term in packages {
        let term = term.trim();
        let exact: Vec<&InstalledPackage> = current
            .iter()
            .filter(|package| package.attr == term)
            .collect();
        let matches: Vec<&InstalledPackage> = if exact.is_empty() {
            current
                .iter()
                .filter(|package| {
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
                .collect()
        } else {
            exact
        };

        if matches.is_empty() {
            bail!("{term:?} is not installed");
        }
        if matches.len() > 1 {
            let candidates = matches
                .iter()
                .map(|package| package.attr.clone())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("{term:?} is ambiguous; candidates: {candidates}");
        }
        let package = matches[0].clone();
        if seen.insert(package.attr.clone()) {
            targets.push(package);
        }
    }

    if targets.is_empty() {
        bail!("nothing to remove");
    }

    if !json {
        ui::header();
        ui::section("remove plan");
        let mut table = ui::new_table(&["Package", "Version", "Channel"]);
        for package in &targets {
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
            print_report(&RemoveReport {
                generation: None,
                dry_run: true,
                removed: targets,
            })?;
        } else {
            ui::info("dry run; nothing was changed");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let names = targets
        .iter()
        .map(|package| package.attr.clone())
        .collect::<Vec<_>>()
        .join(", ");
    if !ui::require_yes(yes, &format!("remove {names}?"))? {
        ui::info("cancelled");
        return Ok(ExitCode::SUCCESS);
    }

    let target_attrs: HashSet<&str> = targets
        .iter()
        .map(|package| package.attr.as_str())
        .collect();
    let new_packages: Vec<InstalledPackage> = current
        .into_iter()
        .filter(|package| !target_attrs.contains(package.attr.as_str()))
        .collect();

    let generation_id = state.next_generation(env_name)?;
    let generation = env::build_generation(paths, env_name, generation_id, &new_packages, config)?;
    let old_links = state.links(env_name)?;

    env::swap_current(paths, env_name, &generation.dir)?;
    let link_warnings =
        env::reconcile_links(paths, env_name, &old_links, &generation.links, false)?;
    let gc_warnings = Nix::detect(paths, config)
        .map(|nix| add_gc_roots(&nix, paths, env_name, generation_id, &new_packages))
        .unwrap_or_else(|error| vec![format!("could not add GC roots after removal: {error:#}")]);

    let committed = state.commit(
        env_name,
        &new_packages,
        &generation.links,
        "remove",
        Some(&names),
    )?;

    if json {
        print_report(&RemoveReport {
            generation: Some(committed),
            dry_run: false,
            removed: targets,
        })?;
    } else {
        for collision in &generation.collisions {
            ui::warn(collision);
        }
        for warning in link_warnings.into_iter().chain(gc_warnings) {
            ui::warn(&warning);
        }
        ui::section("removed");
        ui::ok(&format!("generation {committed}: removed {names}"));
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &RemoveReport) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    Ok(())
}

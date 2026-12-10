use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::process::ExitCode;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::channel;
use crate::commands::install::{Resolved, add_gc_roots, check_meta, installed_from_eval};
use crate::config::Config;
use crate::env;
use crate::index::Index;
use crate::nix::{EvalPackage, Nix};
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, State, StateLock};
use crate::ui;

#[derive(Debug, Clone)]
struct Upgrade {
    old: InstalledPackage,
    new: InstalledPackage,
    eval: EvalPackage,
}

#[derive(Debug, Serialize)]
struct UpgradeReport {
    generation: Option<i64>,
    dry_run: bool,
    download_only: bool,
    changed: Vec<InstalledPackage>,
    removed: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    config: &Config,
    paths: &RiasPaths,
    packages: &[String],
    prefer_unstable: bool,
    download_only: bool,
    prune: bool,
    allow_unfree: bool,
    allow_broken: bool,
    allow_insecure: bool,
    build: bool,
    dry_run: bool,
    offline: bool,
    json: bool,
) -> Result<ExitCode> {
    let _lock = StateLock::acquire(&paths.lock_file)?;
    let env_name = config.env.name.as_str();
    let mut state = State::open(paths, env_name)?;
    let current = state.current_packages(env_name)?;
    let targets = select_targets(&current, packages)?;

    if targets.is_empty() {
        if json {
            print_report(&UpgradeReport {
                generation: None,
                dry_run,
                download_only,
                changed: Vec::new(),
                removed: Vec::new(),
            })?;
        } else {
            ui::info("no explicit packages to upgrade");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let nix = Nix::detect(paths, config)?;
    let client = channel::client()?;
    let mut resolved = Vec::new();
    let mut removed = Vec::new();
    let mut warnings = Vec::new();

    for old in targets {
        let mut channels = Vec::new();
        if prefer_unstable {
            channels.push(config.channels.primary.clone());
        }
        if !channels.contains(&old.channel) {
            channels.push(old.channel.clone());
        }

        let mut found = None;
        for channel in channels {
            let path = paths.channel_index(&channel);
            if !path.is_file() {
                continue;
            }
            let index = Index::open(&path)?;
            if let Some(package) = index.info(&old.attr)? {
                found = Some(Resolved {
                    attr: package.attr.clone(),
                    channel: channel.clone(),
                    channel_rev: index.revision()?,
                    package,
                });
                break;
            }
        }

        match found {
            Some(resolved_package) => resolved.push((old, resolved_package)),
            None if prune => removed.push(old.attr),
            None => {
                warnings.push(format!("{} is no longer available; keeping it", old.attr));
            }
        }
    }

    let mut groups: BTreeMap<String, Vec<(InstalledPackage, Resolved)>> = BTreeMap::new();
    for (old, package) in resolved {
        groups
            .entry(package.channel.clone())
            .or_default()
            .push((old, package));
    }

    let mut upgrades = Vec::new();
    let mut failures = Vec::new();
    for (channel, group) in &groups {
        let revision = group
            .first()
            .map(|(_, package)| package.channel_rev.clone())
            .unwrap_or_default();
        let checkout = paths.channel_checkout(channel);
        if offline {
            let actual = fs::read_to_string(checkout.join(".git-revision")).unwrap_or_default();
            if actual.trim() != revision {
                bail!("the {channel} checkout is missing or stale and --offline was given");
            }
        } else {
            channel::ensure_checkout(&client, paths, channel, &revision)?;
        }

        let attrs: Vec<String> = group
            .iter()
            .map(|(_, package)| package.attr.clone())
            .collect();
        let eval = nix.eval(
            &checkout,
            &attrs,
            allow_unfree,
            allow_broken,
            allow_insecure,
        )?;
        if eval.len() != group.len() {
            bail!(
                "nix evaluated {} package(s), expected {}",
                eval.len(),
                group.len()
            );
        }
        for ((old, resolved), eval) in group.iter().zip(eval) {
            if !eval.ok {
                failures.push(resolved.attr.clone());
                continue;
            }
            if let Err(error) = check_meta(&eval, allow_unfree, allow_broken, allow_insecure) {
                failures.push(format!("{}: {error}", resolved.attr));
                continue;
            }
            let new = installed_from_eval(resolved, &eval, &old.reason, old.priority)?;
            upgrades.push(Upgrade {
                old: old.clone(),
                new,
                eval,
            });
        }
    }

    if !failures.is_empty() {
        bail!(
            "could not evaluate {} package(s): {}",
            failures.len(),
            failures.join(", ")
        );
    }

    let changed: Vec<&Upgrade> = upgrades
        .iter()
        .filter(|upgrade| upgrade.old.store_path != upgrade.new.store_path)
        .collect();
    let plan: Vec<&Upgrade> = upgrades
        .iter()
        .filter(|upgrade| {
            upgrade.old.store_path != upgrade.new.store_path
                || upgrade.old.channel != upgrade.new.channel
        })
        .collect();

    if !json {
        ui::header();
        for warning in &warnings {
            ui::warn(warning);
        }
        if plan.is_empty() {
            ui::info("everything is up to date");
        } else {
            ui::section("upgrade plan");
            let mut table = ui::new_table(&["Package", "Old", "New", "Channel"]);
            for upgrade in &plan {
                table.add_row(vec![
                    upgrade.new.attr.clone(),
                    upgrade.old.version.clone().unwrap_or_default(),
                    upgrade.new.version.clone().unwrap_or_default(),
                    upgrade.new.channel.clone(),
                ]);
            }
            ui::print_table(&table);
        }
    }

    if dry_run {
        if json {
            print_report(&UpgradeReport {
                generation: None,
                dry_run: true,
                download_only,
                changed: plan.iter().map(|upgrade| upgrade.new.clone()).collect(),
                removed,
            })?;
        } else {
            ui::info("dry run; nothing was downloaded or changed");
        }
        return Ok(ExitCode::SUCCESS);
    }

    if plan.is_empty() && removed.is_empty() {
        if json {
            print_report(&UpgradeReport {
                generation: None,
                dry_run: false,
                download_only,
                changed: Vec::new(),
                removed: Vec::new(),
            })?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    let generation_id = state.next_generation(env_name)?;
    if !changed.is_empty() {
        let mut outputs = BTreeSet::new();
        let mut drvs = BTreeSet::new();
        for upgrade in &changed {
            if upgrade.eval.outputs.is_empty() {
                if let Some(path) = &upgrade.eval.path {
                    outputs.insert(path.clone());
                }
            } else {
                outputs.extend(upgrade.eval.outputs.values().cloned());
            }
            if let Some(drv) = &upgrade.eval.drv {
                drvs.insert(drv.clone());
            }
        }
        let outputs: Vec<String> = outputs.into_iter().collect();
        let drvs: Vec<String> = drvs.into_iter().collect();
        let root = if download_only {
            paths
                .gcroots_env(env_name)
                .join("downloads")
                .join(chrono::Utc::now().timestamp().to_string())
        } else {
            paths
                .gcroots_env(env_name)
                .join(generation_id.to_string())
                .join("realise")
        };
        if !json {
            ui::section("download");
        }
        nix.realise(
            &outputs,
            &drvs,
            build || config.store.build,
            offline,
            Some(&root),
        )?;
    }

    if download_only {
        if json {
            print_report(&UpgradeReport {
                generation: None,
                dry_run: false,
                download_only: true,
                changed: plan.iter().map(|upgrade| upgrade.new.clone()).collect(),
                removed,
            })?;
        } else {
            ui::ok(&format!("downloaded {} upgrade(s)", plan.len()));
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut new_packages = current;
    for upgrade in &upgrades {
        if let Some(index) = new_packages
            .iter()
            .position(|package| package.attr == upgrade.new.attr)
        {
            new_packages[index] = upgrade.new.clone();
        }
    }
    for attr in &removed {
        new_packages.retain(|package| &package.attr != attr);
    }
    new_packages.sort_by(|left, right| left.attr.cmp(&right.attr));

    let generation = env::build_generation(paths, env_name, generation_id, &new_packages, config)?;
    let old_links = state.links(env_name)?;
    env::swap_current(paths, env_name, &generation.dir)?;
    let link_warnings =
        env::reconcile_links(paths, env_name, &old_links, &generation.links, false)?;
    let mut gc_warnings = add_gc_roots(&nix, paths, env_name, generation_id, &new_packages);
    gc_warnings.extend(generation.warnings.clone());

    let note = if plan.is_empty() {
        format!("removed {}", removed.join(", "))
    } else {
        format!(
            "upgraded {}",
            plan.iter()
                .map(|upgrade| upgrade.new.attr.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let committed = state.commit(
        env_name,
        &new_packages,
        &generation.links,
        "upgrade",
        Some(&note),
    )?;

    if json {
        print_report(&UpgradeReport {
            generation: Some(committed),
            dry_run: false,
            download_only: false,
            changed: plan.iter().map(|upgrade| upgrade.new.clone()).collect(),
            removed,
        })?;
    } else {
        for collision in &generation.collisions {
            ui::warn(collision);
        }
        for warning in link_warnings.into_iter().chain(gc_warnings) {
            ui::warn(&warning);
        }
        ui::section("upgraded");
        ui::ok(&format!(
            "generation {committed}: {} package(s) upgraded",
            plan.len()
        ));
    }
    Ok(ExitCode::SUCCESS)
}

fn select_targets(
    current: &[InstalledPackage],
    packages: &[String],
) -> Result<Vec<InstalledPackage>> {
    if packages.is_empty() {
        return Ok(current
            .iter()
            .filter(|package| package.reason == "explicit")
            .cloned()
            .collect());
    }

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
    Ok(targets)
}

fn print_report(report: &UpgradeReport) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    Ok(())
}

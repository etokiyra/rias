use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::channel;
use crate::config::Config;
use crate::env;
use crate::index::{Index, Package};
use crate::nix::{EvalPackage, Nix};
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, State, StateLock};
use crate::ui;

#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    pub(crate) attr: String,
    pub(crate) channel: String,
    pub(crate) channel_rev: String,
    pub(crate) package: Package,
}

#[derive(Debug, Clone)]
struct Planned {
    resolved: Resolved,
    eval: EvalPackage,
    installed: InstalledPackage,
}

#[derive(Debug, Serialize)]
struct InstallReport {
    generation: Option<i64>,
    download_only: bool,
    dry_run: bool,
    packages: Vec<InstalledPackage>,
    collisions: Vec<String>,
    warnings: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    config: &Config,
    paths: &RiasPaths,
    packages: &[String],
    download_only: bool,
    reinstall: bool,
    build: bool,
    no_links: bool,
    as_deps: bool,
    allow_unfree: bool,
    allow_broken: bool,
    allow_insecure: bool,
    priority: u8,
    dry_run: bool,
    offline: bool,
    json: bool,
    channel_arg: Option<&str>,
) -> Result<ExitCode> {
    let _lock = StateLock::acquire(&paths.lock_file)?;
    let env_name = config.env.name.as_str();
    let mut state = State::open(paths, env_name)?;
    let current = state.current_packages(env_name)?;
    let resolved = resolve_all(config, paths, packages, channel_arg)?;

    let nix = Nix::detect(paths, config)?;
    let client = channel::client()?;
    let mut groups: BTreeMap<String, Vec<Resolved>> = BTreeMap::new();
    for package in &resolved {
        groups
            .entry(package.channel.clone())
            .or_default()
            .push(package.clone());
    }

    let mut planned = Vec::new();
    let mut failures = Vec::new();
    for (channel, group) in &groups {
        let revision = group
            .first()
            .map(|package| package.channel_rev.clone())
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

        let attrs: Vec<String> = group.iter().map(|package| package.attr.clone()).collect();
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

        for (resolved, eval) in group.iter().zip(eval) {
            if !eval.ok {
                failures.push(resolved.attr.clone());
                continue;
            }
            if eval.attr != resolved.attr {
                failures.push(format!("{}: evaluated as {}", resolved.attr, eval.attr));
                continue;
            }
            if let Err(error) = check_meta(&eval, allow_unfree, allow_broken, allow_insecure) {
                failures.push(format!("{}: {error}", resolved.attr));
                continue;
            }
            let installed = installed_from_eval(
                resolved,
                &eval,
                if as_deps { "dependency" } else { "explicit" },
                priority as i64,
            )?;
            planned.push(Planned {
                resolved: resolved.clone(),
                eval,
                installed,
            });
        }
    }

    if !failures.is_empty() {
        bail!(
            "could not prepare {} package(s): {}\n\
             hints: unfree/broken packages need --allow-unfree/--allow-broken; \
             a cache miss needs --build",
            failures.len(),
            failures.join(", ")
        );
    }

    if !json {
        ui::header();
        ui::section(if download_only {
            "prefetch plan"
        } else {
            "install plan"
        });
        let mut table = ui::new_table(&["Package", "Version", "Channel", "Reason"]);
        for plan in &planned {
            table.add_row(vec![
                plan.resolved.attr.clone(),
                plan.installed.version.clone().unwrap_or_default(),
                plan.resolved.channel.clone(),
                plan.installed.reason.clone(),
            ]);
        }
        ui::print_table(&table);
        if !offline {
            let store_paths: Vec<String> = planned
                .iter()
                .map(|plan| plan.installed.store_path.clone())
                .collect();
            if let Ok(Some(bytes)) = nix.closure_size(&store_paths) {
                if bytes >= 100 * 1024 * 1024 {
                    ui::info(&format!(
                        "runtime closure: ~{} including dependencies",
                        ui::human_size(bytes as i64)
                    ));
                }
            }
        }
    }

    let current_by_attr: BTreeMap<&str, &InstalledPackage> = current
        .iter()
        .map(|package| (package.attr.as_str(), package))
        .collect();
    let mut changed = !reinstall;
    for plan in &planned {
        if let Some(existing) = current_by_attr.get(plan.resolved.attr.as_str()) {
            if existing.store_path != plan.installed.store_path {
                changed = true;
            }
        } else {
            changed = true;
        }
    }

    if dry_run {
        if json {
            print_report(&InstallReport {
                generation: None,
                download_only,
                dry_run: true,
                packages: planned.iter().map(|plan| plan.installed.clone()).collect(),
                collisions: Vec::new(),
                warnings: Vec::new(),
            })?;
        } else {
            ui::info("dry run; nothing was downloaded or changed");
        }
        return Ok(ExitCode::SUCCESS);
    }

    if !changed && !download_only {
        if json {
            print_report(&InstallReport {
                generation: None,
                download_only,
                dry_run: false,
                packages: planned.iter().map(|plan| plan.installed.clone()).collect(),
                collisions: Vec::new(),
                warnings: Vec::new(),
            })?;
        } else {
            ui::info("already installed and up to date");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut outputs = BTreeSet::new();
    let mut drvs = BTreeSet::new();
    for plan in &planned {
        if plan.eval.outputs.is_empty() {
            if let Some(path) = &plan.eval.path {
                outputs.insert(path.clone());
            }
        } else {
            outputs.extend(plan.eval.outputs.values().cloned());
        }
        if let Some(drv) = &plan.eval.drv {
            drvs.insert(drv.clone());
        }
    }
    let outputs: Vec<String> = outputs.into_iter().collect();
    let drvs: Vec<String> = drvs.into_iter().collect();
    let generation_id = state.next_generation(env_name)?;

    if !json {
        ui::section("download");
    }
    let realise_root = if download_only {
        Some(
            paths
                .gcroots_env(env_name)
                .join("downloads")
                .join(chrono::Utc::now().timestamp().to_string()),
        )
    } else {
        Some(
            paths
                .gcroots_env(env_name)
                .join(generation_id.to_string())
                .join("realise"),
        )
    };
    nix.realise(
        &outputs,
        &drvs,
        build || config.store.build,
        offline,
        realise_root.as_deref(),
    )?;

    if download_only {
        if json {
            print_report(&InstallReport {
                generation: None,
                download_only: true,
                dry_run: false,
                packages: planned.iter().map(|plan| plan.installed.clone()).collect(),
                collisions: Vec::new(),
                warnings: Vec::new(),
            })?;
        } else {
            ui::ok(&format!("downloaded {} package(s)", planned.len()));
        }
        return Ok(ExitCode::SUCCESS);
    }

    let mut new_packages = current.clone();
    for plan in &planned {
        match new_packages
            .iter()
            .position(|package| package.attr == plan.resolved.attr)
        {
            Some(index) => new_packages[index] = plan.installed.clone(),
            None => new_packages.push(plan.installed.clone()),
        }
    }
    new_packages.sort_by(|left, right| left.attr.cmp(&right.attr));

    let generation = env::build_generation(paths, env_name, generation_id, &new_packages, config)?;

    let old_links = state.links(env_name)?;
    let desired_links = if no_links || as_deps {
        old_links.clone()
    } else {
        generation.links.clone()
    };

    env::swap_current(paths, env_name, &generation.dir)?;
    let link_warnings = env::reconcile_links(paths, env_name, &old_links, &desired_links, false)?;

    let mut warnings = generation.warnings.clone();
    warnings.extend(link_warnings);
    warnings.extend(add_gc_roots(
        &nix,
        paths,
        env_name,
        generation_id,
        &new_packages,
    ));

    let note = planned
        .iter()
        .map(|plan| plan.resolved.attr.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let committed = state.commit(
        env_name,
        &new_packages,
        &desired_links,
        "install",
        Some(&note),
    )?;

    if json {
        print_report(&InstallReport {
            generation: Some(committed),
            download_only: false,
            dry_run: false,
            packages: planned.iter().map(|plan| plan.installed.clone()).collect(),
            collisions: generation.collisions.clone(),
            warnings,
        })?;
    } else {
        for collision in &generation.collisions {
            ui::warn(collision);
        }
        for warning in &warnings {
            ui::warn(warning);
        }
        ui::section("installed");
        ui::ok(&format!(
            "generation {committed}: {} package(s)",
            planned.len()
        ));
        ui::info(&format!(
            "environment: {}",
            paths.env_current(env_name).display()
        ));
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_all(
    config: &Config,
    paths: &RiasPaths,
    terms: &[String],
    channel_arg: Option<&str>,
) -> Result<Vec<Resolved>> {
    let channels = channel::channels_for(config, channel_arg)?;
    let mut resolved = Vec::new();
    let mut missing = Vec::new();
    let mut indexes = 0usize;

    for term in terms {
        let term = term.trim();
        let term = term.strip_prefix("nixpkgs#").unwrap_or(term);
        if term.is_empty() {
            bail!("empty package name");
        }
        let mut found = None;
        let mut suggestions = Vec::new();

        for channel in &channels {
            let path = paths.channel_index(channel);
            if !path.is_file() {
                continue;
            }
            indexes += 1;
            let index = Index::open(&path)?;
            if let Some(package) = index.info(term)? {
                found = Some(Resolved {
                    attr: package.attr.clone(),
                    channel: channel.clone(),
                    channel_rev: index.revision()?,
                    package,
                });
                break;
            }
            if suggestions.is_empty() {
                suggestions = index
                    .search(term, 5, false)?
                    .into_iter()
                    .map(|package| package.attr)
                    .collect();
            }
        }

        if let Some(package) = found {
            resolved.push(package);
        } else {
            missing.push((term.to_string(), suggestions));
        }
    }

    if indexes == 0 {
        bail!("no package indexes are synced; run `rias sync`");
    }
    if !missing.is_empty() {
        let lines: Vec<String> = missing
            .into_iter()
            .map(|(term, suggestions)| {
                if suggestions.is_empty() {
                    format!("{term} (not found)")
                } else {
                    format!("{term} (did you mean: {})", suggestions.join(", "))
                }
            })
            .collect();
        bail!("could not resolve: {}", lines.join("; "));
    }

    let mut seen = HashSet::new();
    resolved.retain(|package| seen.insert(package.attr.clone()));
    Ok(resolved)
}

pub(crate) fn check_meta(
    eval: &EvalPackage,
    allow_unfree: bool,
    allow_broken: bool,
    allow_insecure: bool,
) -> Result<()> {
    if !eval.available {
        bail!("not available for this system");
    }
    if eval.unsupported {
        bail!("unsupported on this system");
    }
    if eval.broken && !allow_broken {
        bail!("marked broken; use --allow-broken");
    }
    if eval.unfree && !allow_unfree {
        bail!("unfree; use --allow-unfree");
    }
    if eval.insecure && !allow_insecure {
        bail!("marked insecure; use --allow-insecure");
    }
    if eval.path.is_none() && eval.outputs.is_empty() {
        bail!("evaluation produced no output path");
    }
    Ok(())
}

pub(crate) fn installed_from_eval(
    resolved: &Resolved,
    eval: &EvalPackage,
    reason: &str,
    priority: i64,
) -> Result<InstalledPackage> {
    let mut outputs = eval.outputs.clone();
    if outputs.is_empty() {
        if let Some(path) = &eval.path {
            outputs.insert("out".to_string(), path.clone());
        }
    }
    let store_path = eval
        .path
        .clone()
        .or_else(|| outputs.get("out").cloned())
        .or_else(|| outputs.values().next().cloned())
        .context("evaluation produced no output path")?;
    let mut outputs_to_install = eval.outputs_to_install.clone();
    if outputs_to_install.is_empty() {
        outputs_to_install.push("out".to_string());
    }
    let name = eval
        .name
        .clone()
        .or_else(|| match (&eval.pname, &eval.version) {
            (Some(pname), Some(version)) => Some(format!("{pname}-{version}")),
            (Some(pname), None) => Some(pname.clone()),
            _ => None,
        });
    Ok(InstalledPackage {
        attr: resolved.attr.clone(),
        name,
        version: eval.version.clone(),
        store_path,
        outputs,
        outputs_to_install,
        main_program: eval
            .main_program
            .clone()
            .or_else(|| resolved.package.main_program.clone()),
        reason: reason.to_string(),
        channel: resolved.channel.clone(),
        channel_rev: resolved.channel_rev.clone(),
        priority,
        installed_at: chrono::Utc::now().timestamp(),
    })
}

pub(crate) fn add_gc_roots(
    nix: &Nix,
    paths: &RiasPaths,
    env: &str,
    generation: i64,
    packages: &[InstalledPackage],
) -> Vec<String> {
    let mut warnings = Vec::new();
    let base = paths.gcroots_env(env).join(generation.to_string());
    for package in packages {
        let outputs = if package.outputs_to_install.is_empty() {
            vec!["out".to_string()]
        } else {
            package.outputs_to_install.clone()
        };
        for output in outputs {
            let Some(store_path) = package.outputs.get(&output) else {
                continue;
            };
            let name = format!("{}-{output}", sanitize(&package.attr));
            let root = base.join(name);
            if let Err(error) = nix.add_gc_root(&root, store_path) {
                warnings.push(format!(
                    "could not add a GC root for {}: {error:#}",
                    package.attr
                ));
            }
        }
    }
    warnings
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn print_report(report: &InstallReport) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    Ok(())
}

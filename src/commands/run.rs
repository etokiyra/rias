use std::collections::BTreeSet;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Result, bail};

use crate::channel;
use crate::commands::install::check_meta;
use crate::config::Config;
use crate::index::{Index, Package};
use crate::nix::Nix;
use crate::paths::RiasPaths;

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    package: &str,
    args: &[String],
    offline: bool,
    channel_arg: Option<&str>,
) -> Result<ExitCode> {
    let term = package
        .trim()
        .strip_prefix("nixpkgs#")
        .unwrap_or(package.trim());
    if term.is_empty() {
        bail!("run needs a package name");
    }

    let channels = channel::channels_for(config, channel_arg)?;
    let mut found: Option<(String, String, Package)> = None;
    for channel in &channels {
        let path = paths.channel_index(channel);
        if !path.is_file() {
            continue;
        }
        let index = Index::open(&path)?;
        if let Some(package) = index.info(term)? {
            found = Some((channel.clone(), index.revision()?, package));
            break;
        }
    }
    let Some((channel, revision, package)) = found else {
        bail!("package {term:?} was not found in the synced indexes");
    };

    let nix = Nix::detect(paths, config)?;
    let client = channel::client()?;
    let checkout = paths.channel_checkout(&channel);
    if offline {
        let actual = fs::read_to_string(checkout.join(".git-revision")).unwrap_or_default();
        if actual.trim() != revision {
            bail!("the {channel} checkout is missing or stale and --offline was given");
        }
    } else {
        channel::ensure_checkout(&client, paths, &channel, &revision)?;
    }

    let mut eval = nix.eval(
        &checkout,
        std::slice::from_ref(&package.attr),
        config.store.allow_unfree,
        config.store.allow_broken,
        config.store.allow_insecure,
    )?;
    let eval = eval
        .pop()
        .ok_or_else(|| anyhow::anyhow!("nix produced no evaluation result"))?;
    if !eval.ok {
        bail!("could not evaluate {}", package.attr);
    }
    check_meta(
        &eval,
        config.store.allow_unfree,
        config.store.allow_broken,
        config.store.allow_insecure,
    )?;

    let mut outputs = BTreeSet::new();
    if eval.outputs.is_empty() {
        if let Some(path) = &eval.path {
            outputs.insert(path.clone());
        }
    } else {
        outputs.extend(eval.outputs.values().cloned());
    }
    let drvs: Vec<String> = eval.drv.clone().into_iter().collect();
    let root = paths
        .gcroots_env(&config.env.name)
        .join("run")
        .join(chrono::Utc::now().timestamp().to_string());
    nix.realise(
        &outputs.into_iter().collect::<Vec<_>>(),
        &drvs,
        config.store.build,
        offline,
        Some(&root),
    )?;

    let output = eval
        .path
        .clone()
        .or_else(|| eval.outputs.get("out").cloned())
        .or_else(|| eval.outputs.values().next().cloned())
        .ok_or_else(|| anyhow::anyhow!("package has no output path"))?;
    let main = eval
        .main_program
        .clone()
        .or(package.main_program.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{} has no mainProgram; pass an explicit command with `-- <cmd>`",
                package.attr
            )
        })?;
    let bin = Path::new(&output).join("bin");

    let (program, arguments): (PathBuf, Vec<String>) = if args.is_empty() {
        (bin.join(&main), Vec::new())
    } else {
        let candidate = Path::new(&args[0]);
        let candidate_path = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            bin.join(candidate)
        };
        if candidate_path.is_file() {
            (candidate_path, args[1..].to_vec())
        } else {
            (bin.join(&main), args.to_vec())
        }
    };

    if !program.is_file() {
        bail!("{} is not an executable in {}", program.display(), output);
    }
    let error = Command::new(&program).args(&arguments).exec();
    bail!("failed to execute {}: {error}", program.display())
}

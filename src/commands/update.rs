use std::process::ExitCode;

use anyhow::Result;

use crate::commands;
use crate::config::Config;
use crate::paths::RiasPaths;

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    channel_arg: Option<&str>,
    download_only: bool,
    dry_run: bool,
    offline: bool,
    json: bool,
) -> Result<ExitCode> {
    let code = commands::sync::run(config, paths, channel_arg, false, dry_run, offline, json)?;
    if code != ExitCode::SUCCESS {
        return Ok(code);
    }

    commands::upgrade::run(
        config,
        paths,
        &[],
        false,
        download_only,
        false,
        config.store.allow_unfree,
        config.store.allow_broken,
        config.store.allow_insecure,
        config.store.build,
        dry_run,
        offline,
        json,
    )
}

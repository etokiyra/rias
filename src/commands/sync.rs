use std::process::ExitCode;

use anyhow::Result;
use serde::Serialize;

use crate::channel::{self, SyncOutcome, SyncStatus};
use crate::config::Config;
use crate::paths::RiasPaths;
use crate::ui;

#[derive(Debug, Serialize)]
struct SyncError {
    channel: String,
    error: String,
}

#[derive(Debug, Serialize)]
struct SyncReport {
    outcomes: Vec<SyncOutcome>,
    errors: Vec<SyncError>,
}

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    channel_arg: Option<&str>,
    force: bool,
    dry_run: bool,
    offline: bool,
    json: bool,
) -> Result<ExitCode> {
    let channels = channel::channels_for(config, channel_arg)?;
    let client = channel::client()?;
    let primary = config.channels.primary.clone();

    let mut outcomes = Vec::new();
    let mut errors = Vec::new();

    for channel in &channels {
        if !json {
            ui::section(&format!("sync {channel}"));
        }
        let with_checkout = channel == &primary;
        match channel::sync_channel(
            &client,
            paths,
            config,
            channel,
            channel::SyncOptions {
                force,
                dry_run,
                offline,
                with_checkout,
            },
        ) {
            Ok(outcome) => {
                if !json {
                    print_outcome(&outcome);
                }
                outcomes.push(outcome);
            }
            Err(error) => {
                if !json {
                    ui::warn(&format!("{channel}: {error:#}"));
                }
                errors.push(SyncError {
                    channel: channel.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
    }

    let failed = !errors.is_empty();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&SyncReport { outcomes, errors })?
        );
    } else if errors.is_empty() {
        ui::info("sync complete");
    } else {
        ui::info(&format!("sync finished with {} error(s)", errors.len()));
    }

    if failed {
        Ok(ExitCode::FAILURE)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn print_outcome(outcome: &SyncOutcome) {
    let revision = short_revision(&outcome.revision);
    match outcome.status {
        SyncStatus::Skipped => ui::ok(&format!(
            "up to date at {revision} ({} packages)",
            outcome.packages
        )),
        SyncStatus::Built => {
            ui::ok(&format!(
                "indexed {} packages at {revision}",
                outcome.packages
            ));
            if outcome.checkout {
                ui::ok("nixpkgs checkout ready");
            }
        }
        SyncStatus::WouldBuild => ui::info(&format!("would rebuild the index at {revision}")),
    }
}

fn short_revision(revision: &str) -> String {
    revision.chars().take(12).collect()
}

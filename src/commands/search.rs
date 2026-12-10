use std::collections::HashSet;
use std::process::ExitCode;

use anyhow::{Result, bail};
use serde::Serialize;

use crate::channel;
use crate::config::Config;
use crate::index::{Index, Package};
use crate::paths::RiasPaths;
use crate::ui;

#[derive(Debug, Serialize)]
struct Hit {
    channel: String,
    #[serde(flatten)]
    package: Package,
}

pub fn run(
    config: &Config,
    paths: &RiasPaths,
    query: &[String],
    limit: usize,
    all: bool,
    channel_arg: Option<&str>,
    json: bool,
) -> Result<ExitCode> {
    let term = query.join(" ");
    if term.trim().is_empty() {
        bail!("search needs a non-empty term");
    }

    let channels = channel::channels_for(config, channel_arg)?;
    let merge = channel_arg == Some("all");
    let mut hits: Vec<Hit> = Vec::new();
    let mut used = Vec::new();
    let mut available_indexes = 0usize;

    for channel in &channels {
        let path = paths.channel_index(channel);
        if !path.is_file() {
            if channels.len() == 1 || merge {
                bail!("channel {channel} is not synced; run `rias sync --channel {channel}`");
            }
            ui::warn(&format!("channel {channel} is not synced; skipping"));
            continue;
        }
        available_indexes += 1;

        let index = Index::open(&path)?;
        let results = index.search(&term, limit, all)?;
        if results.is_empty() {
            continue;
        }

        used.push(channel.clone());
        hits.extend(results.into_iter().map(|package| Hit {
            channel: channel.clone(),
            package,
        }));

        if !merge {
            break;
        }
        if hits.len() >= limit {
            break;
        }
    }

    if available_indexes == 0 {
        bail!("no package indexes are synced; run `rias sync`");
    }

    if merge {
        let mut seen = HashSet::new();
        hits.retain(|hit| seen.insert(hit.package.attr.clone()));
    }
    hits.truncate(limit);

    if hits.is_empty() {
        if json {
            println!("[]");
        } else {
            ui::header();
            ui::info(&format!("no packages found for {:?}", term));
        }
        return Ok(ExitCode::SUCCESS);
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&hits)?);
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    if !merge && used.len() == 1 && used[0] != channels[0] {
        ui::info(&format!(
            "no results in {}; showing {}",
            channels[0], used[0]
        ));
    }

    let mut table = ui::new_table(&["Package", "Version", "Channel", "Description"]);
    for hit in &hits {
        table.add_row(vec![
            hit.package.attr.clone(),
            hit.package.version.clone().unwrap_or_default(),
            hit.channel.clone(),
            ui::truncate(hit.package.description.as_deref().unwrap_or_default(), 72),
        ]);
    }
    ui::print_table(&table);
    ui::info(&format!("{} result(s)", hits.len()));
    Ok(ExitCode::SUCCESS)
}

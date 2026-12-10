use std::process::ExitCode;

use anyhow::Result;

use crate::config::Config;
use crate::paths::RiasPaths;
use crate::state::State;
use crate::ui;

pub fn run(config: &Config, paths: &RiasPaths, json: bool) -> Result<ExitCode> {
    let state = State::open(paths, &config.env.name)?;
    let packages = state.current_packages(&config.env.name)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&packages)?);
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    if packages.is_empty() {
        ui::info("no packages are installed");
        return Ok(ExitCode::SUCCESS);
    }

    let mut table = ui::new_table(&["Package", "Version", "Channel", "Reason"]);
    for package in &packages {
        table.add_row(vec![
            package.attr.clone(),
            package.version.clone().unwrap_or_default(),
            package.channel.clone(),
            package.reason.clone(),
        ]);
    }
    ui::print_table(&table);
    ui::info(&format!("{} package(s)", packages.len()));
    Ok(ExitCode::SUCCESS)
}

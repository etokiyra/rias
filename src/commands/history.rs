use std::process::ExitCode;

use anyhow::Result;

use crate::config::Config;
use crate::paths::RiasPaths;
use crate::state::State;
use crate::ui;

pub fn run(config: &Config, paths: &RiasPaths, limit: usize, json: bool) -> Result<ExitCode> {
    let state = State::open(paths, &config.env.name)?;
    let generations = state.history(&config.env.name, limit)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&generations)?);
        return Ok(ExitCode::SUCCESS);
    }

    ui::header();
    if generations.is_empty() {
        ui::info("no generations yet");
        return Ok(ExitCode::SUCCESS);
    }

    let current = state.current_generation(&config.env.name)?;
    let mut table = ui::new_table(&["Gen", "Date", "Action", "Note"]);
    for generation in &generations {
        table.add_row(vec![
            if generation.id == current {
                format!("{} (current)", generation.id)
            } else {
                generation.id.to_string()
            },
            ui::human_time(generation.created_at),
            generation.action.clone(),
            ui::truncate(generation.note.as_deref().unwrap_or_default(), 60),
        ]);
    }
    ui::print_table(&table);
    Ok(ExitCode::SUCCESS)
}

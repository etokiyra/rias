use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::config::{Config, config_files};
use crate::index::Index;
use crate::paths::RiasPaths;
use crate::ui;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Serialize)]
struct Report {
    checks: Vec<Check>,
    failures: usize,
    warnings: usize,
}

pub fn run(paths: &RiasPaths, config: &Config, json: bool, fix: bool) -> Result<ExitCode> {
    if fix {
        paths.ensure()?;
        if !config.env.link_dir.exists() {
            fs::create_dir_all(&config.env.link_dir)
                .with_context(|| format!("creating {}", config.env.link_dir.display()))?;
        }
    }

    let checks = collect(paths, config);
    let failures = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warnings = checks.iter().filter(|c| c.status == Status::Warn).count();
    let report = Report {
        checks,
        failures,
        warnings,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        ui::header();
        ui::section("doctor");
        for check in &report.checks {
            let line = format!("{:<18} {}", check.name, check.detail);
            match check.status {
                Status::Ok => ui::ok(&line),
                Status::Warn => println!("{} {}", ui::yellow("warn"), line),
                Status::Fail => println!("{} {}", ui::red("fail"), line),
            }
        }
        ui::section("summary");
        if failures == 0 && warnings == 0 {
            ui::info("everything looks usable");
        } else {
            ui::info(&format!(
                "{} failure(s), {} warning(s)",
                report.failures, report.warnings
            ));
            if report.failures > 0 {
                ui::info("run `rias setup` to create the single-user store and indexes");
            }
        }
    }

    if failures == 0 {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn collect(paths: &RiasPaths, config: &Config) -> Vec<Check> {
    let mut checks = Vec::new();

    let platform_ok = cfg!(target_os = "linux");
    push(
        &mut checks,
        "platform",
        if platform_ok {
            Status::Ok
        } else {
            Status::Fail
        },
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    );

    if cfg!(target_os = "linux") && !matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
        push(
            &mut checks,
            "architecture",
            Status::Warn,
            format!(
                "{} is not part of the tested x86_64/aarch64 set",
                std::env::consts::ARCH
            ),
        );
    }

    let files = config_files();
    let existing: Vec<_> = files.iter().filter(|p| p.exists()).collect();
    push(
        &mut checks,
        "config",
        if existing.is_empty() {
            Status::Warn
        } else {
            Status::Ok
        },
        if existing.is_empty() {
            "no config file, built-in defaults in use".to_string()
        } else {
            existing
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        },
    );

    push(
        &mut checks,
        "data dir",
        dir_status(&paths.data_dir),
        paths.data_dir.display().to_string(),
    );
    push(
        &mut checks,
        "state db",
        if paths.state_db.exists() {
            Status::Ok
        } else {
            Status::Warn
        },
        if paths.state_db.exists() {
            paths.state_db.display().to_string()
        } else {
            "not initialized (run rias setup)".to_string()
        },
    );
    push(
        &mut checks,
        "cache dir",
        dir_status(&paths.cache_dir),
        paths.cache_dir.display().to_string(),
    );

    let link_dir = &config.env.link_dir;
    let link_status = if link_dir.is_dir() && dir_writable(link_dir) {
        Status::Ok
    } else {
        Status::Warn
    };
    push(
        &mut checks,
        "link dir",
        link_status,
        format!(
            "{}{}",
            link_dir.display(),
            if in_path(link_dir) {
                " (in PATH)"
            } else {
                " (not in PATH)"
            }
        ),
    );

    match crate::nix::find_nix(paths) {
        Some(nix) => match nix_version(&nix) {
            Ok(version) => push(
                &mut checks,
                "nix",
                Status::Ok,
                format!("{version} at {}", nix.display()),
            ),
            Err(err) => push(&mut checks, "nix", Status::Fail, err.to_string()),
        },
        None => push(
            &mut checks,
            "nix",
            Status::Fail,
            "nix not found on PATH (run rias setup)".to_string(),
        ),
    }

    let store = &config.store.dir;
    let store_path = store.join("store");
    if !store.exists() {
        push(
            &mut checks,
            "store",
            Status::Fail,
            format!("{} does not exist (run rias setup)", store.display()),
        );
    } else if !store_path.is_dir() {
        push(
            &mut checks,
            "store",
            Status::Fail,
            format!("{} is not a directory", store_path.display()),
        );
    } else if dir_writable(&store_path) {
        push(
            &mut checks,
            "store",
            Status::Ok,
            format!("{} (writable)", store_path.display()),
        );
    } else {
        push(
            &mut checks,
            "store",
            Status::Fail,
            format!(
                "{} is not writable; run rias setup for a single-user store",
                store_path.display()
            ),
        );
    }

    for channel in channel_names(config) {
        let index = paths.channel_index(channel);
        if !index.is_file() {
            push(
                &mut checks,
                "channel",
                Status::Warn,
                format!("{channel} not synced (run rias sync)"),
            );
            continue;
        }
        match Index::open(&index).and_then(|index| index.stats()) {
            Ok(stats) => push(
                &mut checks,
                "channel",
                Status::Ok,
                format!(
                    "{channel}: {} packages @ {} ({})",
                    stats.packages,
                    short_revision(&stats.revision),
                    ui::human_time(stats.built_at)
                ),
            ),
            Err(error) => push(
                &mut checks,
                "channel",
                Status::Fail,
                format!("{channel}: index unreadable: {error:#}"),
            ),
        }
    }

    let primary = &config.channels.primary;
    let checkout = paths.channel_checkout(primary);
    push(
        &mut checks,
        "nixpkgs",
        if checkout.exists() {
            Status::Ok
        } else {
            Status::Warn
        },
        if checkout.exists() {
            format!("{} -> {}", primary, checkout.display())
        } else {
            format!("{primary} checkout missing; the next install will fetch it")
        },
    );

    if !config.channels.pins.is_empty() {
        push(
            &mut checks,
            "pins",
            Status::Ok,
            config
                .channels
                .pins
                .iter()
                .map(|(channel, revision)| format!("{channel}@{revision}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }

    push(
        &mut checks,
        "downloads",
        Status::Ok,
        format!("{} parallel", config.downloads.parallel),
    );

    push(
        &mut checks,
        "bubblewrap",
        if which("bwrap").is_some() {
            Status::Ok
        } else {
            Status::Warn
        },
        if which("bwrap").is_some() {
            "available (optional; future run --isolate)".to_string()
        } else {
            "not found (optional)".to_string()
        },
    );

    let elev = which("sudo").or_else(|| which("doas"));
    push(
        &mut checks,
        "elevation",
        if elev.is_some() {
            Status::Ok
        } else {
            Status::Warn
        },
        match elev {
            Some(path) => format!("{}", path.display()),
            None => "neither sudo nor doas found; setup cannot create /nix".to_string(),
        },
    );

    checks
}

fn channel_names(config: &Config) -> Vec<&str> {
    let mut names = vec![config.channels.primary.as_str()];
    if let Some(fallback) = config.channels.fallback.as_deref() {
        names.push(fallback);
    }
    names
}

fn short_revision(revision: &str) -> String {
    revision.chars().take(12).collect()
}

fn push(checks: &mut Vec<Check>, name: &'static str, status: Status, detail: impl Into<String>) {
    checks.push(Check {
        name,
        status,
        detail: detail.into(),
    });
}

fn dir_status(path: &Path) -> Status {
    if path.is_dir() && dir_writable(path) {
        Status::Ok
    } else {
        Status::Warn
    }
}

fn nix_version(nix: &Path) -> Result<String> {
    let output = Command::new(nix)
        .arg("--version")
        .output()
        .with_context(|| format!("running {}", nix.display()))?;
    if !output.status.success() {
        anyhow::bail!("{} --version failed", nix.display());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next().unwrap_or("unknown").trim();
    Ok(line.to_string())
}

fn in_path(dir: &Path) -> bool {
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|entry| entry == dir))
        .unwrap_or(false)
}

fn which(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

#[cfg(unix)]
fn dir_writable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: cpath is a valid NUL-terminated C string for the duration of the
    // call and access(2) does not retain the pointer.
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn dir_writable(path: &Path) -> bool {
    path.is_dir()
}

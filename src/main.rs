mod channel;
mod commands;
mod config;
mod doctor;
mod env;
mod index;
mod nix;
mod paths;
mod state;
mod ui;

use std::io;
use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

use crate::config::Config;
use crate::paths::RiasPaths;

#[derive(Parser, Debug)]
#[command(
    name = "rias",
    version,
    propagate_version = true,
    disable_version_flag = true,
    about = "An imperative package manager for nixpkgs on any Linux distribution",
    long_about = None,
    arg_required_else_help = true,
    after_help = "Shortcuts (one letter means one thing):\n  -i install    -r remove    -s sync      -u upgrade    -su update\n  -f search     -q info      -l list      -p files      -w owns\n  -o orphans    -or autoremove    -c clean    -d doctor\n\nGlobal: -y/--yes, -n/--no-color, -v/--version, --json, --channel, --dry-run"
)]
#[allow(dead_code)]
struct Cli {
    /// Print version.
    #[arg(
        short = 'v',
        long = "version",
        action = clap::ArgAction::Version,
        required = false,
        global = true
    )]
    _version: Option<bool>,

    /// Disable coloured output.
    #[arg(long, short = 'n', global = true)]
    no_color: bool,

    /// Answer yes to prompts.
    #[arg(long, short = 'y', global = true)]
    yes: bool,

    /// Machine-readable output where supported.
    #[arg(long, global = true)]
    json: bool,

    /// Channel override: primary, fallback, all, or a configured channel name.
    #[arg(long, global = true, value_name = "CHANNEL")]
    channel: Option<String>,

    /// Print the plan without changing anything.
    #[arg(long, global = true)]
    dry_run: bool,

    /// Do not use the network.
    #[arg(long, global = true)]
    offline: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
#[allow(dead_code)]
enum Command {
    /// Search the local package index.
    #[command(alias = "find", alias = "f")]
    Search {
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Include broken, unfree and unsupported packages.
        #[arg(long)]
        all: bool,
    },

    /// Show package information.
    #[command(alias = "show", alias = "query", alias = "q")]
    Info { package: String },

    /// List installed packages.
    #[command(alias = "ls", alias = "l")]
    List,

    /// Install packages from nixpkgs.
    #[command(alias = "add", alias = "i")]
    Install {
        #[arg(required = true)]
        packages: Vec<String>,
        /// Only fetch the closure into the store.
        #[arg(long)]
        download_only: bool,
        /// Reinstall packages that are already up to date.
        #[arg(long)]
        reinstall: bool,
        /// Allow a source build when the binary cache misses.
        #[arg(long)]
        build: bool,
        /// Install into the environment without PATH/XDG links.
        #[arg(long = "no-links")]
        no_links: bool,
        /// Mark the packages as dependencies and skip external links.
        #[arg(long = "asdeps", alias = "as-deps")]
        as_deps: bool,
        #[arg(long)]
        allow_unfree: bool,
        #[arg(long)]
        allow_broken: bool,
        #[arg(long)]
        allow_insecure: bool,
        /// Collision priority; lower wins.
        #[arg(long, default_value_t = 5)]
        priority: u8,
    },

    /// Download package closures without installing them.
    #[command(alias = "warm", alias = "download")]
    Prefetch {
        #[arg(required = true)]
        packages: Vec<String>,
    },

    /// Remove packages from the environment.
    #[command(alias = "uninstall", alias = "rm", alias = "r")]
    Remove {
        #[arg(required = true)]
        packages: Vec<String>,
    },

    /// Download the channels and rebuild the indexes.
    #[command(alias = "s", alias = "refresh")]
    Sync {
        /// Rebuild even when the channel revision did not change.
        #[arg(long)]
        force: bool,
    },

    /// Sync, then upgrade.
    #[command(alias = "su")]
    Update {
        #[arg(long)]
        download_only: bool,
    },

    /// Upgrade installed packages from the synced indexes.
    #[command(alias = "u")]
    Upgrade {
        packages: Vec<String>,
        /// Migrate a fallback package to the primary channel when possible.
        #[arg(long)]
        prefer_unstable: bool,
        #[arg(long)]
        download_only: bool,
        /// Remove packages that disappeared or became unsupported.
        #[arg(long)]
        prune: bool,
        #[arg(long)]
        allow_unfree: bool,
        #[arg(long)]
        allow_broken: bool,
        #[arg(long)]
        allow_insecure: bool,
        /// Allow source builds on a cache miss.
        #[arg(long)]
        build: bool,
    },

    /// List the files installed by a package.
    #[command(alias = "filelist", alias = "paths", alias = "p")]
    Files {
        package: String,
        /// Fetch the package first if it is not installed.
        #[arg(long)]
        download: bool,
    },

    /// Show which package owns a path.
    #[command(alias = "whoowns", alias = "w")]
    Owns { path: String },

    /// List dead store paths and stale generations.
    #[command(alias = "orphan", alias = "o")]
    Orphans,

    /// Prune old generations and collect garbage.
    #[command(alias = "autoclean", alias = "or")]
    Autoremove,

    /// Collect garbage from the Nix store.
    #[command(alias = "c")]
    Clean {
        /// Also prune non-current generations.
        #[arg(long)]
        all: bool,
    },

    /// Run package-manager health checks.
    #[command(alias = "check", alias = "d")]
    Doctor {
        /// Create missing user-level directories.
        #[arg(long)]
        fix: bool,
    },

    /// Show environment generations.
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// Switch to an older generation.
    Rollback { generation: Option<u32> },

    /// Bootstrap Nix, directories, indexes and shell integration.
    Setup {
        /// Use the official multi-user installer.
        #[arg(long)]
        system: bool,
        /// Skip the initial index build.
        #[arg(long)]
        no_index: bool,
        /// Do not copy the rias binary into /usr/local/bin or ~/.local/bin.
        #[arg(long)]
        no_self_install: bool,
    },

    /// Run a package without installing it into the environment.
    Run {
        package: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },

    /// Generate shell completions.
    Completions { shell: Shell },
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Command::Search { .. } => "search",
            Command::Info { .. } => "info",
            Command::List => "list",
            Command::Install { .. } => "install",
            Command::Prefetch { .. } => "prefetch",
            Command::Remove { .. } => "remove",
            Command::Sync { .. } => "sync",
            Command::Update { .. } => "update",
            Command::Upgrade { .. } => "upgrade",
            Command::Files { .. } => "files",
            Command::Owns { .. } => "owns",
            Command::Orphans => "orphans",
            Command::Autoremove => "autoremove",
            Command::Clean { .. } => "clean",
            Command::Doctor { .. } => "doctor",
            Command::History { .. } => "history",
            Command::Rollback { .. } => "rollback",
            Command::Setup { .. } => "setup",
            Command::Run { .. } => "run",
            Command::Completions { .. } => "completions",
        }
    }
}

fn main() -> ExitCode {
    // Match normal Unix CLI behaviour: writing into `head` closes the pipe and
    // terminates quietly instead of panicking on EPIPE.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let cli = Cli::parse_from(translated_args(std::env::args().collect()));
    ui::init(cli.no_color);

    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            ui::error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Completions { shell } => {
            let mut command = Cli::command();
            clap_complete::generate(shell, &mut command, "rias", &mut io::stdout());
            Ok(ExitCode::SUCCESS)
        }
        command => {
            let config = Config::load()?;
            ui::apply_mode(config.ui.color, cli.no_color);
            let paths = RiasPaths::from_env();

            match command {
                Command::Search { query, limit, all } => commands::search::run(
                    &config,
                    &paths,
                    &query,
                    limit,
                    all,
                    cli.channel.as_deref(),
                    cli.json,
                ),
                Command::Info { package } => {
                    commands::info::run(&config, &paths, &package, cli.channel.as_deref(), cli.json)
                }
                Command::Sync { force } => commands::sync::run(
                    &config,
                    &paths,
                    cli.channel.as_deref(),
                    force,
                    cli.dry_run,
                    cli.offline,
                    cli.json,
                ),
                Command::Update { download_only } => commands::update::run(
                    &config,
                    &paths,
                    cli.channel.as_deref(),
                    download_only,
                    cli.dry_run,
                    cli.offline,
                    cli.json,
                ),
                Command::Upgrade {
                    packages,
                    prefer_unstable,
                    download_only,
                    prune,
                    allow_unfree,
                    allow_broken,
                    allow_insecure,
                    build,
                } => commands::upgrade::run(
                    &config,
                    &paths,
                    &packages,
                    prefer_unstable,
                    download_only,
                    prune,
                    allow_unfree || config.store.allow_unfree,
                    allow_broken || config.store.allow_broken,
                    allow_insecure || config.store.allow_insecure,
                    build || config.store.build,
                    cli.dry_run,
                    cli.offline,
                    cli.json,
                ),
                Command::Install {
                    packages,
                    download_only,
                    reinstall,
                    build,
                    no_links,
                    as_deps,
                    allow_unfree,
                    allow_broken,
                    allow_insecure,
                    priority,
                } => commands::install::run(
                    &config,
                    &paths,
                    &packages,
                    download_only,
                    reinstall,
                    build,
                    no_links,
                    as_deps,
                    allow_unfree || config.store.allow_unfree,
                    allow_broken || config.store.allow_broken,
                    allow_insecure || config.store.allow_insecure,
                    priority,
                    cli.dry_run,
                    cli.offline,
                    cli.json,
                    cli.channel.as_deref(),
                ),
                Command::Prefetch { packages } => commands::install::run(
                    &config,
                    &paths,
                    &packages,
                    true,
                    false,
                    false,
                    true,
                    false,
                    config.store.allow_unfree,
                    config.store.allow_broken,
                    config.store.allow_insecure,
                    5,
                    cli.dry_run,
                    cli.offline,
                    cli.json,
                    cli.channel.as_deref(),
                ),
                Command::Remove { packages } => commands::remove::run(
                    &config,
                    &paths,
                    &packages,
                    cli.yes,
                    cli.dry_run,
                    cli.json,
                ),
                Command::List => commands::list::run(&config, &paths, cli.json),
                Command::Files { package, download } => {
                    commands::files::run(&config, &paths, &package, download, cli.json)
                }
                Command::Owns { path } => commands::owns::run(&config, &paths, &path, cli.json),
                Command::Orphans => commands::gc::orphans(&config, &paths, cli.json),
                Command::Autoremove => {
                    commands::gc::autoremove(&config, &paths, cli.yes, cli.dry_run, cli.json)
                }
                Command::Clean { all } => {
                    commands::gc::clean(&config, &paths, all, cli.yes, cli.dry_run, cli.json)
                }
                Command::History { limit } => {
                    commands::history::run(&config, &paths, limit, cli.json)
                }
                Command::Rollback { generation } => commands::rollback::run(
                    &config,
                    &paths,
                    generation,
                    cli.yes,
                    cli.dry_run,
                    cli.json,
                ),
                Command::Run { package, command } => commands::run::run(
                    &config,
                    &paths,
                    &package,
                    &command,
                    cli.offline,
                    cli.channel.as_deref(),
                ),
                Command::Setup {
                    system,
                    no_index,
                    no_self_install,
                } => commands::setup::run(
                    &config,
                    &paths,
                    system,
                    no_index,
                    cli.yes,
                    cli.offline,
                    no_self_install,
                    cli.channel.as_deref(),
                    cli.json,
                ),
                Command::Doctor { fix } => doctor::run(&paths, &config, cli.json, fix),
                other => {
                    let channel = cli
                        .channel
                        .as_deref()
                        .unwrap_or(config.channels.primary.as_str());
                    bail!(
                        "`{}` is not implemented yet (channel {channel}); next milestone is in PLAN.md",
                        other.name()
                    );
                }
            }
        }
    }
}

/// Translate lowercase pacman-style shortcuts into subcommands. Only exact
/// spellings are accepted, so `-su` means "sync + upgrade" and `-u` means
/// "upgrade from the indexes that are already on disk".
fn translated_args(args: Vec<String>) -> Vec<String> {
    if args.len() < 2 {
        return args;
    }

    let mut out = Vec::with_capacity(args.len() + 1);
    out.push(args[0].clone());

    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];

        if let Some(command) = shortcut(arg) {
            out.extend(command.iter().map(|part| (*part).to_string()));
            out.extend(args[index + 1..].iter().cloned());
            return out;
        }

        if arg == "--" {
            out.extend(args[index..].iter().cloned());
            return out;
        }

        out.push(arg.clone());

        // Global options that take a value must not have their value mistaken
        // for the subcommand.
        if arg == "--channel" {
            if let Some(value) = args.get(index + 1) {
                out.push(value.clone());
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }

        if arg.starts_with('-') {
            index += 1;
            continue;
        }

        // The first positional argument is the subcommand. Everything after it
        // belongs to that subcommand and is passed through unchanged.
        out.extend(args[index + 1..].iter().cloned());
        return out;
    }

    out
}

fn shortcut(arg: &str) -> Option<&'static [&'static str]> {
    Some(match arg {
        "-i" => &["install"],
        "-r" => &["remove"],
        "-s" => &["sync"],
        "-u" => &["upgrade"],
        "-su" => &["update"],
        "-f" => &["search"],
        "-q" => &["info"],
        "-l" => &["list"],
        "-p" => &["files"],
        "-w" => &["owns"],
        "-o" => &["orphans"],
        "-or" => &["autoremove"],
        "-c" => &["clean"],
        "-d" => &["doctor"],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn translates_update_shortcut() {
        assert_eq!(
            translated_args(args(&["rias", "-su", "--yes"])),
            args(&["rias", "update", "--yes"])
        );
    }

    #[test]
    fn translates_install_with_package() {
        assert_eq!(
            translated_args(args(&["rias", "-i", "firefox"])),
            args(&["rias", "install", "firefox"])
        );
    }

    #[test]
    fn global_flags_can_come_first() {
        assert_eq!(
            translated_args(args(&["rias", "-y", "-i", "hello"])),
            args(&["rias", "-y", "install", "hello"])
        );
    }

    #[test]
    fn channel_value_is_not_translated() {
        assert_eq!(
            translated_args(args(&["rias", "--channel", "-i", "-f", "git"])),
            args(&["rias", "--channel", "-i", "search", "git"])
        );
    }

    #[test]
    fn normal_commands_are_untouched() {
        let original = args(&["rias", "install", "-f", "foo"]);
        assert_eq!(translated_args(original.clone()), original);
    }

    #[test]
    fn double_dash_stops_translation() {
        assert_eq!(
            translated_args(args(&["rias", "run", "hello", "--", "-i"])),
            args(&["rias", "run", "hello", "--", "-i"])
        );
    }
}

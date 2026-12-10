use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::channel;
use crate::commands;
use crate::config::Config;
use crate::nix::{self, Nix};
use crate::paths::RiasPaths;
use crate::state::State;
use crate::ui;

const NIX_STATIC_X86_64: &str = "https://hydra.nixos.org/build/356901769/download/1/nix";
const NIX_STATIC_X86_64_SHA256: &str =
    "a6e8a674b53ca474f50ba9cafcf8264c4f71316d99d9331af593597a573ab724";
const CACHE_PUBLIC_KEY: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

#[derive(Debug, Serialize)]
struct SetupReport {
    nix: String,
    version: String,
    store: String,
    binary: Option<String>,
    bootstrapped: bool,
    initialized: bool,
    indexed: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    config: &Config,
    paths: &RiasPaths,
    system: bool,
    no_index: bool,
    yes: bool,
    offline: bool,
    no_self_install: bool,
    channel_arg: Option<&str>,
    json: bool,
) -> Result<ExitCode> {
    paths.ensure()?;
    if system {
        ui::warn("system mode is not implemented yet; using the single-user layout");
    }

    let installed_binary = if no_self_install {
        None
    } else {
        match install_self(json) {
            Ok(path) => path,
            Err(error) => {
                if !json {
                    ui::warn(&format!("could not install the rias binary: {error:#}"));
                }
                None
            }
        }
    };

    let mut bootstrapped = false;
    if nix::find_nix(paths).is_none() {
        if offline {
            print_no_nix(json);
            return Ok(ExitCode::FAILURE);
        }
        if !bootstrap_nix(paths, yes, json)? {
            return Ok(ExitCode::FAILURE);
        }
        bootstrapped = true;
    }

    let nix = match Nix::detect(paths, config) {
        Ok(nix) => nix,
        Err(error) => {
            if json {
                println!(
                    "{{\"error\":\"nix not found\",\"detail\":{}}}",
                    serde_json::to_string(&error.to_string())?
                );
            } else {
                print_no_nix(false);
            }
            return Ok(ExitCode::FAILURE);
        }
    };

    if !ensure_store_root(config, &nix, yes, json)? {
        return Ok(ExitCode::FAILURE);
    }

    ensure_nix_config()?;
    let _state = State::open(paths, &config.env.name)?;

    let mut indexed = false;
    if !no_index {
        let code = commands::sync::run(config, paths, channel_arg, false, false, offline, json)?;
        if json {
            return Ok(code);
        }
        if code != ExitCode::SUCCESS {
            return Ok(code);
        }
        indexed = true;
    }

    let version = nix.version().unwrap_or_else(|_| "unknown".to_string());
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&SetupReport {
                nix: nix.nix.display().to_string(),
                version,
                store: config.store.dir.join("store").display().to_string(),
                binary: installed_binary
                    .as_ref()
                    .map(|path| path.display().to_string()),
                bootstrapped,
                initialized: true,
                indexed,
            })?
        );
    } else {
        ui::section("setup");
        ui::ok(&format!("nix: {version} at {}", nix.nix.display()));
        ui::ok(&format!(
            "store: {}",
            config.store.dir.join("store").display()
        ));
        ui::ok(&format!("state: {}", paths.state_db.display()));
        if let Some(binary) = &installed_binary {
            ui::ok(&format!("rias: {}", binary.display()));
        }
        if indexed {
            ui::ok("indexes ready");
        }
        ui::info("next: rias install <package>");
    }
    Ok(ExitCode::SUCCESS)
}

fn print_no_nix(json: bool) {
    if json {
        println!(
            "{{\"error\":\"nix not found\",\"hint\":\"run rias setup with network access, or install Nix manually\"}}"
        );
        return;
    }
    ui::header();
    ui::section("setup");
    ui::warn("nix was not found");
    println!(
        "Install Nix first, then rerun `rias setup`.\n\
         \n\
         Recommended single-user install:\n\
         \n  sh <(curl -L https://nixos.org/nix/install) --no-daemon\n\
         \n\
         Or use your distribution's nix package (for example `pacman -S nix`)."
    );
}

fn bootstrap_nix(paths: &RiasPaths, yes: bool, json: bool) -> Result<bool> {
    if let Some(raw) = env::var_os("RIAS_NIX") {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Ok(true);
        }
    }

    let (url, expected) = match std::env::consts::ARCH {
        "x86_64" => (NIX_STATIC_X86_64, NIX_STATIC_X86_64_SHA256),
        "aarch64" => {
            if !json {
                ui::warn(
                    "automatic Nix bootstrap is not implemented for aarch64 yet; \
                     install Nix manually and set RIAS_NIX",
                );
            }
            return Ok(false);
        }
        arch => {
            bail!("automatic Nix bootstrap is not supported on {arch}");
        }
    };

    if !json {
        ui::header();
        ui::section("bootstrap");
        ui::info("downloading a static Nix binary");
    }
    let client = channel::client()?;
    let dest = paths.bin_dir.join("nix");
    fs::create_dir_all(&paths.bin_dir)
        .with_context(|| format!("creating {}", paths.bin_dir.display()))?;
    let tmp = paths.bin_dir.join("nix.tmp");
    let _ = fs::remove_file(&tmp);

    let result = (|| -> Result<()> {
        let mut response = client
            .get(url)
            .send()
            .with_context(|| format!("GET {url}"))?
            .error_for_status()
            .with_context(|| format!("GET {url}"))?;
        let mut file = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        std::io::copy(&mut response, &mut file).with_context(|| format!("downloading {url}"))?;
        file.flush()?;
        drop(file);

        let actual = sha256_file(&tmp)?;
        if actual != expected {
            bail!(
                "static Nix checksum mismatch: expected {expected}, got {actual}; \
                 the download was rejected"
            );
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("chmod {}", tmp.display()))?;
        fs::rename(&tmp, &dest)
            .with_context(|| format!("moving {} to {}", tmp.display(), dest.display()))?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }

    if !json {
        ui::ok(&format!("static Nix installed at {}", dest.display()));
    }
    create_store_dir(Path::new("/nix"), yes)
}

fn ensure_store_root(config: &Config, nix: &Nix, yes: bool, json: bool) -> Result<bool> {
    let store_root = &config.store.dir;
    let store_path = store_root.join("store");

    if !store_root.exists() && !create_store_dir(store_root, yes)? {
        return Ok(false);
    }

    if !dir_writable(store_root) {
        if json {
            println!(
                "{{\"error\":\"store not writable\",\"hint\":\"chown the store to the current user or use a daemon\"}}"
            );
        } else {
            ui::header();
            ui::section("setup");
            ui::warn(&format!("{} is not writable", store_root.display()));
            println!(
                "The store must be writable by the current user for single-user mode.\n\
                 Either run the official installer with --no-daemon, or fix ownership:\n\
                 \n  sudo chown -R \"$USER\":\"$USER\" {}",
                store_root.display()
            );
        }
        return Ok(false);
    }

    if !store_path.is_dir() {
        if !json {
            ui::info(&format!("initializing {}", store_path.display()));
        }
        let status = Command::new(&nix.nix_store)
            .arg("--init")
            .env("NIX_REMOTE", "local")
            .status()
            .with_context(|| format!("running {} --init", nix.nix_store.display()))?;
        if !status.success() {
            bail!("nix-store --init failed");
        }
    }
    nix.ensure_store()?;
    Ok(true)
}

fn install_self(json: bool) -> Result<Option<PathBuf>> {
    let current = std::env::current_exe()
        .context("finding the running rias binary")?
        .canonicalize()
        .context("canonicalising the running rias binary")?;

    if let Some(parent) = current.parent() {
        if on_path(parent) {
            return Ok(None);
        }
    }

    let system = PathBuf::from("/usr/local/bin");
    let user = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/"))
        .join(".local/bin");
    let target_dir =
        if unsafe { libc::geteuid() } == 0 || (system.is_dir() && dir_writable(&system)) {
            system
        } else {
            user
        };

    fs::create_dir_all(&target_dir)
        .with_context(|| format!("creating {}", target_dir.display()))?;
    let target = target_dir.join("rias");
    if target.canonicalize().ok().as_deref() == Some(current.as_path()) {
        return Ok(None);
    }

    let temporary = target_dir.join(format!(".rias.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    fs::copy(&current, &temporary)
        .with_context(|| format!("copying rias to {}", temporary.display()))?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", temporary.display()))?;
    fs::rename(&temporary, &target).with_context(|| format!("installing {}", target.display()))?;

    if !json && !on_path(&target_dir) {
        ui::warn(&format!(
            "{} is not in PATH; add it to your shell profile",
            target_dir.display()
        ));
    }
    Ok(Some(target))
}

fn on_path(dir: &Path) -> bool {
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|entry| entry == dir))
        .unwrap_or(false)
}

fn create_store_dir(path: &Path, yes: bool) -> Result<bool> {
    if path.exists() {
        return Ok(true);
    }
    if !ui::require_yes(
        yes,
        &format!("create {} now? This needs sudo once", path.display()),
    )? {
        ui::info("cancelled");
        return Ok(false);
    }

    if unsafe { libc::geteuid() } == 0 {
        fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
        return Ok(true);
    }

    let sudo = sudo_binary().ok_or_else(|| {
        anyhow::anyhow!(
            "need sudo or doas to create {}, but neither was found",
            path.display()
        )
    })?;
    let mut command = Command::new(sudo);
    command.arg("install").arg("-d").arg("-m").arg("0755");
    if let Some(user) = user_name() {
        command.arg("-o").arg(user);
    }
    if let Some(group) = group_name() {
        command.arg("-g").arg(group);
    }
    command.arg(path);
    let status = command
        .status()
        .with_context(|| format!("creating {}", path.display()))?;
    if !status.success() {
        bail!(
            "could not create {} with elevated privileges",
            path.display()
        );
    }
    Ok(true)
}

fn ensure_nix_config() -> Result<()> {
    let Some(config_dir) = dirs::config_dir() else {
        return Ok(());
    };
    let path = config_dir.join("nix/nix.conf");
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(
        &path,
        format!(
            "substituters = https://cache.nixos.org/\n\
             trusted-public-keys = {CACHE_PUBLIC_KEY}\n\
             experimental-features = nix-command flakes\n"
        ),
    )
    .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn sudo_binary() -> Option<PathBuf> {
    which("sudo").or_else(|| which("doas"))
}

fn user_name() -> Option<String> {
    env::var("USER")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| command_output("id", &["-un"]))
}

fn group_name() -> Option<String> {
    command_output("id", &["-gn"])
}

fn command_output(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

fn which(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

fn dir_writable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: cpath is a valid NUL-terminated string for the duration of the
    // call; access(2) does not retain the pointer.
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK) == 0 }
}

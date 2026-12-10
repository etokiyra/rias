use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use brotli::Decompressor;
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::blocking::{Client, Response};
use serde::Serialize;

use crate::config::Config;
use crate::index::{self, Index};
use crate::paths::RiasPaths;

const CHANNEL_BASE: &str = "https://channels.nixos.org";
const USER_AGENT: &str = concat!("rias/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncStatus {
    Skipped,
    Built,
    WouldBuild,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncOutcome {
    pub channel: String,
    pub revision: String,
    pub status: SyncStatus,
    pub packages: usize,
    pub checkout: bool,
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(900))
        .build()
        .context("creating the HTTP client")
}

/// Resolve a `--channel` argument. `None` and `all` mean every configured
/// channel (primary first). Any safe name is accepted, so a user can sync a
/// channel that is not the configured fallback.
pub fn channels_for(config: &Config, arg: Option<&str>) -> Result<Vec<String>> {
    let primary = config.channels.primary.clone();
    let fallback = config.channels.fallback.clone();
    let mut all = vec![primary.clone()];
    if let Some(fallback) = &fallback {
        if fallback != &primary {
            all.push(fallback.clone());
        }
    }

    match arg {
        None | Some("all") => Ok(all),
        Some("primary") => Ok(vec![primary]),
        Some("fallback") => fallback
            .map(|fallback| vec![fallback])
            .ok_or_else(|| anyhow::anyhow!("no fallback channel is configured")),
        Some(name) => {
            if !is_safe_name(name) {
                bail!("invalid channel name {name:?}");
            }
            Ok(vec![name.to_string()])
        }
    }
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn fetch_revision(client: &Client, channel: &str) -> Result<String> {
    let url = format!("{CHANNEL_BASE}/{channel}/git-revision");
    let text = get_text(client, &url)?;
    let revision = text.trim();
    if revision.len() != 40 || !revision.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("{url} returned an invalid revision: {revision:?}");
    }
    Ok(revision.to_string())
}

#[derive(Debug, Clone, Copy)]
pub struct SyncOptions {
    pub force: bool,
    pub dry_run: bool,
    pub offline: bool,
    pub with_checkout: bool,
}

pub fn sync_channel(
    client: &Client,
    paths: &RiasPaths,
    config: &Config,
    channel: &str,
    options: SyncOptions,
) -> Result<SyncOutcome> {
    let SyncOptions {
        force,
        dry_run,
        offline,
        with_checkout,
    } = options;
    if let Some(revision) = config.channels.pins.get(channel) {
        bail!(
            "channel {channel} is pinned to {revision}, but channel pins are not implemented yet"
        );
    }

    let index_path = paths.channel_index(channel);
    let local_revision = read_trimmed(&paths.channel_revision(channel))?;

    if offline {
        if !index_path.is_file() {
            bail!("{channel} is not synced and --offline was given");
        }
        let stats = Index::open(&index_path)?.stats()?;
        return Ok(SyncOutcome {
            channel: channel.to_string(),
            revision: stats.revision,
            status: SyncStatus::Skipped,
            packages: stats.packages,
            checkout: paths.channel_checkout(channel).exists(),
        });
    }

    let revision = fetch_revision(client, channel)?;
    let index_ready = index_path.is_file() && local_revision.as_deref() == Some(revision.as_str());

    if index_ready && !force {
        let stats = Index::open(&index_path)?.stats()?;
        let checkout = if with_checkout {
            ensure_checkout(client, paths, channel, &revision)?;
            true
        } else {
            paths.channel_checkout(channel).exists()
        };
        return Ok(SyncOutcome {
            channel: channel.to_string(),
            revision,
            status: SyncStatus::Skipped,
            packages: stats.packages,
            checkout,
        });
    }

    if dry_run {
        return Ok(SyncOutcome {
            channel: channel.to_string(),
            revision,
            status: SyncStatus::WouldBuild,
            packages: 0,
            checkout: false,
        });
    }

    paths.ensure()?;
    let downloads = paths.cache_dir.join("downloads");
    fs::create_dir_all(&downloads).with_context(|| format!("creating {}", downloads.display()))?;

    let packages_path = downloads.join(format!("{channel}-{revision}.packages.json.br"));
    download(
        client,
        &format!("{CHANNEL_BASE}/{channel}/packages.json.br"),
        &packages_path,
        &format!("{channel} packages.json"),
    )?;

    let file = File::open(&packages_path)
        .with_context(|| format!("opening {}", packages_path.display()))?;
    let reader = Decompressor::new(file, 64 * 1024);
    let packages = index::build(&index_path, reader, channel, &revision)?;
    write_atomic(&paths.channel_revision(channel), revision.as_bytes())?;

    let checkout = if with_checkout {
        ensure_checkout(client, paths, channel, &revision)?;
        true
    } else {
        paths.channel_checkout(channel).exists()
    };

    Ok(SyncOutcome {
        channel: channel.to_string(),
        revision,
        status: SyncStatus::Built,
        packages,
        checkout,
    })
}

pub fn ensure_checkout(
    client: &Client,
    paths: &RiasPaths,
    channel: &str,
    revision: &str,
) -> Result<PathBuf> {
    let dest = paths.nixpkgs_revision_dir(revision);

    if checkout_matches(&dest, revision) {
        set_checkout_symlink(paths, channel, &dest)?;
        return Ok(dest);
    }
    if dest.exists() {
        fs::remove_dir_all(&dest).with_context(|| format!("removing stale {}", dest.display()))?;
    }

    paths.ensure()?;
    let downloads = paths.cache_dir.join("downloads");
    fs::create_dir_all(&downloads).with_context(|| format!("creating {}", downloads.display()))?;
    let archive = downloads.join(format!("{channel}-{revision}.nixexprs.tar.xz"));
    download(
        client,
        &format!("{CHANNEL_BASE}/{channel}/nixexprs.tar.xz"),
        &archive,
        &format!("{channel} nixpkgs"),
    )?;

    let tmp = paths
        .nixpkgs_dir
        .join(format!("{revision}.tmp.{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;

    let result = extract_checkout(&archive, &tmp).and_then(|()| verify_checkout(&tmp, revision));
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err);
    }

    fs::rename(&tmp, &dest)
        .with_context(|| format!("moving {} to {}", tmp.display(), dest.display()))?;
    set_checkout_symlink(paths, channel, &dest)?;
    Ok(dest)
}

fn set_checkout_symlink(paths: &RiasPaths, channel: &str, dest: &Path) -> Result<()> {
    let link = paths.channel_checkout(channel);
    let tmp = link.with_file_name("nixpkgs.tmp");
    let _ = fs::remove_file(&tmp);
    let target =
        fs::canonicalize(dest).with_context(|| format!("canonicalising {}", dest.display()))?;
    std::os::unix::fs::symlink(&target, &tmp)
        .with_context(|| format!("linking {} -> {}", tmp.display(), target.display()))?;
    fs::rename(&tmp, &link).with_context(|| format!("replacing {}", link.display()))?;
    Ok(())
}

fn checkout_matches(dest: &Path, revision: &str) -> bool {
    read_trimmed(&dest.join(".git-revision"))
        .ok()
        .flatten()
        .as_deref()
        == Some(revision)
}

fn verify_checkout(dest: &Path, revision: &str) -> Result<()> {
    let actual = read_trimmed(&dest.join(".git-revision"))?
        .ok_or_else(|| anyhow::anyhow!("checkout has no .git-revision"))?;
    if actual != revision {
        bail!("checkout revision is {actual}, expected {revision}");
    }
    Ok(())
}

fn extract_checkout(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
    let decoder = xz2::read::XzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);

    for entry in tar.entries().context("reading nixpkgs tarball")? {
        let mut entry = entry.context("reading nixpkgs tarball entry")?;
        let path = entry.path().context("reading tarball path")?.into_owned();
        let components: Vec<Component<'_>> = path.components().collect();
        if components.len() < 2 {
            continue;
        }
        if components
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            bail!("unsafe path in nixpkgs tarball: {}", path.display());
        }
        let relative: PathBuf = components[1..].iter().collect();
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        entry
            .unpack(&target)
            .with_context(|| format!("extracting {}", relative.display()))?;
    }
    Ok(())
}

fn download(client: &Client, url: &str, dest: &Path, label: &str) -> Result<()> {
    if dest.is_file()
        && fs::metadata(dest)
            .map(|meta| meta.len() > 1024)
            .unwrap_or(false)
    {
        return Ok(());
    }

    let response = client
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?;
    let response = check_status(response, url)?;

    let part = part_path(dest);
    let _ = fs::remove_file(&part);
    let result = write_download(response, &part, label);
    match result {
        Ok(()) => {
            fs::rename(&part, dest)
                .with_context(|| format!("moving {} to {}", part.display(), dest.display()))?;
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&part);
            Err(err)
        }
    }
}

fn write_download(mut response: Response, dest: &Path, label: &str) -> Result<()> {
    let total = response.content_length();
    let progress = progress_bar(total, label);
    let mut file = File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let read = response
            .read(&mut buffer)
            .with_context(|| format!("reading {label}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .with_context(|| format!("writing {}", dest.display()))?;
        progress.inc(read as u64);
    }
    file.flush()?;
    drop(file);
    progress.finish_and_clear();
    Ok(())
}

fn progress_bar(total: Option<u64>, label: &str) -> ProgressBar {
    let (bar, template) = match total {
        Some(total) => (
            ProgressBar::new(total),
            "{bar:32} {bytes}/{total_bytes} {msg}",
        ),
        None => (ProgressBar::new_spinner(), "{spinner} {bytes} {msg}"),
    };
    let style = ProgressStyle::with_template(template)
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .progress_chars("=> ");
    bar.set_style(style);
    bar.set_message(label.to_string());
    bar
}

fn part_path(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    dest.with_file_name(format!("{name}.part"))
}

fn check_status(response: Response, url: &str) -> Result<Response> {
    let status = response.status();
    if !status.is_success() {
        bail!("GET {url}: HTTP {status}");
    }
    Ok(response)
}

fn get_text(client: &Client, url: &str) -> Result<String> {
    let response = client
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?;
    let response = check_status(response, url)?;
    response.text().with_context(|| format!("reading {url}"))
}

fn read_trimmed(path: &Path) -> Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(text.trim().to_string()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = part_path(path);
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("moving {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_channel_names() {
        assert!(is_safe_name("nixpkgs-unstable"));
        assert!(is_safe_name("nixos-26.11"));
        assert!(!is_safe_name(""));
        assert!(!is_safe_name("../etc"));
        assert!(!is_safe_name("a/b"));
    }
}

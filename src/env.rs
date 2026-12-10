use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::Config;
use crate::paths::RiasPaths;
use crate::state::{InstalledPackage, Link};

const TOP_DIRS: &[&str] = &["bin", "sbin", "lib", "libexec", "share", "include", "etc"];

#[derive(Debug, Default)]
pub struct GenerationResult {
    pub dir: PathBuf,
    pub links: Vec<Link>,
    pub collisions: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn build_generation(
    paths: &RiasPaths,
    env: &str,
    generation: i64,
    packages: &[InstalledPackage],
    config: &Config,
) -> Result<GenerationResult> {
    let dir = paths.env_generations(env).join(generation.to_string());
    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing stale {}", dir.display()))?;
    }
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    let mut sorted: Vec<&InstalledPackage> = packages.iter().collect();
    sorted.sort_by(|left, right| (left.priority, &left.attr).cmp(&(right.priority, &right.attr)));

    let mut claimed: HashMap<PathBuf, (String, i64)> = HashMap::new();
    let mut collisions = Vec::new();
    for package in sorted {
        let outputs = if package.outputs_to_install.is_empty() {
            vec!["out".to_string()]
        } else {
            package.outputs_to_install.clone()
        };
        for output_name in outputs {
            let Some(output_path) = package.outputs.get(&output_name).cloned().or_else(|| {
                if output_name == "out" {
                    Some(package.store_path.clone())
                } else {
                    None
                }
            }) else {
                continue;
            };
            let output_root = PathBuf::from(output_path);
            for top in TOP_DIRS {
                link_tree(
                    &output_root,
                    &dir,
                    Path::new(top),
                    &mut claimed,
                    &mut collisions,
                    &package.attr,
                    package.priority,
                )?;
            }
        }
    }

    let (links, warnings) = external_links(paths, env, &dir, config)?;
    Ok(GenerationResult {
        dir,
        links,
        collisions,
        warnings,
    })
}

fn link_tree(
    output_root: &Path,
    env_root: &Path,
    relative: &Path,
    claimed: &mut HashMap<PathBuf, (String, i64)>,
    collisions: &mut Vec<String>,
    attr: &str,
    priority: i64,
) -> Result<()> {
    let source = output_root.join(relative);
    let metadata = match fs::symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", source.display()));
        }
    };
    let destination = env_root.join(relative);

    if metadata.is_dir() {
        if let Ok(existing) = fs::symlink_metadata(&destination) {
            if !existing.is_dir() {
                collisions.push(format!(
                    "{}: {} wins over {} (directory/file conflict)",
                    relative.display(),
                    claimed
                        .get(relative)
                        .map(|(owner, _)| owner.as_str())
                        .unwrap_or("another package"),
                    attr
                ));
                return Ok(());
            }
        } else {
            fs::create_dir_all(&destination)
                .with_context(|| format!("creating {}", destination.display()))?;
        }
        for entry in
            fs::read_dir(&source).with_context(|| format!("reading {}", source.display()))?
        {
            let entry = entry?;
            link_tree(
                output_root,
                env_root,
                &relative.join(entry.file_name()),
                claimed,
                collisions,
                attr,
                priority,
            )?;
        }
        return Ok(());
    }

    if let Some((winner, winner_priority)) = claimed.get(relative) {
        collisions.push(format!(
            "{}: {} (priority {}) wins over {} (priority {})",
            relative.display(),
            winner,
            winner_priority,
            attr,
            priority
        ));
        return Ok(());
    }
    if fs::symlink_metadata(&destination).is_ok() {
        collisions.push(format!(
            "{}: already provided by another package; keeping it, skipping {}",
            relative.display(),
            attr
        ));
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    std::os::unix::fs::symlink(&source, &destination)
        .with_context(|| format!("linking {} -> {}", destination.display(), source.display()))?;
    claimed.insert(relative.to_path_buf(), (attr.to_string(), priority));
    Ok(())
}

fn external_links(
    paths: &RiasPaths,
    env: &str,
    generation_dir: &Path,
    config: &Config,
) -> Result<(Vec<Link>, Vec<String>)> {
    let current = paths.env_current(env);
    let mut links = Vec::new();
    let mut warnings = Vec::new();

    let bin_source = generation_dir.join("bin");
    if bin_source.is_dir() {
        for entry in fs::read_dir(&bin_source)
            .with_context(|| format!("reading {}", bin_source.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            links.push(Link {
                path: config.env.link_dir.join(&name),
                target: current.join("bin").join(&name),
                kind: "bin".to_string(),
            });
        }
    }

    if config.env.xdg_links {
        let data_home = dirs::data_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".local/share"));
        let mappings: &[(&str, &str, &str)] = &[
            ("share/applications", "applications", "desktop"),
            ("share/icons", "icons", "icon"),
            ("share/metainfo", "metainfo", "metainfo"),
            ("share/mime/packages", "mime/packages", "mime"),
            ("share/man", "man", "man"),
            (
                "share/bash-completion/completions",
                "bash-completion/completions",
                "completion",
            ),
            (
                "share/zsh/site-functions",
                "zsh/site-functions",
                "completion",
            ),
            (
                "share/fish/vendor_completions.d",
                "fish/vendor_completions.d",
                "completion",
            ),
        ];

        for (source_dir, destination_dir, kind) in mappings {
            let source_root = generation_dir.join(source_dir);
            let target_root = current.join(source_dir);
            let destination_root = data_home.join(destination_dir);
            collect_links(
                &source_root,
                &source_root,
                &target_root,
                &destination_root,
                kind,
                &mut links,
                &mut warnings,
            )?;
        }
    }

    Ok((links, warnings))
}

fn collect_links(
    source_root: &Path,
    current: &Path,
    target_root: &Path,
    destination_root: &Path,
    kind: &str,
    links: &mut Vec<Link>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let metadata = match fs::symlink_metadata(current) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", current.display()));
        }
    };

    if metadata.is_dir() {
        for entry in
            fs::read_dir(current).with_context(|| format!("reading {}", current.display()))?
        {
            let entry = entry?;
            collect_links(
                source_root,
                &entry.path(),
                target_root,
                destination_root,
                kind,
                links,
                warnings,
            )?;
        }
        return Ok(());
    }

    let relative = current.strip_prefix(source_root).with_context(|| {
        format!(
            "{} is not under {}",
            current.display(),
            source_root.display()
        )
    })?;
    if relative.as_os_str().is_empty() {
        return Ok(());
    }
    let target = target_root.join(relative);
    let path = destination_root.join(relative);
    if path.starts_with(source_root) {
        warnings.push(format!(
            "refusing to link {} outside the XDG tree",
            path.display()
        ));
        return Ok(());
    }
    links.push(Link {
        path,
        target,
        kind: kind.to_string(),
    });
    Ok(())
}

pub fn swap_current(paths: &RiasPaths, env: &str, generation_dir: &Path) -> Result<()> {
    let current = paths.env_current(env);
    if let Some(parent) = current.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = current.with_file_name("current.tmp");
    let _ = fs::remove_file(&tmp);
    let target = fs::canonicalize(generation_dir)
        .with_context(|| format!("canonicalising {}", generation_dir.display()))?;
    std::os::unix::fs::symlink(&target, &tmp)
        .with_context(|| format!("linking {} -> {}", tmp.display(), target.display()))?;
    fs::rename(&tmp, &current).with_context(|| format!("replacing {}", current.display()))?;
    Ok(())
}

pub fn reconcile_links(
    paths: &RiasPaths,
    env: &str,
    old: &[Link],
    desired: &[Link],
    dry_run: bool,
) -> Result<Vec<String>> {
    let env_root = paths.env_dir(env);
    let old_targets: HashMap<&Path, &Path> = old
        .iter()
        .map(|link| (link.path.as_path(), link.target.as_path()))
        .collect();
    let desired_paths: HashMap<&Path, &Path> = desired
        .iter()
        .map(|link| (link.path.as_path(), link.target.as_path()))
        .collect();
    let mut warnings = Vec::new();

    for link in old {
        if desired_paths.contains_key(link.path.as_path()) {
            continue;
        }
        if is_ours(&link.path, &env_root) && !dry_run {
            fs::remove_file(&link.path)
                .with_context(|| format!("removing {}", link.path.display()))?;
        }
    }

    for link in desired {
        if let Some(parent) = link.path.parent() {
            if !dry_run {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        match fs::symlink_metadata(&link.path) {
            Ok(metadata) => {
                if !metadata.file_type().is_symlink() {
                    warnings.push(format!(
                        "{} exists and is not a symlink; not overwriting it",
                        link.path.display()
                    ));
                    continue;
                }
                let current_target = fs::read_link(&link.path)
                    .with_context(|| format!("reading link {}", link.path.display()))?;
                let ours = old_targets
                    .get(link.path.as_path())
                    .is_some_and(|target| **target == current_target)
                    || is_ours(&link.path, &env_root);
                if current_target == link.target {
                    continue;
                }
                if ours {
                    if !dry_run {
                        fs::remove_file(&link.path)
                            .with_context(|| format!("replacing {}", link.path.display()))?;
                        std::os::unix::fs::symlink(&link.target, &link.path).with_context(
                            || {
                                format!(
                                    "linking {} -> {}",
                                    link.path.display(),
                                    link.target.display()
                                )
                            },
                        )?;
                    }
                } else {
                    warnings.push(format!(
                        "{} points to {}; not overwriting it",
                        link.path.display(),
                        current_target.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !dry_run {
                    std::os::unix::fs::symlink(&link.target, &link.path).with_context(|| {
                        format!(
                            "linking {} -> {}",
                            link.path.display(),
                            link.target.display()
                        )
                    })?;
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", link.path.display()));
            }
        }
    }

    Ok(warnings)
}

fn is_ours(path: &Path, env_root: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
        && fs::read_link(path)
            .map(|target| target.starts_with(env_root))
            .unwrap_or(false)
}

/// List files provided by an installed package, prefixed by output name when
/// the package has more than one output.
pub fn package_files(package: &InstalledPackage) -> Result<Vec<String>> {
    let mut output_paths: BTreeMap<String, String> = package.outputs.clone();
    if output_paths.is_empty() {
        output_paths.insert("out".to_string(), package.store_path.clone());
    }
    let multiple = output_paths.len() > 1;
    let mut files = Vec::new();
    for (output_name, output_path) in output_paths {
        let root = PathBuf::from(&output_path);
        let mut local = Vec::new();
        walk_files(&root, &root, &mut local)?;
        for relative in local {
            if multiple && output_name != "out" {
                files.push(format!("{output_name}/{}", relative.display()));
            } else {
                files.push(relative.display().to_string());
            }
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn walk_files(root: &Path, current: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    let metadata = match fs::symlink_metadata(current) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", current.display()));
        }
    };
    if metadata.is_dir() {
        for entry in
            fs::read_dir(current).with_context(|| format!("reading {}", current.display()))?
        {
            let entry = entry?;
            walk_files(root, &entry.path(), files)?;
        }
    } else if let Ok(relative) = current.strip_prefix(root) {
        if !relative.as_os_str().is_empty() {
            files.push(relative.to_path_buf());
        }
    }
    Ok(())
}

pub fn owner_of<'a>(
    packages: &'a [InstalledPackage],
    query: &Path,
) -> Option<&'a InstalledPackage> {
    let resolved = fs::canonicalize(query).unwrap_or_else(|_| query.to_path_buf());
    for package in packages {
        for output in package.outputs.values() {
            let output_path = Path::new(output);
            if resolved.starts_with(output_path) || query.starts_with(output_path) {
                return Some(package);
            }
        }
        if resolved.starts_with(&package.store_path) || query.starts_with(&package.store_path) {
            return Some(package);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::paths::RiasPaths;
    use crate::state::InstalledPackage;
    use std::collections::BTreeMap;

    fn temp_paths() -> RiasPaths {
        let base = std::env::temp_dir().join(format!(
            "rias-env-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        RiasPaths::new(base.join("data"), base.join("cache"), base.join("config"))
    }

    #[test]
    fn builds_a_merged_environment_and_links() {
        let paths = temp_paths();
        paths.ensure().unwrap();

        let first = paths.data_dir.join("pkg-one");
        fs::create_dir_all(first.join("bin")).unwrap();
        fs::write(first.join("bin/hello"), "hello").unwrap();
        fs::create_dir_all(first.join("share/applications")).unwrap();
        fs::write(first.join("share/applications/hello.desktop"), "desktop").unwrap();

        let second = paths.data_dir.join("pkg-two");
        fs::create_dir_all(second.join("bin")).unwrap();
        fs::write(second.join("bin/other"), "other").unwrap();
        fs::write(second.join("bin/hello"), "duplicate").unwrap();

        let mut config = Config::default();
        config.env.link_dir = paths.data_dir.join("links");
        config.env.xdg_links = false;

        let packages = vec![
            InstalledPackage {
                attr: "one".to_string(),
                name: Some("one".to_string()),
                version: Some("1".to_string()),
                store_path: first.display().to_string(),
                outputs: BTreeMap::from([("out".to_string(), first.display().to_string())]),
                outputs_to_install: vec!["out".to_string()],
                main_program: None,
                reason: "explicit".to_string(),
                channel: "test".to_string(),
                channel_rev: "rev".to_string(),
                priority: 5,
                installed_at: 1,
            },
            InstalledPackage {
                attr: "two".to_string(),
                name: Some("two".to_string()),
                version: Some("1".to_string()),
                store_path: second.display().to_string(),
                outputs: BTreeMap::from([("out".to_string(), second.display().to_string())]),
                outputs_to_install: vec!["out".to_string()],
                main_program: None,
                reason: "explicit".to_string(),
                channel: "test".to_string(),
                channel_rev: "rev".to_string(),
                priority: 5,
                installed_at: 1,
            },
        ];

        let result = build_generation(&paths, "default", 1, &packages, &config).unwrap();
        assert!(result.dir.join("bin/hello").is_symlink());
        assert!(result.dir.join("bin/other").is_symlink());
        assert!(
            result
                .collisions
                .iter()
                .any(|line| line.contains("bin/hello"))
        );
        assert!(
            result
                .links
                .iter()
                .any(|link| link.path.ends_with("links/hello"))
        );

        swap_current(&paths, "default", &result.dir).unwrap();
        let warnings = reconcile_links(&paths, "default", &[], &result.links, false).unwrap();
        assert!(warnings.is_empty());
        assert!(config.env.link_dir.join("hello").is_symlink());

        let removed = reconcile_links(&paths, "default", &result.links, &[], false).unwrap();
        assert!(removed.is_empty());
        assert!(!config.env.link_dir.join("hello").exists());

        let _ = fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

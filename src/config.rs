use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub channels: Channels,
    pub store: StoreConfig,
    pub env: EnvConfig,
    pub downloads: Downloads,
    pub gc: GcConfig,
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Channels {
    /// The channel that is searched first.
    pub primary: String,
    /// The channel used when the primary has no match.
    pub fallback: Option<String>,
    /// Optional channel name -> revision pins.
    pub pins: BTreeMap<String, String>,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            primary: "nixpkgs-unstable".to_string(),
            fallback: Some("nixos-26.11".to_string()),
            pins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StoreConfig {
    pub dir: PathBuf,
    pub allow_unfree: bool,
    pub allow_broken: bool,
    pub allow_insecure: bool,
    /// Allow a source build when the binary cache misses.
    pub build: bool,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("/nix"),
            allow_unfree: false,
            allow_broken: false,
            allow_insecure: false,
            build: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EnvConfig {
    pub name: String,
    pub link_dir: PathBuf,
    pub xdg_links: bool,
}

impl Default for EnvConfig {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            link_dir: PathBuf::from("~/.local/bin"),
            xdg_links: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Downloads {
    pub parallel: usize,
}

impl Default for Downloads {
    fn default() -> Self {
        Self { parallel: 8 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GcConfig {
    /// Number of environment generations to keep.
    pub keep_generations: usize,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            keep_generations: 10,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct UiConfig {
    pub color: ColorMode,
}

impl Config {
    pub fn load() -> Result<Self> {
        let mut merged = toml::Value::Table(toml::map::Map::new());

        for path in config_files() {
            if !path.exists() {
                continue;
            }
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let value: toml::Value =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            merge_value(&mut merged, value);
        }

        let mut config: Config = merged
            .try_into()
            .context("deserializing rias configuration")?;
        config.normalize()?;
        Ok(config)
    }

    /// Parse a standalone config string. Used by tests and tooling.
    #[allow(dead_code)]
    pub fn from_toml_str(text: &str) -> Result<Self> {
        let mut config: Config =
            toml::from_str(text).context("deserializing rias configuration")?;
        config.normalize()?;
        Ok(config)
    }

    fn normalize(&mut self) -> Result<()> {
        self.store.dir = expand_tilde(&self.store.dir);
        self.env.link_dir = expand_tilde(&self.env.link_dir);

        if self.downloads.parallel == 0 {
            self.downloads.parallel = 1;
        }
        if self.channels.primary.trim().is_empty() {
            bail!("channels.primary must not be empty");
        }
        validate_component("channels.primary", &self.channels.primary)?;
        if let Some(fallback) = &self.channels.fallback {
            if fallback.trim().is_empty() {
                self.channels.fallback = None;
            } else {
                validate_component("channels.fallback", fallback)?;
                if fallback == &self.channels.primary {
                    bail!("channels.primary and channels.fallback must differ");
                }
            }
        }
        for channel in self.channels.pins.keys() {
            validate_component("channels.pins", channel)?;
        }
        if self.env.name.trim().is_empty() {
            bail!("env.name must not be empty");
        }
        validate_component("env.name", &self.env.name)?;
        self.gc.keep_generations = self.gc.keep_generations.max(1);
        Ok(())
    }
}

/// Channel and environment names become directory names under the rias data
/// directory, so keep them to a conservative character set.
fn validate_component(kind: &str, value: &str) -> Result<()> {
    let valid = !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid {
        bail!("{kind} must contain only ASCII letters, digits, '.', '_' or '-': {value:?}");
    }
    Ok(())
}

/// Configuration files in merge order: system first, then the user's file.
/// `RIAS_CONFIG` replaces both with a single explicit file.
pub fn config_files() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os("RIAS_CONFIG") {
        return vec![PathBuf::from(path)];
    }
    vec![
        PathBuf::from("/etc/rias/rias.conf"),
        config_dir().join("rias.conf"),
    ]
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RIAS_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| home_dir().join(".config"))
        .join("rias")
}

fn merge_value(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(existing) => merge_value(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return home_dir();
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    path.to_path_buf()
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sane() {
        let config = Config::default();
        assert_eq!(config.channels.primary, "nixpkgs-unstable");
        assert_eq!(config.channels.fallback.as_deref(), Some("nixos-26.11"));
        assert_eq!(config.store.dir, PathBuf::from("/nix"));
        assert_eq!(config.env.name, "default");
        assert_eq!(config.downloads.parallel, 8);
        assert!(!config.store.build);
    }

    #[test]
    fn partial_config_keeps_defaults() {
        let config = Config::from_toml_str("[downloads]\nparallel = 4\n").unwrap();
        assert_eq!(config.downloads.parallel, 4);
        assert_eq!(config.channels.primary, "nixpkgs-unstable");
        assert_eq!(config.env.name, "default");
    }

    #[test]
    fn tilde_is_expanded() {
        let config =
            Config::from_toml_str("[env]\nlink_dir = \"~/bin\"\n[store]\ndir = \"/nix\"\n")
                .unwrap();
        if let Some(home) = dirs::home_dir() {
            assert_eq!(config.env.link_dir, home.join("bin"));
        }
    }

    #[test]
    fn fallback_can_be_disabled() {
        let config = Config::from_toml_str("[channels]\nfallback = \"\"\n").unwrap();
        assert!(config.channels.fallback.is_none());
    }

    #[test]
    fn identical_channels_are_rejected() {
        let error = Config::from_toml_str("[channels]\nprimary = \"same\"\nfallback = \"same\"\n")
            .unwrap_err();
        assert!(error.to_string().contains("must differ"));
    }
}

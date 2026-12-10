#![allow(dead_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// All rias-owned directories. `/nix` is deliberately not created here; that
/// needs the one-time privileged step in `rias setup`.
#[derive(Debug, Clone)]
pub struct RiasPaths {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_dir: PathBuf,
    pub state_db: PathBuf,
    pub lock_file: PathBuf,
    pub channels_dir: PathBuf,
    pub nixpkgs_dir: PathBuf,
    pub envs_dir: PathBuf,
    pub gcroots_dir: PathBuf,
    pub bin_dir: PathBuf,
}

impl RiasPaths {
    pub fn from_env() -> Self {
        let data_dir = env_path("RIAS_DATA_DIR").unwrap_or_else(|| base_data_dir().join("rias"));
        let cache_dir = env_path("RIAS_CACHE_DIR").unwrap_or_else(|| base_cache_dir().join("rias"));
        let config_dir =
            env_path("RIAS_CONFIG_DIR").unwrap_or_else(|| base_config_dir().join("rias"));
        Self::new(data_dir, cache_dir, config_dir)
    }

    pub fn new(data_dir: PathBuf, cache_dir: PathBuf, config_dir: PathBuf) -> Self {
        let state_db = data_dir.join("state.db");
        let lock_file = data_dir.join("lock");
        let channels_dir = data_dir.join("channels");
        let nixpkgs_dir = data_dir.join("nixpkgs");
        let envs_dir = data_dir.join("envs");
        let gcroots_dir = data_dir.join("gcroots");
        let bin_dir = data_dir.join("bin");
        Self {
            data_dir,
            cache_dir,
            config_dir,
            state_db,
            lock_file,
            channels_dir,
            nixpkgs_dir,
            envs_dir,
            gcroots_dir,
            bin_dir,
        }
    }

    /// Create the user-level directory tree. Safe to call repeatedly.
    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.data_dir,
            &self.cache_dir,
            &self.config_dir,
            &self.channels_dir,
            &self.nixpkgs_dir,
            &self.envs_dir,
            &self.gcroots_dir,
            &self.bin_dir,
        ] {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn channel_dir(&self, channel: &str) -> PathBuf {
        self.channels_dir.join(channel)
    }

    pub fn channel_index(&self, channel: &str) -> PathBuf {
        self.channel_dir(channel).join("index.db")
    }

    pub fn channel_revision(&self, channel: &str) -> PathBuf {
        self.channel_dir(channel).join("revision")
    }

    /// Symlink to the extracted nixpkgs checkout for a channel.
    pub fn channel_checkout(&self, channel: &str) -> PathBuf {
        self.channel_dir(channel).join("nixpkgs")
    }

    pub fn nixpkgs_revision_dir(&self, revision: &str) -> PathBuf {
        self.nixpkgs_dir.join(revision)
    }

    pub fn env_dir(&self, env: &str) -> PathBuf {
        self.envs_dir.join(env)
    }

    pub fn env_current(&self, env: &str) -> PathBuf {
        self.env_dir(env).join("current")
    }

    pub fn env_generations(&self, env: &str) -> PathBuf {
        self.env_dir(env).join("generations")
    }

    pub fn gcroots_env(&self, env: &str) -> PathBuf {
        self.gcroots_dir.join(env)
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name).map(PathBuf::from)
}

fn base_data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| home_dir().join(".local/share"))
}

fn base_cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| home_dir().join(".cache"))
}

fn base_config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| home_dir().join(".config"))
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| Path::new("/").to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_hang_together() {
        let paths = RiasPaths::new(
            PathBuf::from("/data"),
            PathBuf::from("/cache"),
            PathBuf::from("/config"),
        );
        assert_eq!(paths.state_db, PathBuf::from("/data/state.db"));
        assert_eq!(
            paths.channel_index("nixpkgs-unstable"),
            PathBuf::from("/data/channels/nixpkgs-unstable/index.db")
        );
        assert_eq!(
            paths.env_current("default"),
            PathBuf::from("/data/envs/default/current")
        );
        assert_eq!(
            paths.nixpkgs_revision_dir("abc123"),
            PathBuf::from("/data/nixpkgs/abc123")
        );
    }
}

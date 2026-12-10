use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::paths::RiasPaths;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS envs (
  name        TEXT PRIMARY KEY,
  created_at  INTEGER NOT NULL,
  current_gen INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS packages (
  env                     TEXT NOT NULL,
  attr                    TEXT NOT NULL,
  name                    TEXT,
  version                 TEXT,
  store_path              TEXT NOT NULL,
  outputs_json            TEXT NOT NULL,
  outputs_to_install_json TEXT NOT NULL,
  main_program            TEXT,
  reason                  TEXT NOT NULL,
  channel                 TEXT NOT NULL,
  channel_rev             TEXT NOT NULL,
  priority                INTEGER NOT NULL,
  installed_at            INTEGER NOT NULL,
  PRIMARY KEY (env, attr)
);
CREATE TABLE IF NOT EXISTS generations (
  env       TEXT NOT NULL,
  id        INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  action    TEXT NOT NULL,
  note      TEXT,
  PRIMARY KEY (env, id)
);
CREATE TABLE IF NOT EXISTS generation_packages (
  env                     TEXT NOT NULL,
  gen                     INTEGER NOT NULL,
  attr                    TEXT NOT NULL,
  name                    TEXT,
  version                 TEXT,
  store_path              TEXT NOT NULL,
  outputs_json            TEXT NOT NULL,
  outputs_to_install_json TEXT NOT NULL,
  main_program            TEXT,
  reason                  TEXT NOT NULL,
  channel                 TEXT NOT NULL,
  channel_rev             TEXT NOT NULL,
  priority                INTEGER NOT NULL,
  installed_at            INTEGER NOT NULL,
  PRIMARY KEY (env, gen, attr)
);
CREATE TABLE IF NOT EXISTS links (
  path   TEXT PRIMARY KEY,
  env    TEXT NOT NULL,
  target TEXT NOT NULL,
  kind   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS files_cache (
  store_path   TEXT NOT NULL,
  file_path    TEXT NOT NULL,
  package_attr TEXT NOT NULL,
  PRIMARY KEY (store_path, file_path)
);
"#;

#[derive(Debug, Clone, Serialize)]
pub struct InstalledPackage {
    pub attr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub store_path: String,
    pub outputs: BTreeMap<String, String>,
    pub outputs_to_install: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_program: Option<String>,
    pub reason: String,
    pub channel: String,
    pub channel_rev: String,
    pub priority: i64,
    pub installed_at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Link {
    pub path: PathBuf,
    pub target: PathBuf,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[allow(dead_code)]
pub struct Generation {
    pub env: String,
    pub id: i64,
    pub created_at: i64,
    pub action: String,
    pub note: Option<String>,
}

pub struct State {
    conn: Connection,
}

impl State {
    pub fn open(paths: &RiasPaths, env: &str) -> Result<Self> {
        paths.ensure()?;
        let conn = Connection::open(&paths.state_db)
            .with_context(|| format!("opening state {}", paths.state_db.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        conn.execute(
            "INSERT OR IGNORE INTO envs(name, created_at, current_gen) VALUES (?1, ?2, 0)",
            params![env, now()],
        )?;
        Ok(Self { conn })
    }

    pub fn current_packages(&self, env: &str) -> Result<Vec<InstalledPackage>> {
        let mut statement = self.conn.prepare(
            "SELECT attr, name, version, store_path, outputs_json,
                    outputs_to_install_json, main_program, reason, channel,
                    channel_rev, priority, installed_at
             FROM packages WHERE env = ?1 ORDER BY attr",
        )?;
        let rows = statement.query_map([env], installed_from_row)?;
        let mut packages = Vec::new();
        for row in rows {
            packages.push(row?);
        }
        Ok(packages)
    }

    pub fn generation_packages(&self, env: &str, generation: i64) -> Result<Vec<InstalledPackage>> {
        let mut statement = self.conn.prepare(
            "SELECT attr, name, version, store_path, outputs_json,
                    outputs_to_install_json, main_program, reason, channel,
                    channel_rev, priority, installed_at
             FROM generation_packages WHERE env = ?1 AND gen = ?2 ORDER BY attr",
        )?;
        let rows = statement.query_map(params![env, generation], installed_from_row)?;
        let mut packages = Vec::new();
        for row in rows {
            packages.push(row?);
        }
        Ok(packages)
    }

    pub fn links(&self, env: &str) -> Result<Vec<Link>> {
        let mut statement = self
            .conn
            .prepare("SELECT path, target, kind FROM links WHERE env = ?1 ORDER BY path")?;
        let rows = statement.query_map([env], |row| {
            Ok(Link {
                path: PathBuf::from(row.get::<_, String>(0)?),
                target: PathBuf::from(row.get::<_, String>(1)?),
                kind: row.get(2)?,
            })
        })?;
        let mut links = Vec::new();
        for row in rows {
            links.push(row?);
        }
        Ok(links)
    }

    pub fn next_generation(&self, env: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(id), 0) + 1 FROM generations WHERE env = ?1",
            [env],
            |row| row.get(0),
        )?)
    }

    pub fn generation_exists(&self, env: &str, generation: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM generations WHERE env = ?1 AND id = ?2",
                params![env, generation],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    #[allow(dead_code)]
    pub fn current_generation(&self, env: &str) -> Result<i64> {
        Ok(self
            .conn
            .query_row(
                "SELECT current_gen FROM envs WHERE name = ?1",
                [env],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    #[allow(dead_code)]
    pub fn history(&self, env: &str, limit: usize) -> Result<Vec<Generation>> {
        let mut statement = self.conn.prepare(
            "SELECT env, id, created_at, action, note
             FROM generations WHERE env = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![env, limit as i64], |row| {
            Ok(Generation {
                env: row.get(0)?,
                id: row.get(1)?,
                created_at: row.get(2)?,
                action: row.get(3)?,
                note: row.get(4)?,
            })
        })?;
        let mut generations = Vec::new();
        for row in rows {
            generations.push(row?);
        }
        Ok(generations)
    }

    /// Generations that would be removed by keeping only the newest `keep`.
    pub fn prunable_generations(&self, env: &str, keep: usize) -> Result<Vec<i64>> {
        let keep = keep.max(1);
        let mut statement = self
            .conn
            .prepare("SELECT id FROM generations WHERE env = ?1 ORDER BY id DESC")?;
        let rows = statement.query_map([env], |row| row.get::<_, i64>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        Ok(ids.into_iter().skip(keep).collect())
    }

    pub fn prune_generations(&mut self, env: &str, keep: usize) -> Result<Vec<i64>> {
        let ids = self.prunable_generations(env, keep)?;
        if ids.is_empty() {
            return Ok(ids);
        }
        let tx = self.conn.transaction()?;
        for id in &ids {
            tx.execute(
                "DELETE FROM generation_packages WHERE env = ?1 AND gen = ?2",
                params![env, id],
            )?;
            tx.execute(
                "DELETE FROM generations WHERE env = ?1 AND id = ?2",
                params![env, id],
            )?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Replace the current package set and links, and record one immutable
    /// generation snapshot. The caller is responsible for building the
    /// environment directory and swapping the current symlink.
    pub fn commit(
        &mut self,
        env: &str,
        packages: &[InstalledPackage],
        links: &[Link],
        action: &str,
        note: Option<&str>,
    ) -> Result<i64> {
        let tx = self.conn.transaction()?;
        let generation: i64 = tx.query_row(
            "SELECT COALESCE(MAX(id), 0) + 1 FROM generations WHERE env = ?1",
            [env],
            |row| row.get(0),
        )?;

        tx.execute("DELETE FROM packages WHERE env = ?1", [env])?;
        tx.execute("DELETE FROM links WHERE env = ?1", [env])?;

        for package in packages {
            insert_package(&tx, env, package)?;
            insert_generation_package(&tx, env, generation, package)?;
        }
        for link in links {
            tx.execute(
                "INSERT INTO links(path, env, target, kind) VALUES (?1, ?2, ?3, ?4)",
                params![
                    link.path.to_string_lossy(),
                    env,
                    link.target.to_string_lossy(),
                    link.kind
                ],
            )?;
        }

        tx.execute(
            "INSERT INTO generations(env, id, created_at, action, note)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![env, generation, now(), action, note],
        )?;
        tx.execute(
            "UPDATE envs SET current_gen = ?2 WHERE name = ?1",
            params![env, generation],
        )?;
        tx.commit()?;
        Ok(generation)
    }
}

fn insert_package(conn: &Connection, env: &str, package: &InstalledPackage) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO packages(
           env, attr, name, version, store_path, outputs_json,
           outputs_to_install_json, main_program, reason, channel, channel_rev,
           priority, installed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            env,
            package.attr,
            package.name,
            package.version,
            package.store_path,
            serde_json::to_string(&package.outputs)?,
            serde_json::to_string(&package.outputs_to_install)?,
            package.main_program,
            package.reason,
            package.channel,
            package.channel_rev,
            package.priority,
            package.installed_at,
        ],
    )?;
    Ok(())
}

fn insert_generation_package(
    conn: &Connection,
    env: &str,
    generation: i64,
    package: &InstalledPackage,
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO generation_packages(
           env, gen, attr, name, version, store_path, outputs_json,
           outputs_to_install_json, main_program, reason, channel, channel_rev,
           priority, installed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            env,
            generation,
            package.attr,
            package.name,
            package.version,
            package.store_path,
            serde_json::to_string(&package.outputs)?,
            serde_json::to_string(&package.outputs_to_install)?,
            package.main_program,
            package.reason,
            package.channel,
            package.channel_rev,
            package.priority,
            package.installed_at,
        ],
    )?;
    Ok(())
}

fn installed_from_row(row: &rusqlite::Row) -> rusqlite::Result<InstalledPackage> {
    let outputs_json: String = row.get(4)?;
    let outputs: BTreeMap<String, String> =
        serde_json::from_str(&outputs_json).unwrap_or_else(|_| BTreeMap::new());
    let outputs_to_install_json: String = row.get(5)?;
    let outputs_to_install: Vec<String> =
        serde_json::from_str(&outputs_to_install_json).unwrap_or_else(|_| vec!["out".to_string()]);
    Ok(InstalledPackage {
        attr: row.get(0)?,
        name: row.get(1)?,
        version: row.get(2)?,
        store_path: row.get(3)?,
        outputs,
        outputs_to_install,
        main_program: row.get(6)?,
        reason: row.get(7)?,
        channel: row.get(8)?,
        channel_rev: row.get(9)?,
        priority: row.get(10)?,
        installed_at: row.get(11)?,
    })
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub struct StateLock {
    file: File,
}

impl StateLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening lock {}", path.display()))?;
        // SAFETY: the file descriptor is valid for the lifetime of `file`, and
        // flock does not retain the descriptor.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if result != 0 {
            bail!(
                "locking {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
        Ok(Self { file })
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        // SAFETY: see StateLock::acquire.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn temp_paths() -> RiasPaths {
        let base = std::env::temp_dir().join(format!(
            "rias-state-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        RiasPaths::new(base.join("data"), base.join("cache"), base.join("config"))
    }

    fn package(attr: &str, store_path: &str) -> InstalledPackage {
        InstalledPackage {
            attr: attr.to_string(),
            name: Some(format!("{attr}-1.0")),
            version: Some("1.0".to_string()),
            store_path: store_path.to_string(),
            outputs: BTreeMap::from([("out".to_string(), store_path.to_string())]),
            outputs_to_install: vec!["out".to_string()],
            main_program: None,
            reason: "explicit".to_string(),
            channel: "test".to_string(),
            channel_rev: "rev".to_string(),
            priority: 5,
            installed_at: 1,
        }
    }

    #[test]
    fn commits_and_loads_state() {
        let paths = temp_paths();
        let env = Config::default().env.name;
        let mut state = State::open(&paths, &env).unwrap();
        assert!(state.current_packages(&env).unwrap().is_empty());

        let links = vec![Link {
            path: paths.data_dir.join("link"),
            target: PathBuf::from("/nix/store/x"),
            kind: "bin".to_string(),
        }];
        let generation = state
            .commit(
                &env,
                &[package("hello", "/nix/store/hello")],
                &links,
                "install",
                None,
            )
            .unwrap();
        assert_eq!(generation, 1);
        assert_eq!(state.current_generation(&env).unwrap(), 1);
        assert_eq!(state.current_packages(&env).unwrap().len(), 1);
        assert_eq!(state.links(&env).unwrap(), links);

        let generation = state.commit(&env, &[], &[], "remove", None).unwrap();
        assert_eq!(generation, 2);
        assert_eq!(state.history(&env, 10).unwrap().len(), 2);
        assert!(state.current_packages(&env).unwrap().is_empty());
        assert!(state.links(&env).unwrap().is_empty());

        let _ = fs::remove_dir_all(paths.data_dir.parent().unwrap());
    }
}

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const COLUMNS: &str = "p.attr, p.name, p.pname, p.version, p.description, \
                       p.homepage, p.license, p.main_program, p.outputs_to_install, \
                       p.system, p.available, p.broken, p.unfree, p.insecure, \
                       p.unsupported, p.position";

const SCHEMA: &str = r#"
CREATE TABLE packages (
  rowid               INTEGER PRIMARY KEY,
  attr                TEXT NOT NULL UNIQUE,
  search_attr         TEXT NOT NULL,
  name                TEXT,
  pname               TEXT,
  version             TEXT,
  description         TEXT,
  homepage            TEXT,
  license             TEXT,
  main_program        TEXT,
  outputs_to_install  TEXT NOT NULL DEFAULT '["out"]',
  system              TEXT,
  available           INTEGER NOT NULL DEFAULT 1,
  broken              INTEGER NOT NULL DEFAULT 0,
  unfree              INTEGER NOT NULL DEFAULT 0,
  insecure            INTEGER NOT NULL DEFAULT 0,
  unsupported         INTEGER NOT NULL DEFAULT 0,
  position            TEXT
);
CREATE INDEX packages_pname ON packages(pname COLLATE NOCASE);
CREATE INDEX packages_search_attr ON packages(search_attr COLLATE NOCASE);
CREATE VIRTUAL TABLE packages_fts USING fts5(
  attr, search_attr, pname, name, description,
  content='packages', content_rowid='rowid',
  tokenize='unicode61 remove_diacritics 2'
);
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

const INSERT_SQL: &str = r#"
INSERT OR REPLACE INTO packages (
  attr, name, pname, version, description, homepage, license, main_program,
  outputs_to_install, system, available, broken, unfree, insecure, unsupported,
  position, search_attr
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
"#;

#[derive(Debug, Clone, Serialize)]
pub struct Package {
    pub attr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_program: Option<String>,
    pub outputs_to_install: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    pub available: bool,
    pub broken: bool,
    pub unfree: bool,
    pub insecure: bool,
    pub unsupported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexStats {
    pub channel: String,
    pub revision: String,
    pub packages: usize,
    pub built_at: i64,
}

/// Build an index from a `packages.json` stream (already decompressed).
/// The new database is written to a temporary path and renamed into place, so
/// a failed sync leaves the previous index untouched.
pub fn build<R: Read>(path: &Path, reader: R, channel: &str, revision: &str) -> Result<usize> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("index.db");
    let tmp = path.with_file_name(format!("{name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    match build_inner(&tmp, reader, channel, revision) {
        Ok(count) => {
            fs::rename(&tmp, path)
                .with_context(|| format!("moving {} to {}", tmp.display(), path.display()))?;
            Ok(count)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn build_inner<R: Read>(path: &Path, reader: R, channel: &str, revision: &str) -> Result<usize> {
    let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode=OFF;
         PRAGMA synchronous=OFF;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-65536;",
    )?;
    conn.execute_batch(SCHEMA)?;

    let tx = conn.transaction()?;
    let mut count = 0usize;
    {
        let mut insert = tx.prepare(INSERT_SQL)?;
        let mut deserializer = serde_json::Deserializer::from_reader(reader);
        IndexSeed {
            insert: &mut insert,
            count: &mut count,
        }
        .deserialize(&mut deserializer)?;
        deserializer.end()?;
    }

    tx.execute(
        "INSERT INTO packages_fts(packages_fts) VALUES('rebuild')",
        [],
    )?;

    let now = chrono::Utc::now().timestamp();
    {
        let mut meta = tx.prepare("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)")?;
        for (key, value) in [
            ("channel", channel.to_string()),
            ("revision", revision.to_string()),
            ("built_at", now.to_string()),
            ("packages", count.to_string()),
        ] {
            meta.execute(params![key, value])?;
        }
    }
    tx.commit()?;
    conn.execute_batch("PRAGMA optimize;")?;
    Ok(count)
}

struct IndexSeed<'a, 'conn> {
    insert: &'a mut rusqlite::Statement<'conn>,
    count: &'a mut usize,
}

impl<'de, 'a, 'conn> DeserializeSeed<'de> for IndexSeed<'a, 'conn> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(DocVisitor {
            insert: self.insert,
            count: self.count,
        })
    }
}

struct DocVisitor<'a, 'conn> {
    insert: &'a mut rusqlite::Statement<'conn>,
    count: &'a mut usize,
}

impl<'de, 'a, 'conn> Visitor<'de> for DocVisitor<'a, 'conn> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a nixpkgs packages.json document")
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "packages" => {
                    map.next_value_seed(PackagesSeed {
                        insert: self.insert,
                        count: self.count,
                    })?;
                }
                _ => {
                    let _: IgnoredAny = map.next_value()?;
                }
            }
        }
        Ok(())
    }
}

struct PackagesSeed<'a, 'conn> {
    insert: &'a mut rusqlite::Statement<'conn>,
    count: &'a mut usize,
}

impl<'de, 'a, 'conn> DeserializeSeed<'de> for PackagesSeed<'a, 'conn> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<(), D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(PackagesVisitor {
            insert: self.insert,
            count: self.count,
        })
    }
}

struct PackagesVisitor<'a, 'conn> {
    insert: &'a mut rusqlite::Statement<'conn>,
    count: &'a mut usize,
}

impl<'de, 'a, 'conn> Visitor<'de> for PackagesVisitor<'a, 'conn> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a map of nixpkgs package attributes")
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        while let Some(attr) = map.next_key::<String>()? {
            let entry: PackageEntry = map.next_value()?;
            let meta = entry.meta.unwrap_or_default();
            let mut outputs = meta.outputs_to_install.unwrap_or_default();
            if outputs.is_empty() {
                outputs.push("out".to_string());
            }
            let outputs_json =
                serde_json::to_string(&outputs).unwrap_or_else(|_| "[\"out\"]".to_string());
            let search_attr = search_attr(&attr);
            let homepage = homepage_label(meta.homepage);
            let license = license_label(meta.license);

            self.insert
                .execute(params![
                    attr,
                    entry.name,
                    entry.pname,
                    entry.version,
                    meta.description,
                    homepage,
                    license,
                    meta.main_program,
                    outputs_json,
                    entry.system,
                    meta.available as i64,
                    meta.broken as i64,
                    meta.unfree as i64,
                    meta.insecure as i64,
                    meta.unsupported as i64,
                    meta.position,
                    search_attr,
                ])
                .map_err(serde::de::Error::custom)?;
            *self.count += 1;
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct PackageEntry {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    pname: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    meta: Option<Meta>,
}

#[derive(Debug, Deserialize)]
struct Meta {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    homepage: Option<Value>,
    #[serde(default)]
    license: Option<Value>,
    #[serde(default, rename = "mainProgram")]
    main_program: Option<String>,
    #[serde(default, rename = "outputsToInstall")]
    outputs_to_install: Option<Vec<String>>,
    #[serde(default = "default_true")]
    available: bool,
    #[serde(default)]
    broken: bool,
    #[serde(default)]
    unfree: bool,
    #[serde(default)]
    insecure: bool,
    #[serde(default)]
    unsupported: bool,
    #[serde(default)]
    position: Option<String>,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            description: None,
            homepage: None,
            license: None,
            main_program: None,
            outputs_to_install: None,
            available: true,
            broken: false,
            unfree: false,
            insecure: false,
            unsupported: false,
            position: None,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Normalise versioned package-set prefixes so `python3Packages.requests`
/// matches `python313Packages.requests` in the index.
fn search_attr(attr: &str) -> String {
    if let Some(rest) = attr.strip_prefix("python3") {
        if let Some(position) = rest.find("Packages") {
            let (version, tail) = rest.split_at(position);
            if !version.is_empty() && version.chars().all(|c| c.is_ascii_digit()) {
                return format!("python3Packages{tail}");
            }
        }
    }
    attr.to_string()
}

fn homepage_label(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(text) => non_empty(text),
        Value::Array(items) => {
            let labels: Vec<String> = items
                .into_iter()
                .filter_map(|item| homepage_label(Some(item)))
                .collect();
            if labels.is_empty() {
                None
            } else {
                Some(labels.join(", "))
            }
        }
        Value::Object(map) => map.get("url").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

fn license_label(value: Option<Value>) -> Option<String> {
    let value = value?;
    let mut labels = Vec::new();
    collect_license(&value, &mut labels);
    if labels.is_empty() {
        None
    } else {
        Some(labels.join(", "))
    }
}

fn collect_license(value: &Value, labels: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if !text.is_empty() && !labels.contains(text) {
                labels.push(text.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_license(item, labels);
            }
        }
        Value::Object(map) => {
            for key in ["spdxId", "shortName", "fullName", "name"] {
                if let Some(text) = map.get(key).and_then(Value::as_str) {
                    if !text.is_empty() && !labels.iter().any(|label| label == text) {
                        labels.push(text.to_string());
                    }
                    break;
                }
            }
        }
        _ => {}
    }
}

fn non_empty(text: String) -> Option<String> {
    if text.is_empty() { None } else { Some(text) }
}

pub struct Index {
    conn: Connection,
}

impl Index {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_file() {
            bail!("{} does not exist; run `rias sync` first", path.display());
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening index {}", path.display()))?;
        Ok(Self { conn })
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn revision(&self) -> Result<String> {
        Ok(self.meta("revision")?.unwrap_or_default())
    }

    pub fn count(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM packages", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    pub fn stats(&self) -> Result<IndexStats> {
        let packages = self.count()?;
        let built_at = self
            .meta("built_at")?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        Ok(IndexStats {
            channel: self.meta("channel")?.unwrap_or_default(),
            revision: self.revision()?,
            packages,
            built_at,
        })
    }

    pub fn search(&self, query: &str, limit: usize, include_all: bool) -> Result<Vec<Package>> {
        let limit = limit.clamp(1, 500);
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let filter = if include_all {
            ""
        } else {
            " AND p.available = 1 AND p.broken = 0 AND p.unfree = 0 AND p.unsupported = 0"
        };

        let mut results = Vec::new();
        let mut seen = HashSet::new();

        if let Some(match_query) = fts_query(query) {
            let sql = format!(
                "SELECT {COLUMNS}
                 FROM packages p
                 JOIN packages_fts ON packages_fts.rowid = p.rowid
                 WHERE packages_fts MATCH ?1{filter}
                 ORDER BY
                   CASE
                     WHEN p.attr = ?2 COLLATE NOCASE THEN 0
                     WHEN p.pname = ?2 COLLATE NOCASE THEN 1
                     WHEN p.search_attr = ?2 COLLATE NOCASE THEN 2
                     WHEN p.attr LIKE ?3 OR p.pname LIKE ?3 THEN 3
                     ELSE 4
                   END,
                   bm25(packages_fts, 4.0, 4.0, 3.0, 2.0, 1.0),
                   p.attr
                 LIMIT ?4"
            );
            let prefix = format!("{query}%");
            let mut statement = self.conn.prepare(&sql)?;
            let rows = statement.query_map(
                params![match_query, query, prefix, limit as i64],
                package_from_row,
            )?;
            for row in rows {
                let package = row?;
                if seen.insert(package.attr.clone()) {
                    results.push(package);
                }
            }
        }

        if results.len() < limit {
            let remaining = limit - results.len();
            let like = format!("%{query}%");
            let sql = format!(
                "SELECT {COLUMNS}
                 FROM packages p
                 WHERE (p.attr LIKE ?1 OR p.search_attr LIKE ?1 OR p.pname LIKE ?1
                        OR p.name LIKE ?1 OR p.description LIKE ?1){filter}
                 ORDER BY
                   CASE
                     WHEN p.attr = ?2 COLLATE NOCASE THEN 0
                     WHEN p.pname = ?2 COLLATE NOCASE THEN 1
                     WHEN p.search_attr = ?2 COLLATE NOCASE THEN 2
                     WHEN p.attr LIKE ?3 OR p.pname LIKE ?3 THEN 3
                     ELSE 4
                   END,
                   p.attr
                 LIMIT ?4"
            );
            let prefix = format!("{query}%");
            let mut statement = self.conn.prepare(&sql)?;
            let rows = statement.query_map(
                params![like, query, prefix, (remaining * 2) as i64],
                package_from_row,
            )?;
            for row in rows {
                let package = row?;
                if results.len() >= limit {
                    break;
                }
                if seen.insert(package.attr.clone()) {
                    results.push(package);
                }
            }
        }

        Ok(results)
    }

    pub fn info(&self, term: &str) -> Result<Option<Package>> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(None);
        }

        if let Some(package) = self.find_by_attr(term)? {
            return Ok(Some(package));
        }

        let mut statement = self.conn.prepare(&format!(
            "SELECT {COLUMNS}
             FROM packages p
             WHERE p.pname = ?1 COLLATE NOCASE
             ORDER BY p.available DESC, p.broken ASC, p.unfree ASC, p.attr
             LIMIT 1"
        ))?;
        let package = statement.query_row([term], package_from_row).optional()?;
        if package.is_some() {
            return Ok(package);
        }

        if let Some(rewritten) = self.python_alias(term)? {
            if let Some(package) = self.find_by_attr(&rewritten)? {
                return Ok(Some(package));
            }
        }

        Ok(None)
    }

    fn find_by_attr(&self, attr: &str) -> Result<Option<Package>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM packages p WHERE p.attr = ?1 COLLATE NOCASE LIMIT 1"
        ))?;
        Ok(statement.query_row([attr], package_from_row).optional()?)
    }

    fn python_alias(&self, term: &str) -> Result<Option<String>> {
        let Some(rest) = term.strip_prefix("python3Packages.") else {
            return Ok(None);
        };
        let Some(python) = self.find_by_attr("python3")? else {
            return Ok(None);
        };
        let Some(version) = python.version else {
            return Ok(None);
        };
        let Some(minor) = version.split('.').nth(1) else {
            return Ok(None);
        };
        if !minor.chars().all(|c| c.is_ascii_digit()) {
            return Ok(None);
        }
        Ok(Some(format!("python3{minor}Packages.{rest}")))
    }
}

fn fts_query(input: &str) -> Option<String> {
    let tokens: Vec<String> = input
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
        .map(|token| format!("{token}*"))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn package_from_row(row: &rusqlite::Row) -> rusqlite::Result<Package> {
    let outputs_json: String = row.get(8)?;
    let outputs_to_install: Vec<String> =
        serde_json::from_str(&outputs_json).unwrap_or_else(|_| vec!["out".to_string()]);
    Ok(Package {
        attr: row.get(0)?,
        name: row.get(1)?,
        pname: row.get(2)?,
        version: row.get(3)?,
        description: row.get(4)?,
        homepage: row.get(5)?,
        license: row.get(6)?,
        main_program: row.get(7)?,
        outputs_to_install,
        system: row.get(9)?,
        available: row.get::<_, i64>(10)? != 0,
        broken: row.get::<_, i64>(11)? != 0,
        unfree: row.get::<_, i64>(12)? != 0,
        insecure: row.get::<_, i64>(13)? != 0,
        unsupported: row.get::<_, i64>(14)? != 0,
        position: row.get(15)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;

    const SAMPLE: &str = r#"{
      "version": "2",
      "packages": {
        "hello": {
          "name": "hello-2.12.3",
          "pname": "hello",
          "version": "2.12.3",
          "system": "x86_64-linux",
          "meta": {
            "available": true,
            "broken": false,
            "unfree": false,
            "insecure": false,
            "unsupported": false,
            "description": "Program that produces a familiar, friendly greeting",
            "homepage": "https://www.gnu.org/software/hello/",
            "license": {"spdxId": "GPL-3.0-or-later"},
            "mainProgram": "hello",
            "outputsToInstall": ["out"],
            "position": "pkgs/by-name/he/hello/package.nix:58"
          }
        },
        "ripgrep": {
          "name": "ripgrep-16.0.0",
          "pname": "ripgrep",
          "version": "16.0.0",
          "system": "x86_64-linux",
          "meta": {
            "description": "Search tool",
            "available": true,
            "license": "MIT"
          }
        },
        "python3": {
          "name": "python3-3.13.7",
          "pname": "python3",
          "version": "3.13.7",
          "meta": {"description": "Python"}
        },
        "python313Packages.requests": {
          "name": "python3.13-requests-2.34.2",
          "pname": "requests",
          "version": "2.34.2",
          "meta": {"description": "HTTP library for Python"}
        },
        "broken-pkg": {
          "name": "broken-pkg-1.0",
          "pname": "broken-pkg",
          "version": "1.0",
          "meta": {
            "available": false,
            "broken": true,
            "unfree": true,
            "description": "A broken and unfree package"
          }
        }
      }
    }"#;

    fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "rias-index-test-{}-{}.db",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ))
    }

    #[test]
    fn builds_and_queries_index() {
        let path = temp_path();
        let count = build(&path, Cursor::new(SAMPLE), "test", "rev-1").unwrap();
        assert_eq!(count, 5);

        let index = Index::open(&path).unwrap();
        assert_eq!(index.count().unwrap(), 5);
        assert_eq!(index.revision().unwrap(), "rev-1");

        let hello = index.info("hello").unwrap().unwrap();
        assert_eq!(hello.attr, "hello");
        assert_eq!(hello.version.as_deref(), Some("2.12.3"));
        assert_eq!(hello.license.as_deref(), Some("GPL-3.0-or-later"));

        let results = index.search("friendly", 10, false).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].attr, "hello");

        let broken = index.search("broken", 10, false).unwrap();
        assert!(broken.is_empty());
        let broken = index.search("broken", 10, true).unwrap();
        assert_eq!(broken.len(), 1);

        let requests = index.search("python3Packages.requests", 10, false).unwrap();
        assert_eq!(requests[0].attr, "python313Packages.requests");

        let alias = index.info("python3Packages.requests").unwrap().unwrap();
        assert_eq!(alias.attr, "python313Packages.requests");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn fts_query_is_safe() {
        assert_eq!(fts_query("hello").as_deref(), Some("hello*"));
        assert_eq!(
            fts_query("python3Packages.requests").as_deref(),
            Some("python3Packages* requests*")
        );
        assert_eq!(
            fts_query("\"quoted\" AND *").as_deref(),
            Some("quoted* AND*")
        );
        assert_eq!(fts_query("   ").as_deref(), None);
    }
}

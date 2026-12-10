use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::config::Config;
use crate::paths::RiasPaths;

const EVAL_EXPR: &str = r#"
{ attrsJson, nixpkgsPath, allowUnfree, allowBroken }:
let
  attrs = builtins.fromJSON attrsJson;
  pkgs = import nixpkgsPath {
    config = {
      allowUnfree = allowUnfree;
      allowBroken = allowBroken;
      allowUnsupportedSystem = false;
    };
  };
  get =
    p:
    builtins.foldl' (v: n: v.${n}) pkgs
      (builtins.filter builtins.isString (builtins.split "\\." p));
  one =
    p:
    let
      attempt = builtins.tryEval (
        let
          v = get p;
          meta = v.meta or { };
          outputNames = v.outputs or [ "out" ];
          outputPaths = builtins.listToAttrs (
            map (name: { name = name; value = v.${name}; }) outputNames
          );
          license =
            if builtins.isAttrs (meta.license or null) then
              (meta.license.spdxId or meta.license.fullName or null)
            else if builtins.isString (meta.license or null) then
              meta.license
            else
              null;
        in
        {
          attr = p;
          name = v.name or null;
          pname = v.pname or null;
          version = v.version or null;
          system = v.system or null;
          path = v.outPath or null;
          drv = v.drvPath or null;
          outputs = outputPaths;
          outputsToInstall = meta.outputsToInstall or [ "out" ];
          mainProgram = meta.mainProgram or null;
          available = meta.available or true;
          broken = meta.broken or false;
          unfree = meta.unfree or false;
          insecure = meta.insecure or false;
          unsupported = meta.unsupported or false;
          license = license;
          position = meta.position or null;
        }
      );
    in
    if attempt.success then
      attempt.value // { ok = true; }
    else
      { attr = p; ok = false; };
in
map one attrs
"#;

#[derive(Debug, Clone)]
pub struct Nix {
    pub nix: PathBuf,
    pub nix_store: PathBuf,
    pub nix_instantiate: PathBuf,
    pub store_dir: PathBuf,
    empty_config: PathBuf,
    eval_file: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct EvalPackage {
    pub attr: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub pname: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub drv: Option<String>,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    #[serde(default, rename = "outputsToInstall")]
    pub outputs_to_install: Vec<String>,
    #[serde(default, rename = "mainProgram")]
    pub main_program: Option<String>,
    #[serde(default = "default_true")]
    pub available: bool,
    #[serde(default)]
    pub broken: bool,
    #[serde(default)]
    pub unfree: bool,
    #[serde(default)]
    pub insecure: bool,
    #[serde(default)]
    pub unsupported: bool,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub position: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Nix {
    pub fn detect(paths: &RiasPaths, config: &Config) -> Result<Self> {
        let nix = find_nix(paths).ok_or_else(|| {
            anyhow::anyhow!("nix was not found; install Nix or run `rias setup` (see PLAN.md)")
        })?;
        let nix_store = tool(paths, &nix, "nix-store")?;
        let nix_instantiate = tool(paths, &nix, "nix-instantiate")?;
        let empty_config = paths.config_dir.join("empty-nixpkgs-config.nix");
        if !empty_config.is_file() {
            fs::create_dir_all(&paths.config_dir)
                .with_context(|| format!("creating {}", paths.config_dir.display()))?;
            fs::write(&empty_config, "{ }\n")
                .with_context(|| format!("writing {}", empty_config.display()))?;
        }
        fs::create_dir_all(&paths.cache_dir)
            .with_context(|| format!("creating {}", paths.cache_dir.display()))?;
        let eval_file = paths.cache_dir.join("eval.nix");
        fs::write(&eval_file, EVAL_EXPR)
            .with_context(|| format!("writing {}", eval_file.display()))?;
        Ok(Self {
            nix,
            nix_store,
            nix_instantiate,
            store_dir: config.store.dir.clone(),
            empty_config,
            eval_file,
        })
    }

    pub fn version(&self) -> Result<String> {
        let output = Command::new(&self.nix)
            .arg("--version")
            .output()
            .with_context(|| format!("running {}", self.nix.display()))?;
        if !output.status.success() {
            bail!("{} --version failed", self.nix.display());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("unknown")
            .trim()
            .to_string())
    }

    pub fn ensure_store(&self) -> Result<()> {
        let store_path = self.store_dir.join("store");
        if !store_path.is_dir() {
            bail!(
                "{} does not exist; run `rias setup` to create the single-user store",
                store_path.display()
            );
        }
        if !dir_writable(&store_path) {
            bail!(
                "{} is not writable; run `rias setup` or use a store you own",
                store_path.display()
            );
        }
        Ok(())
    }

    pub fn eval(
        &self,
        checkout: &Path,
        attrs: &[String],
        allow_unfree: bool,
        allow_broken: bool,
        allow_insecure: bool,
    ) -> Result<Vec<EvalPackage>> {
        if attrs.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_store()?;
        let attrs_json = serde_json::to_string(attrs)?;
        let mut command = Command::new(&self.nix_instantiate);
        command
            .arg("--eval")
            .arg("--strict")
            .arg("--json")
            .arg("--argstr")
            .arg("attrsJson")
            .arg(attrs_json)
            .arg("--argstr")
            .arg("nixpkgsPath")
            .arg(checkout)
            .arg("--arg")
            .arg("allowUnfree")
            .arg(bool_expr(allow_unfree))
            .arg("--arg")
            .arg("allowBroken")
            .arg(bool_expr(allow_broken))
            .arg("--option")
            .arg("allow-import-from-derivation")
            .arg("false")
            .arg(&self.eval_file)
            .env("NIX_PATH", "")
            .env("NIXPKGS_CONFIG", &self.empty_config)
            .stdin(Stdio::null());

        if allow_insecure {
            command.env("NIXPKGS_ALLOW_INSECURE", "1");
        } else {
            command.env_remove("NIXPKGS_ALLOW_INSECURE");
        }

        let output = command
            .output()
            .with_context(|| format!("running {}", self.nix_instantiate.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "nix evaluation failed for {} package(s):\n{}",
                attrs.len(),
                tail(&stderr, 6000)
            );
        }
        let packages: Vec<EvalPackage> =
            serde_json::from_slice(&output.stdout).context("parsing nix evaluation output")?;
        Ok(packages)
    }

    pub fn realise(
        &self,
        outputs: &[String],
        drvs: &[String],
        build: bool,
        offline: bool,
        root: Option<&Path>,
    ) -> Result<()> {
        self.ensure_store()?;
        let paths: &[String] = if build { drvs } else { outputs };
        if paths.is_empty() {
            return Ok(());
        }
        let mut command = Command::new(&self.nix_store);
        command
            .arg("--realise")
            .arg("--keep-going")
            .arg("--option")
            .arg("substitute")
            .arg(if offline { "false" } else { "true" })
            .arg("--option")
            .arg("http-connections")
            .arg("64")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(root) = root {
            if let Some(parent) = root.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            command.arg("--add-root").arg(root);
        }
        if !build {
            command.arg("--option").arg("max-jobs").arg("0");
        }
        for path in paths {
            command.arg(path);
        }
        let status = command
            .status()
            .with_context(|| format!("running {}", self.nix_store.display()))?;
        if !status.success() {
            if build {
                bail!("nix-store failed to build the requested derivations");
            }
            bail!(
                "the requested outputs are not available in the binary cache; \
                 rerun with --build to compile them from source"
            );
        }
        Ok(())
    }

    pub fn add_gc_root(&self, root: &Path, store_path: &str) -> Result<()> {
        if let Some(parent) = root.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        if root.exists() {
            fs::remove_file(root)
                .with_context(|| format!("removing old root {}", root.display()))?;
        }
        let output = Command::new(&self.nix_store)
            .arg("--add-root")
            .arg(root)
            .arg("--realise")
            .arg(store_path)
            .output()
            .with_context(|| format!("adding GC root {}", root.display()))?;
        if !output.status.success() {
            bail!(
                "cannot add GC root {} for {}: {}",
                root.display(),
                store_path,
                tail(&String::from_utf8_lossy(&output.stderr), 2000)
            );
        }
        Ok(())
    }

    /// Ask the binary cache for the closure size of the given output paths.
    /// This is a preview for the install plan; failure is not fatal.
    pub fn closure_size(&self, paths: &[String]) -> Result<Option<u64>> {
        if paths.is_empty() {
            return Ok(None);
        }
        let output = Command::new(&self.nix)
            .arg("--extra-experimental-features")
            .arg("nix-command")
            .arg("path-info")
            .arg("--store")
            .arg("https://cache.nixos.org")
            .arg("--json")
            .arg("--closure-size")
            .args(paths)
            .output()
            .context("querying closure size")?;
        if !output.status.success() {
            return Ok(None);
        }
        let value: Value = serde_json::from_slice(&output.stdout)?;
        let total = value
            .as_object()
            .map(|packages| {
                packages
                    .values()
                    .filter_map(|package| package.get("closureSize").and_then(Value::as_u64))
                    .sum()
            })
            .unwrap_or(0);
        if total == 0 {
            Ok(None)
        } else {
            Ok(Some(total))
        }
    }

    /// Run the Nix garbage collector. With `print_dead`, only list the paths
    /// that would be deleted.
    pub fn gc(&self, print_dead: bool) -> Result<Vec<String>> {
        self.ensure_store()?;
        let mut command = Command::new(&self.nix_store);
        command.arg("--gc");
        if print_dead {
            command.arg("--print-dead");
        }
        let output = command
            .output()
            .with_context(|| format!("running {} --gc", self.nix_store.display()))?;
        if !output.status.success() {
            bail!(
                "nix-store --gc failed: {}",
                tail(&String::from_utf8_lossy(&output.stderr), 4000)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect())
    }
}

fn tool(paths: &RiasPaths, nix: &Path, name: &str) -> Result<PathBuf> {
    if let Some(path) = which(name) {
        return Ok(path);
    }
    fs::create_dir_all(&paths.bin_dir)
        .with_context(|| format!("creating {}", paths.bin_dir.display()))?;
    let link = paths.bin_dir.join(name);
    if !link.exists() {
        std::os::unix::fs::symlink(nix, &link)
            .with_context(|| format!("linking {} -> {}", link.display(), nix.display()))?;
    }
    Ok(link)
}

pub fn find_nix(paths: &RiasPaths) -> Option<PathBuf> {
    if let Some(raw) = env::var_os("RIAS_NIX") {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Some(path);
        }
        return None;
    }

    let mut candidates = vec![
        paths.bin_dir.join("nix"),
        PathBuf::from("/nix/var/nix/profiles/default/bin/nix"),
        PathBuf::from("/run/current-system/sw/bin/nix"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".nix-profile/bin/nix"));
    }
    if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(path);
    }
    which("nix")
}

fn which(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

fn bool_expr(value: bool) -> &'static str {
    if value { "true" } else { "false" }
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

fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut start = text.len() - limit;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("...{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_is_char_safe() {
        let text = "hello wörld";
        assert_eq!(tail(text, 100), text);
        assert!(tail(text, 8).starts_with("..."));
    }
}

# rias - design and implementation plan

Status: M0-M3 implemented, 2026-12-10
Target: Linux, x86_64 and aarch64
Language: Rust (edition 2024)
License: GPL-3.0-or-later

Implementation status:

- M0 done: CLI, shortcuts, config, XDG paths, ASCII UI, doctor, completions.
- M1 done: channel sync, streaming packages.json index, SQLite FTS5 search,
  info, primary/fallback lookup, Python package-set aliases.
- M2 done: static Nix bootstrap, single-user store init, targeted evaluation,
  binary-cache realisation, state DB, environment generations, link farm,
  install/remove/list/files/owns, GC roots.
- M3 done: upgrades with per-package channel tracking, `--prefer-unstable`,
  history, rollback, clean/orphans/autoremove, `run`.
- Distribution started: repository github.com/etokiyra/rias, v0.1.0 release
  with static musl and gnu assets, one-line installers at
  kiyra.dev/rias/install.sh and kaworilinux.org/rias/install.sh.
- Next: M4, the native narinfo/NAR store client and faster parallel fetch.

## 1. What rias is

`rias` is an imperative, fast package manager for nixpkgs that runs on any
Linux distribution.

You type:

```sh
rias install firefox
rias upgrade
rias remove firefox
```

and it resolves the package, fetches the prebuilt Nix binary and its closure,
puts it in `/nix/store`, and exposes it through a normal `PATH` and XDG
integration. You never write a flake, a Nix expression or a declarative system
configuration unless you want to.

`rias` is not:

- a NixOS replacement;
- a wrapper around `nix profile` (the user-facing model, store index, state,
  environments and links are ours);
- a runtime sandbox. Nix packages are hermetic in the filesystem sense: they
  link against `/nix/store` paths instead of the host's `/usr/lib`, so they do
  not fight the distro. They are still ordinary processes and can read your
  home directory and use the network. We will not claim otherwise. A future
  `rias run --isolate` can add bubblewrap.

It is the same relationship rei has with libalpm: rei owns the resolver, the
downloader, the UX and the safety layer, and treats libalpm as the low-level
package engine. rias owns the index, the resolver, the imperative environment,
the links, the state and the UX, and treats Nix as the low-level evaluation
and store engine. A native store client replaces more of Nix later.

## 2. The key discovery that makes this practical

The obvious design is to run `nix-env -qa --json` and build a local package
index. That is unusably slow. Measured on this machine on 2026-12-10 with the
nixpkgs-unstable channel:

| Operation | Time | Output |
|---|---:|---|
| `nix-env -f nixpkgs -qa --json --out-path --drv-path` | 652 s | 46 MB JSON |
| `builtins.attrNames (import nixpkgs {})` | 0.3 s | 28,983 top-level names |
| targeted eval of 20 packages (warm) | 4.2-4.8 s | metadata + out paths |
| targeted eval of 20 packages (cold) | 16.4 s | metadata + out paths |

But NixOS channels publish exactly the index we need:

- `https://channels.nixos.org/nixpkgs-unstable/packages.json.br`
  - 10.6 MB compressed, 403 MB decompressed
  - 152,677 package attributes, including nested sets such as
    `python313Packages.requests`
  - full `meta` (description, homepage, license, platforms, broken, unfree,
    insecure, position, mainProgram, outputsToInstall)
  - `outputs` are present but **null**, so the index cannot install directly
- `https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.xz`
  - 39 MB compressed, 346 MB extracted
  - the matching nixpkgs checkout, needed for targeted evaluation
- `https://channels.nixos.org/nixpkgs-unstable/git-revision`
  - the revision that ties the two artifacts together

So:

1. `rias sync` downloads two 10 MB metadata files and (lazily) the matching
   39 MB source tarballs.
2. It streams the metadata into a local SQLite FTS index. No Nix evaluation of
   the whole package set is ever needed.
3. `rias search` and `rias info` are local SQLite queries.
4. `rias install` evaluates only the packages it is about to install, in one
   Nix process, to get `outPath` and `drvPath`, then lets Nix substitute the
   closure from `cache.nixos.org`.

This is the difference between a package manager that feels instant and one
that feels like `nix-env`.

## 3. Architecture

```text
rias (Rust)
  cli / shortcuts / ui
        |
        v
  resolver <---- index.unstable.db <---- channel sync (packages.json.br)
        |     <---- index.stable.db   <---- channel sync (packages.json.br)
        v
  state.db / env generations / link farm (PATH + XDG)
        |
        v
  nix backend (subprocess, hidden from the user)
    eval one or N attrs | realise paths | gc | path-info | gc roots
        |
        v
  /nix/store <---- https://cache.nixos.org (signed NARs)
        ^
        |
  nixpkgs checkout pinned to the same revisions as the indexes
```

Two planes:

- **Control plane**: channel artifacts, SQLite index, state, environments,
  links, generations. This is rias code.
- **Data plane**: the Nix store and binary cache. In v1 this goes through the
  `nix`/`nix-store` binaries. In v2 a native narinfo/NAR client takes over the
  download path (see milestone M4).

Why not implement a Nix evaluator? Nixpkgs is one of the largest expressions
in the Nix language; a second evaluator would be a multi-year project and
would drift. Why not link libnix? There is no stable C ABI. A subprocess with
a pinned Nix version is the honest boundary, just as rei's boundary with
libalpm is a library boundary, not a reimplementation of alpm.

Why not nix-portable? Its last release is from 2024, it disables profile and
channel management, and it relies on proot/bwrap with a virtual store. We need
a real `/nix/store` so installed binaries work outside a wrapper. A one-time
sudo to create `/nix` is a better trade for a system package manager.

## 4. Bootstrap and the store

Nix-built binaries bake `/nix/store/...` into their ELF interpreter and RPATH
or use it in shebangs. `/nix/store` is therefore not optional and cannot be
relocated. The plan:

### 4.1 Detection order

1. `RIAS_NIX` points at a `nix` binary: use it.
2. `nix` on `PATH` and a usable store: use it.
3. A `nix` binary cached by rias: use it.
4. Nothing: `rias setup` offers to install one.

### 4.2 Store modes

- **Single-user store (default on non-NixOS, including Artix/OpenRC)**:
  `/nix` is created once with sudo and owned by the invoking user, then
  `nix-store --init` runs as that user. No daemon, no systemd, no OpenRC
  service. All later operations are unprivileged. This is the recommended
  universal mode.
- **Existing multi-user store/daemon**: detect
  `/nix/var/nix/daemon-socket/socket` and use it. Do not touch ownership.
- **Root-owned store without a daemon**: refuse to silently sudo every
  command. Explain the choices (`rias setup` to fix ownership or install the
  daemon) and exit.
- **System mode**: `rias setup --system` delegates to the official multi-user
  installer when the distro has a supported service manager. Not the default,
  and not required for the core product.
- **Rootless mode** (M6, optional): store under the user's home, bind-mounted
  at `/nix` inside a user namespace, with wrappers for every exposed binary.
  This avoids sudo entirely but adds per-execution overhead and complexity.

### 4.3 Nix binary source

- Prefer the distro package if present (Artix has `nix 2.36.0`).
- Otherwise download a pinned static Nix binary:
  - Nix 2.37+ publishes `nix-static-x86_64-linux` and
    `nix-static-aarch64-linux` on `releases.nixos.org` with a `.sha256`.
  - As of this writing 2.36.0 does not have the static asset yet; the
    equivalent Hydra job `buildStatic.nix-cli.x86_64-linux` does.
- Interim bootstrap can use the official release tarball / installer with
  `--no-daemon`, or the Hydra static binary pinned by hash.
- Every download is SHA-256 verified before execution.
- Minimum supported Nix: 2.18; target 2.36/2.37.

### 4.4 `rias setup`

1. Check Linux, architecture, disk space and `/nix` state.
2. Install or locate Nix (with consent for the one sudo step).
3. Create `~/.config/rias`, `~/.local/share/rias`, `~/.cache/rias`.
4. Create/patch `nix.conf`: substituters, trusted public key
   `cache.nixos.org-1`, `sandbox` where supported, no accidental user config.
5. Download the channels and build the indexes.
6. Verify `~/.local/bin` is in `PATH`; if not, offer a shell hook.
7. Run `rias doctor` and print a compact summary.

## 5. Channels and sync

Two channels are configured:

- **primary**: `nixpkgs-unstable` (rolling, matches Artix and gets cache builds
  quickly).
- **fallback**: the current stable channel, `nixos-26.11`.

Resolution searches the primary channel first. If a package is not found
there, rias searches the fallback and says which channel it came from. Search
also falls back when the primary query has no hits. If the primary has the
attr but it is broken/unsupported, rias reports that and suggests
`--channel stable` rather than silently choosing a different version.

Each package remembers the channel it was installed from. `rias upgrade`
keeps each package on its own channel by default, so a package that only exists
in stable does not suddenly jump to unstable. `--channel <name>` overrides the
channel for one command; `--channel all` merges both indexes for search.

`rias sync`:

1. Read both channels' `git-revision` files in parallel.
2. For each channel whose revision changed (or when `--force` is given):
   - download `packages.json.br` and build `index.db` in a temporary file,
     then rename it into place;
   - for the primary channel, download and extract `nixexprs.tar.xz` in
     parallel, verify its `.git-revision`, and atomically switch a `current`
     symlink;
   - for the fallback channel, defer the 39 MB checkout until the first
     fallback package is actually installed or upgraded;
   - keep the previous index/checkout until the next successful sync.
3. A sync failure for one channel does not destroy the other channel's index.

Configuration:

```toml
[channels]
primary = "nixpkgs-unstable"
fallback = "nixos-26.11"

[channels.pins]
# optional: freeze a channel to a revision
# primary = "9215894a320ddc5c43b6bae70a5aee66b7fe061a"

[store]
dir = "/nix"
allow_unfree = false
allow_broken = false
allow_insecure = false
build = false

[env]
name = "default"
link_dir = "~/.local/bin"
xdg_links = true

[downloads]
parallel = 8

[gc]
keep_generations = 10

[ui]
color = "auto"
```

The index build streams the brotli stream through a custom `serde` visitor:
the 403 MB document is never materialised as a whole in memory. Only the
fields rias needs are retained. Fields such as CPE identifiers and maintainer
records are skipped by serde's `IgnoredAny`.

Index schema (sketch):

```sql
CREATE TABLE packages (
  rowid        INTEGER PRIMARY KEY,
  attr         TEXT NOT NULL UNIQUE,
  search_attr  TEXT NOT NULL,
  name         TEXT,
  pname        TEXT,
  version      TEXT,
  description  TEXT,
  homepage     TEXT,
  license      TEXT,
  main_program TEXT,
  outputs_to_install TEXT NOT NULL DEFAULT '["out"]',
  system       TEXT,
  available    INTEGER NOT NULL,
  broken       INTEGER NOT NULL,
  unfree       INTEGER NOT NULL,
  insecure     INTEGER NOT NULL,
  unsupported  INTEGER NOT NULL,
  position     TEXT
);
CREATE VIRTUAL TABLE packages_fts USING fts5(
  attr, search_attr, pname, name, description,
  content='packages', content_rowid='rowid',
  tokenize='unicode61 remove_diacritics 2'
);
```

Search ranking: exact attr or pname first, then prefix, then FTS5 bm25, then
alphabetical. Queries are escaped token-by-token; no raw FTS syntax from the
user. Default output hides broken/unfree/unsupported entries; `--all` shows
them.

One naming detail: `packages.json` uses denormalised attrs such as
`python313Packages.requests`, while users type `python3Packages.requests`.
The index stores a normalised `search_attr` (`python3Packages.requests`) so
FTS matches either spelling, and `info` rewrites the requested attr using the
index's current `python3` minor version. The install resolver will reuse the
same alias table in M2.

Implemented index build: brotli stream -> custom serde visitor -> one SQLite
transaction -> FTS rebuild. No full nixpkgs evaluation. A release build indexes
152k packages in about 48 seconds on the development machine; the index is
about 69 MB per channel.

## 6. Installing, environments and links

### 6.1 Install flow

1. Acquire the state lock.
2. Resolve each input against the primary index first, then the fallback index:
   - exact attr path
   - exact pname, if unique
   - otherwise a short candidate list or an interactive choice
   Record which channel each resolved package came from. A fallback result is
   labelled clearly in the plan.
3. Evaluate only the requested attrs, grouped by channel, in one Nix process
   per channel, into JSON:
   `name`, `pname`, `version`, `path` (outPath), `drv` (drvPath),
   `outputs`, `outputsToInstall`, `mainProgram`, meta flags.
   Use `builtins.tryEval` per attr so one bad package does not fail the batch.
4. Check meta: unfree/broken/unsupported/insecure require explicit flags.
5. Print the plan: packages, versions, store paths, link changes.
6. Realise the paths. Default `--max-jobs 0` so a cache miss fails clearly
   instead of starting a surprise source build. `--build` allows source builds
   through Nix and uses the evaluated `drvPath`.
7. Verify every expected output path exists.
8. Build a new environment generation in a temporary directory:
   - symlink `bin`, `sbin`, `lib`, `libexec`, `share`, `include`, `etc`
     entries from each package's `outputsToInstall`
   - resolve collisions by priority (lower value wins, stable by install
     order) and report them
   - write the generation manifest
9. Atomically swap `envs/<name>/current` to the new generation.
10. Reconcile external links (PATH/XDG) and Nix GC roots.
11. Commit state in one SQLite transaction. A crash leaves the old generation
    intact and the store paths unreferenced but safe.

### 6.2 Environment layout

```text
~/.local/share/rias/
  state.db
  lock
  channels/<channel>/
    index.db
    nixpkgs -> ../nixpkgs/<rev>
  nixpkgs/<rev>/
  envs/default/
    current -> generations/42
    generations/42/
      bin/...
      share/...
  gcroots/<env>/<gen>/<attr> -> /nix/store/...
```

External links point through `current`, so an upgrade only swaps one symlink:

```text
~/.local/bin/rg      -> ~/.local/share/rias/envs/default/current/bin/rg
~/.local/share/applications/foo.desktop -> .../current/share/applications/foo.desktop
~/.local/share/icons/hicolor/...        -> .../current/share/icons/hicolor/...
```

Link targets in the first version:

- every executable in `bin/` (and `sbin/` where relevant) into `~/.local/bin`
- `share/applications/*.desktop` into `~/.local/share/applications`
- `share/icons/hicolor/**` into `~/.local/share/icons/hicolor/**`
- `share/metainfo/*` into `~/.local/share/metainfo`
- `share/mime/packages/*` into `~/.local/share/mime/packages`
- `share/man/**` into `~/.local/share/man/**`
- bash/zsh/fish completions into the XDG data dirs
- fonts into `~/.local/share/fonts/rias` (M5)
- systemd user units only when systemd is present (M5)

Collision policy: never overwrite a file or symlink that rias does not own.
Warn, keep the package installed in the environment, and suggest `--force` or
running it from the environment path. This prevents rias from silently
replacing a distro binary or a user's script.

`--asdeps` marks a package as a dependency and skips external links, which is
useful for libraries and plugins. `--no-links` installs only into the
environment.

### 6.3 Remove

Remove from the environment, rebuild the generation without it, swap, delete
owned external links, drop the GC root, update state. The store path stays
until `rias clean`. Removing a package never removes anything else, because
Nix closures are shared automatically.

### 6.4 Upgrade and update

- `rias upgrade` uses the already-synced indexes. Installed packages are grouped
  by their recorded channel; each group gets one batched eval against that
  channel's pinned checkout. Changed paths are realised, then one new
  generation is created for the whole transaction.
- `rias update` = `sync` then `upgrade`.
- `rias install pkg` on an installed attr replaces the version in the same
  generation flow.
- A package installed from the fallback channel stays on the fallback channel
  until `--channel` or a future `--prefer-unstable` is used. If it later
  appears in the primary channel, `rias upgrade --prefer-unstable` can migrate
  it explicitly.
- Packages that disappeared or became unsupported are reported and left
  installed unless `--prune` is given.
- Version pins and per-package channel pins are a later feature; state already
  records the channel and revision per package.

### 6.5 Generations and rollback

Every successful install/remove/upgrade writes an immutable generation
snapshot (package -> store path -> version -> priority). Retention defaults to
10 generations; each retained generation owns GC-root symlinks, so rollback is
offline and does not re-evaluate nixpkgs.

`rias history`, `rias rollback [N]`. `rias clean` prunes old generations and
runs `nix-store --gc`; Nix's GC respects every root, including other profiles
and tools, so it is safe to run alongside a normal Nix installation.

### 6.6 Files, owns, orphans

- `rias files <pkg>` walks the installed outputs. `--download` realises a
  package first if it is not installed.
- `rias owns <path>` scans installed environments. A small file cache keyed by
  store path makes repeat queries fast. `nix-index` integration is optional in
  M5.
- `rias orphans` reports dead store paths (Nix GC's `--print-dead`) and old
  generation packages. `rias autoremove` prunes old generations and collects
  garbage. This is deliberately not the Arch "dependency nothing needs"
  model: Nix closures are not package-level dependency graphs, and pretending
  otherwise would be unsafe.

## 7. Command surface

Familiar rei surface, same lowercase shortcuts:

```text
rias search <term...>          search primary index, fall back if no hits
rias info <package>            package details (primary, then fallback)
rias list                      installed packages
rias install <pkg...>          resolve, fetch, link
rias install --download-only   only fetch into the store
rias prefetch <pkg...>         download closures without installing
rias remove <pkg...>           remove packages from the environment
rias sync                      download channels + rebuild indexes
rias update                    sync, then upgrade
rias upgrade [pkg...]          upgrade from the synced indexes
rias files <pkg>               files installed by a package
rias owns <path>               which package owns a path
rias orphans                   dead store paths / stale generations
rias autoremove                prune generations and collect garbage
rias clean                     collect garbage
rias doctor                    health checks
rias history                   environment generations
rias rollback [N]              switch to an older generation
rias setup                     bootstrap Nix, dirs, indexes, shell integration
rias run <pkg> [-- cmd...]     run a package without installing it
rias completions <shell>       bash/zsh/fish completions
```

Search and info use the primary channel first. If there are no results, they
retry the fallback and label the output with the channel. `--channel all` merges
both. `install` resolves primary first, then fallback, and records the chosen
channel in state.

Shortcuts:

```text
-i install    -r remove    -s sync      -u upgrade    -su update
-f search     -q info      -l list      -p files      -w owns
-o orphans    -or autoremove    -c clean    -d doctor
```

Global flags: `-y/--yes`, `-n/--no-color`, `-v/--version`, `--json`,
`--channel <primary|fallback|all|name>`, `--no-links`, `--dry-run`,
`--offline`.

Shortcuts are translated before clap parsing exactly as rei does, so `-su`
maps to `update` and every letter keeps one meaning.

JSON output is available for search, info, list, files, owns, orphans,
history, doctor and transaction plans. Errors go to stderr with stable exit
codes: 0 ok, 1 general, 2 usage, 3 not found, 4 network, 5 store permission,
6 conflict.

UI style is copied from rei: ASCII only, `==>` sections, `=>` progress bars,
`+---+` tables, `NO_COLOR` respected, no Unicode icons.

## 8. State database

```sql
CREATE TABLE envs (
  name TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  current_gen INTEGER
);
CREATE TABLE packages (
  env TEXT NOT NULL,
  attr TEXT NOT NULL,
  name TEXT,
  version TEXT,
  store_path TEXT NOT NULL,
  outputs_json TEXT NOT NULL,
  reason TEXT NOT NULL DEFAULT 'explicit',  -- explicit|dependency|pinned
  channel TEXT NOT NULL,
  channel_rev TEXT NOT NULL,
  priority INTEGER NOT NULL DEFAULT 5,
  installed_at INTEGER NOT NULL,
  PRIMARY KEY (env, attr)
);
CREATE TABLE generations (
  env TEXT NOT NULL,
  id INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  action TEXT NOT NULL,
  note TEXT,
  PRIMARY KEY (env, id)
);
CREATE TABLE generation_packages (
  env TEXT NOT NULL,
  gen INTEGER NOT NULL,
  attr TEXT NOT NULL,
  store_path TEXT NOT NULL,
  version TEXT,
  outputs_json TEXT NOT NULL,
  priority INTEGER NOT NULL DEFAULT 5,
  PRIMARY KEY (env, gen, attr)
);
CREATE TABLE links (
  path TEXT PRIMARY KEY,
  target TEXT NOT NULL,
  kind TEXT NOT NULL,
  env TEXT NOT NULL
);
CREATE TABLE files_cache (
  store_path TEXT NOT NULL,
  file_path TEXT NOT NULL,
  package_attr TEXT NOT NULL,
  PRIMARY KEY (store_path, file_path)
);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
```

The index lives in a separate database so a failed sync never corrupts state.
All state mutations are transactional; a generation is only visible after the
environment symlink has been swapped and the links reconciled.

## 9. Speed budget

Measured on the development machine (Artix, x86_64), release build unless
noted:

| Step | Measured | Notes |
|---|---:|---|
| `rias search` (warm index) | 9 ms | debug build, 69 MB index |
| `rias info` | 21 ms | debug build |
| `rias sync` (one channel index) | 47.7 s | 152,491 packages, release |
| `rias sync` (primary, first time) | 2m 36s | includes 40 MB checkout + 346 MB extraction + index |
| `rias sync` (both, unchanged) | 1.1 s | revision check only |
| `rias sync --offline` (indexes present) | 21 ms | no network |
| Index size | 69 MB | per channel |
| Full nixpkgs eval | never | |

Targets for the remaining milestones:

| Step | Target |
|---|---|
| `rias install` (index warm, cache warm) | eval ~2-5 s + link < 100 ms |
| `rias upgrade` (50 packages, cache warm) | batched eval ~5-15 s + linking |
| Native store download (M4) | parallel closure fetch, no Nix process startup |

The only unavoidable interactive latency is one Nix evaluator startup per
install/upgrade transaction. If that becomes a problem, a long-lived evaluator
or flake eval cache can be explored, but it is not on the critical path.

## 10. Security model

- Package installs are file extraction and symlinking, not post-install
  script execution. Nix packages are built ahead of time and signed by the
  binary cache.
- Nix verifies narinfo signatures (ed25519) and both the compressed file hash
  and the NAR hash before a path enters the store. rias relies on that in v1
  and reimplements it in the native client in M4.
- The store is populated as the invoking user in single-user mode. `rias`
  never runs package code as root.
- nixpkgs evaluation is trusted upstream code. Import-from-derivation is
  disabled by default, since it can execute builds during evaluation; users
  can opt in. Evaluation is done with an explicit config, empty `NIX_PATH` and
  a controlled `NIXPKGS_CONFIG`, so a user's nixpkgs config cannot change the
  meaning of the index.
- Channel artifacts are pinned by revision. `packages.json.br` has no
  published checksum, so it is protected by TLS; the checkout's
  `.git-revision` is verified against the channel revision.
- Source builds are off by default. If enabled, they run as the user and use
  Nix's sandbox when the store/daemon supports it; otherwise rias warns.
- No runtime isolation is claimed. A future `rias run --isolate` can use
  bubblewrap (already present on many systems, including this one).

## 11. Known limitations to document

- Linux only, x86_64/aarch64 first. macOS is out of scope.
- Packages that assume FHS paths (`/usr/bin`, `/bin/sh`), systemd, setuid,
  host polkit or host kernel modules may not work. Most CLI and GUI apps are
  fine because nixpkgs wrappers set their own environment.
- GUI integration is best-effort through XDG links; icon themes and
  fontconfig can need extra care.
- Single-user mode means one owner of `/nix`; shared machines should use a
  daemon/system store.
- Source builds can be large and slow; binary cache availability is the
  normal expectation for unstable packages on supported systems.
- SELinux/AppArmor may need local policy for `/nix`; doctor will warn.

## 12. Repository layout

```text
Cargo.toml
src/
  main.rs            clap CLI, shortcut translation, dispatch
  config.rs          rias.conf, paths, environment overrides
  ui.rs              ASCII output, colours, progress, tables
  paths.rs           XDG dirs, store paths, locks
  channel.rs         channel artifacts, download, verify, extract
  index.rs           streaming packages.json -> SQLite + FTS
  resolve.rs         attr/resolution/alias normalisation
  nix/
    mod.rs           backend trait
    cli.rs           nix-store/nix-instantiate subprocess wrapper
    eval.rs          targeted evaluation expression
    realise.rs       substitution, build fallback, gc, path-info
  state.rs           state DB, generations, migrations, transactions
  env.rs             environment generations, symlink farm, collisions
  links.rs           PATH/XDG link farm and ownership
  commands/          search, info, install, remove, sync, upgrade, ...
  store/             M4: native narinfo/NAR client, base32, signatures
tests/
  fixtures/          small packages.json samples, narinfo fixtures
packaging/
  rias.conf
  rias.1
  install.sh
  PKGBUILD
  flake.nix
```

Dependencies (proposed): clap + clap_complete, anyhow/thiserror, serde +
serde_json, rusqlite (bundled, FTS5), reqwest (rustls, blocking), brotli,
indicatif, comfy-table, rayon, sha2, ed25519-dalek (M4), xz2/zstd (M4),
fs2, dirs, toml, chrono.

## 13. Milestones

### M0 - Skeleton and CLI (done)

- Cargo project, edition 2024, release profile like rei.
- clap command tree, shortcuts, global flags, completions.
- config + XDG paths + UI module.
- `doctor` skeleton and `--json` plumbing.
- Acceptance met: `rias -h`, `rias -i`, `rias completions bash`,
  `rias doctor` run without a store.

### M1 - Channel sync and index (done)

- Download/verify/extract primary and fallback channel artifacts.
- Streaming brotli JSON -> SQLite FTS index, one index per channel.
- `sync`, `search`, `info`, fallback lookup, `--json`, stale/missing index
  handling, Python package-set aliases.
- Acceptance met: a fresh sync indexes 152,677 primary and 152,491 fallback
  attrs; search and info return in under 50 ms; `python3Packages.requests`
  resolves to `python314Packages.requests`; `hister` is found only through the
  stable fallback.

### M2 - Nix backend and install/remove (done)

- Nix detection/bootstrap (existing binary first, setup path second).
- Targeted eval expression with per-attr `tryEval`, meta checks, unfree
  handling; one eval batch per channel.
- Primary/fallback resolution and lazy fallback checkout download.
- Realise via `nix-store`, binary-only default, `--build` fallback.
- Environment generations, symlink farm, collision rules, PATH/XDG links.
- `install`, `install --download-only`, `remove`, `list`, `files`, `owns`.
- Acceptance met in an isolated bwrap store: bootstrap download + checksum,
  install/run/remove `hello`, fallback-only `hister` download, files/owns,
  state and GC roots. Host installation is the user's next `rias setup`.

### M3 - Upgrades, history, GC (done)

- Batched upgrade evaluation per channel, one generation per transaction.
- `update`, `upgrade`, `history`, `rollback`, `clean`, `orphans`,
  `autoremove`, `--prefer-unstable` migration, `run`.
- Retention policy via `[gc] keep_generations`; `doctor --fix` creates missing
  user-level directories (deeper repair remains M5).
- Acceptance met: stable ripgrep 15.2.0 upgraded to unstable 16.0.0, rolled
  back to 15.2.0, then pruned/GC'd while the current generation still ran.
  A fallback-channel package stays on fallback by default.

### M4 - Native store client (1-2 weeks)

- Nix base32, narinfo parsing, fingerprint verification, ed25519 trusted keys.
- Parallel closure resolution and NAR download with zstd/xz, resumable
  downloads, hash verification, NAR unpack.
- Register paths with Nix (`nix-store --load-db` or equivalent) so the store
  remains valid for Nix and GC; fall back to `nix-store` on any failure.
- Multi-progress UI and plan sizes before download.
- Acceptance: install a package with rias's client, then `nix-store --verify`
  is clean and `nix-store -q --references` matches the narinfo.

### M5 - Polish and packaging (1 week)

- XDG/desktop/icon/font/man/completion link coverage.
- Shell hook for distros without `~/.local/bin` in PATH.
- Man page, README, docs, examples.
- Static musl release binary, install script, AUR PKGBUILD, flake, CI matrix.

### M6 - Hardening (ongoing)

- Test on Artix/OpenRC, Debian/Ubuntu, Fedora/SELinux, Alpine/musl.
- Rootless mode evaluation, optional bwrap isolation for `rias run`.
- Fuzz the NAR parser and narinfo parser; signature test vectors.
- Benchmarks and a public "what is fast" table with honest numbers.

## 14. Testing

- Unit tests: index streaming parser, FTS ranking, resolver/aliases, Nix base32,
  narinfo parser/fingerprint/signature, NAR unpack, link collisions,
  generation snapshots, state migrations, shortcut translation.
- Integration tests with a fake `NixBackend` trait and temporary XDG dirs, so
  the full install/remove/upgrade/rollback flow runs without `/nix`.
- Real-Nix integration tests in a disposable container: bootstrap a
  single-user store as root, install `hello`, execute it, verify links,
  remove, verify cleanup.
- Golden tests for `--json` schemas and exit codes.
- CI: fmt, clippy, tests on Ubuntu; Arch/Artix container job; optional
  Fedora job for SELinux and glibc coverage.

## 15. Decisions (locked)

Confirmed on 2026-12-10:

1. **Store mode**: single-user `/nix` owned by the invoking user. One sudo at
   setup, no daemon, no systemd/OpenRC dependency.
2. **Channels**: `nixpkgs-unstable` is primary; if a package is not found there,
   fall back to stable `nixos-26.11`. Packages remember their origin channel.
3. **PATH exposure**: link farm into `~/.local/bin` and the XDG data dirs.
   Never overwrite entries rias does not own.
4. **V1 scope**: binary-only by default. A cache miss fails clearly;
   source builds require `--build`.
5. **License**: GPL-3.0-or-later.

Deferred decisions (not blocking M0):

- Named environments versus one default environment.
- `rias run --isolate` and bubblewrap policy.
- A native store client vs keeping the Nix subprocess forever.
- System-wide/multi-user mode and its packaging.
- `nix-index` integration for `owns`.

## 16. Risks

- **Nix bootstrap on non-systemd distros** is the main operational risk.
  Single-user mode avoids daemons and init scripts; the cost is one sudo at
  setup and one owner per store.
- **Static Nix bootstrap artifact**. The current setup pins a Hydra static
  build by URL and SHA-256. Hydra can garbage-collect old builds; add a
  fallback to the official Nix installer or mirror the binary before calling
  this production-ready.
- **nixpkgs metadata format drift**. `packages.json.br` is generated by
  nixpkgs; pin the parser and add a schema check plus a fixture test. If the
  format breaks, fall back to a targeted-eval index (slow) with a clear
  warning.
- **Runtime assumptions of nixpkgs packages**. Hermetic linking is not the
  same as FHS compatibility. Doctor and docs must set expectations; GUI
  integration may need follow-up work.
- **Native store client correctness**. Registering paths incorrectly can
  corrupt a shared Nix store. M4 must fail closed and keep the proven
  `nix-store` path as a fallback.
- **Dual-channel drift**. Unstable and stable have different package sets and
  cache coverage. State records the source channel per package, upgrades stay
  on that channel by default, and migration to primary is explicit
  (`--prefer-unstable`). Search labels fallback results instead of silently
  mixing them.
- **Full index size**. Two 152k-row indexes plus FTS measured about 69 MB each,
  which is comfortable. If it grows, prune descriptions or drop the FTS
  content table's duplicated columns.
- **Cache availability**. Unstable packages occasionally miss the binary
  cache. Default is a clear error; `--build` is an explicit choice rather
  than a surprise 40-minute compile.

## 17. References

- Nix binary cache / narinfo format:
  https://nix.dev/manual/nix/2.35/protocols/binary-cache/narinfo
- Nix release downloads: https://releases.nixos.org/nix/
- Nix static release artifacts (2.37+):
  https://github.com/NixOS/nix/pull/16948
- Channel packages.json generation (nixpkgs `packages-info.nix`):
  https://github.com/NixOS/nixpkgs/blob/master/pkgs/top-level/packages-info.nix
- nixos-search's packages.json consumer:
  https://github.com/NixOS/nixos-search
- nxv indexer notes on channel snapshots:
  https://utensils.io/nxv/advanced/indexer.html

## Appendix A - Probe notes (2026-12-10)

- Machine: Artix Linux, x86_64, no `/nix`, `bwrap` available.
- Nix used for probe: static `2.37.0pre20261210_8d53aae` from Hydra.
- Channel: `nixpkgs-unstable`, revision
  `9215894a320ddc5c43b6bae70a5aee66b7fe061a`.
- `packages.json.br`: 10,618,975 bytes compressed, 403 MB decompressed,
  152,677 attrs.
- `nixexprs.tar.xz`: 39 MB compressed, 346 MB extracted, `.version` 27.05.
- Full `nix-env -qa`: 652 s, 46 MB JSON, 1,150,000+ lines.
- Targeted eval: 20 packages in 4.2-4.8 s warm, 16.4 s cold.
- Nix JSON quirk: any attrset with an `outPath` attribute is serialised as the
  path string; the eval expression must use `path`/`drv` field names instead.
- Channel `packages.json` `outputs` values are `null`; out paths must come
  from targeted evaluation.

## Appendix B - M1 implementation notes (2026-12-10)

- Channels synced: `nixpkgs-unstable` at
  `9215894a320ddc5c43b6bae70a5aee66b7fe061a` (152,677 packages) and
  `nixos-26.11` at `4d32be5ef474bfdd57d7074c70e61e1f029b62af`
  (152,491 packages).
- Release sync, stable index only: 47.7 s.
- Release sync, primary including 40 MB tarball and 346 MB extraction: 2m 36s.
- Unchanged sync of both channels: 1.1 s. Offline sync: 21 ms.
- Index size: 69 MB per channel.
- `search` on the real index: 9 ms in a debug build. `info`: 21 ms.
- Fifteen unit tests pass, including a real FTS5 build/query test.
- Primary checkout symlink:
  `channels/nixpkgs-unstable/nixpkgs -> nixpkgs/921589...`.
- Stable-only fallback verified with `hister`; Python alias verified with
  `python3Packages.requests -> python314Packages.requests`.

## Appendix C - M2/M3 isolated integration results (2026-12-10)

The full path was tested without touching the host by running rias inside a
bubblewrap mount namespace with a temporary `/nix` bind mount and the static
Nix binary.

- `rias setup` downloaded the static Nix binary (38 MB), verified its SHA-256,
  initialized `/nix/store` and wrote a Nix config with the cache public key.
- `rias install hello`: resolved `hello-2.12.3`, evaluated only that attr,
  fetched 5 paths / 8.7 MiB from cache.nixos.org, built generation 1, linked
  `~/.local/bin/hello`, added GC roots. `hello` printed "Hello, world!".
- `rias install ripgrep --channel nixos-26.11`: used the stable fallback
  checkout, installed ripgrep 15.2.0.
- `rias upgrade --prefer-unstable`: migrated ripgrep to
  `nixpkgs-unstable` 16.0.0, generation 3.
- `rias rollback 2 --yes`: returned to ripgrep 15.2.0 and added GC roots for
  the rollback generation.
- `rias autoremove --yes` and `rias clean --all --yes`: pruned old generations
  and collected dead store paths while the current ripgrep stayed runnable.
- `rias run hello` and `rias run ripgrep -- --version` executed correctly.
- `rias files`, `owns`, `list`, `history`, `doctor` and JSON output worked.
- `rias sync --offline` skipped both channels in 21 ms.

This test caught and fixed a real GC-root bug: rollback/remove generations did
not create their own roots, so pruning older generations allowed GC to delete
the current packages. Every new generation now writes roots, and `clean` also
re-roots the current generation before pruning.

Known bootstrap risk: the static Nix binary is pinned to a Hydra build URL and
SHA-256. If Hydra garbage-collects that artifact, setup should fall back to the
official Nix installer. That fallback is still to be implemented.



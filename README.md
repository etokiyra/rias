# rias

[![ci](https://github.com/etokiyra/rias/actions/workflows/ci.yml/badge.svg)](https://github.com/etokiyra/rias/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/etokiyra/rias?include_prereleases&label=release)](https://github.com/etokiyra/rias/releases)
[![license](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

An imperative package manager for nixpkgs that works on any Linux distro.

```sh
curl -fsSL https://kiyra.dev/rias/install.sh | sh
rias setup
rias install hello
hello
```

`rias` gives you normal package-manager commands (`install`, `remove`,
`upgrade`, `search`) on top of Nix-built binaries. No flakes, no declarative
system configuration, no `nix profile` as the user model. Packages live in
`/nix/store` and are linked into your normal `PATH` and XDG directories, so
they run like ordinary distro packages.

**Status: M0-M3, experimental.** Channel sync and search, one-command Nix
bootstrap, install/remove, environments and generations, upgrades, rollback,
GC, `files`, `owns` and `run` are implemented and have been exercised in an
isolated store. It is not battle-tested yet; use a VM if you can.

## Why

Nixpkgs already contains a huge amount of prebuilt software and the binary cache
is excellent. Nix's own interface is not what everyone wants: flakes, channels,
profiles and declarative system configuration are a different mental model.

`rias` keeps the good part, the store and the cache, and adds:

- a local SQLite index built from the channel's `packages.json.br`, so search is
  instant and no full nixpkgs evaluation happens;
- imperative commands and rei-style shortcuts;
- `nixpkgs-unstable` primary, stable fallback, and per-package channel tracking;
- one environment generation per transaction, instant rollback, and GC roots
  for every generation;
- PATH and XDG integration that looks like a distro package, not a Nix profile.

It is not a runtime sandbox. Nix packages are hermetic in the filesystem sense:
they link against `/nix/store` instead of `/usr/lib`, but they are ordinary
processes and can read your home and use the network.

## Install

### One line

```sh
curl -fsSL https://kiyra.dev/rias/install.sh | sh
```

or the Kawori mirror:

```sh
curl -fsSL https://kaworilinux.org/rias/install.sh | sh
```

The installer downloads a checksum-verified release binary and puts `rias` in
`/usr/local/bin` when it is writable, otherwise in a user directory already on
your `PATH` (`~/.local/bin`). It never uses sudo and never edits your shell
profile. Override the location with `RIAS_INSTALL_DIR`.

Then bootstrap the store and indexes once:

```sh
rias setup
```

`rias setup` installs a verified static Nix binary if you do not already have
one, creates `/nix` with one sudo prompt, initializes a single-user store, writes
the cache key configuration, and indexes both channels. No daemon, no
systemd/OpenRC service, and no root after setup.

### From source

```sh
cargo build --release
./target/release/rias setup
```

`rias setup` also copies the running binary into `/usr/local/bin` or
`~/.local/bin` if it is not already on `PATH`.

### Supported platforms

Linux x86_64 is tested. aarch64 builds are planned. A static musl release is
published; a gnu fallback is provided for older release jobs.

## Commands

```text
rias setup [--no-index] [--no-self-install]
rias sync [--channel NAME] [--force] [--dry-run] [--offline]
rias search <term...> [--limit N] [--all] [--json]
rias info <package> [--json]
rias install <pkg...> [--download-only] [--reinstall] [--build] [--dry-run]
rias prefetch <pkg...>        download closures without installing
rias remove <pkg...> [--yes] [--dry-run]
rias list [--json]
rias upgrade [pkg...] [--prefer-unstable] [--prune] [--download-only]
rias update [--download-only]
rias files <package> [--json]
rias owns <path> [--json]
rias run <package> [-- args...]
rias history [--limit N] [--json]
rias rollback [GENERATION] [--yes]
rias orphans [--json]
rias autoremove [--yes] [--dry-run]
rias clean [--all] [--yes] [--dry-run]
rias doctor [--fix] [--json]
rias completions <shell>
```

Shortcuts:

```text
-i install    -r remove    -s sync      -u upgrade    -su update
-f search     -q info      -l list      -p files      -w owns
-o orphans    -or autoremove    -c clean    -d doctor
```

Global flags: `-y/--yes`, `-n/--no-color`, `-v/--version`, `--json`,
`--channel <primary|fallback|all|name>`, `--dry-run`, `--offline`.

## Channels

`nixpkgs-unstable` is primary; `nixos-26.11` is fallback. Search uses the
primary first and retries the fallback when there are no hits. Installs resolve
primary first, then fallback, and record the source channel. Upgrades keep each
package on its channel unless `--prefer-unstable` is given.
`python3Packages.*` is normalised to the current Python package set.

## How it works

- `rias sync` downloads the channel's `packages.json.br` (about 10 MB) and
  streams it into a local SQLite FTS5 index. It never evaluates all of nixpkgs.
- `rias install` resolves the attr locally, evaluates only that package with
  `nix-instantiate`, then realises the output paths from `cache.nixos.org`.
- Each transaction builds an immutable generation and atomically swaps one
  `current` symlink. PATH and XDG entries point through `current`.
- Every generation gets GC roots, including rollback and removal generations, so
  `rias clean` cannot remove the environment you are using.
- Source builds are off by default. A cache miss is a clear error; `--build`
  opts into compiling through Nix.
- `rias prefetch <pkg...>` downloads a package's full closure now without
  touching the environment or the current generation. It creates a GC root for
  the downloaded paths, so a later `rias install` is instant. `rias setup` does
  not prefetch arbitrary packages; add a prefetch step for the packages you know
  you will use.

Measured on the development machine (Artix, x86_64, release build):

| Step | Result |
|---|---:|
| Index one channel (152k packages) | 47.7 s |
| Index size | about 69 MB per channel |
| `rias search` (warm) | about 9 ms |
| First sync with primary checkout | about 2m 36s |
| Unchanged sync of both channels | about 1.1 s |

## Development

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets
cargo build --release
```

The design and milestones are in [PLAN.md](PLAN.md). The short version: M4 is a
native narinfo/NAR client for parallel downloads without a Nix process, and M5
is packaging and wider distro testing.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

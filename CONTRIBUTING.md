# Contributing to noname

Thanks for helping out. This page explains how changes get into noname and how releases are made.

## Maintainers

| Maintainer | Role |
|---|---|
| [@Silvertree2010](https://github.com/Silvertree2010) | Owner. Reviews, merges, publishes stable releases. |
| [@LudaLunizz](https://github.com/LudaLunizz) | Maintainer. Reviews, merges, publishes nightly releases. |

Maintainers have full merge rights: they may merge pull requests, including their own, without waiting for a review.

## Workflow

Every change goes through a pull request. Nobody pushes to `main` directly, maintainers included.

1. Fork the repository, or create a branch if you have write access.
2. Make your change in small, focused commits. Write commit messages in English, with a short imperative subject (`Fix scrolling in the diff view`).
3. Run the checks below locally.
4. Open a pull request against `main` and fill in the template.
5. Wait for CI and for a review. A contributor's pull request is merged once:
   - CI is green (`build (ubuntu-latest)` and `build (windows-latest)`),
   - at least one maintainer has approved it,
   - every review conversation is resolved.

New commits dismiss earlier approvals, so the final state of the pull request is what gets reviewed.

## Checks

CI runs all of these. Run them before you open a pull request:

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo deslopfy
```

[deslopfy](https://github.com/Miki000000/deslopfy) (`cargo install deslopfy`, needs rustc 1.98 or newer) catches swallowed errors, silent defaults and other slop that clippy lets through. The codebase sits at 0 violations and stays there. Fix each finding in the code: log or propagate the error, move blocking work off async runtimes. If a finding really does not apply, mark the line with `// lint-allow(<rule>): <the actual reason>`. Do not add wrappers or enums only to make the linter quiet.

## Protected areas

Some parts of the project are maintained by the release pipeline or by the owner only:

- **[homebrew-noname](https://github.com/noname-tools/homebrew-noname)** and **[scoop-noname](https://github.com/noname-tools/scoop-noname)**: the release workflow writes these repositories. Do not open pull requests against them. Direct pushes are blocked for everyone except the pipeline and the owner.
- **`packaging/homebrew/`**, **`packaging/scoop/`** and **`.github/`**: changes need the owner's review.

## Releases and versions

noname has two release channels. The version number tells you which one a release belongs to:

| Version | Channel | Example |
|---|---|---|
| `0.MINOR.0` | stable | `0.4.0`, `0.5.0` |
| `0.MINOR.PATCH` with `PATCH` greater than 0 | nightly | `0.3.21` |

Nightlies are built from `main` and lead up to the next stable release. When `0.4.0` comes out, the nightlies that follow it are `0.4.1`, `0.4.2` and so on, until `0.5.0`.

Where each channel is published:

| | stable | nightly |
|---|---|---|
| GitHub release | latest release | pre-release |
| `install.sh`, `install.ps1` | yes | no |
| Homebrew, Scoop | yes | no |
| crates.io | yes | no |
| Docker | `latest` and the version tag | `nightly` and the version tag |
| noname self-update | `stable` track | `nightly` track |

### Who can release

- **Stable** releases are published by [@Silvertree2010](https://github.com/Silvertree2010) only. Repository rules block anyone else from creating a `v*.*.0` tag, and the release workflow refuses to publish a stable release started by someone else.
- **Nightly** releases can be published by any maintainer.

### How to release

1. Open a pull request that bumps `version` in `Cargo.toml` and updates `Cargo.lock` (`cargo update -p noname`). Title it after the version, e.g. `v0.3.21`.
2. After it is merged, tag the merge commit with an annotated tag and push it:
   ```sh
   git tag -a v0.3.21 -m v0.3.21
   git push origin v0.3.21
   ```
3. The release workflow builds every target and publishes the release on its channel.

Tags are immutable: once pushed, they cannot be moved or deleted.

## Updates in noname

Users pick a track in `/noname` → **updates**:

- `stable`: only stable releases. This is the default.
- `nightly`: every release, stable and nightly.
- `off`: no automatic updates. **check for updates** still works by hand and follows the stable track.

Installs from Homebrew, Scoop, crates.io or a system package update through their package manager and only receive stable releases. Setting `NONAME_NO_UPDATE` turns automatic updates off.

## AI agents

Coding agents working on this repository follow [AGENTS.md](AGENTS.md).

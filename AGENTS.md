# AGENTS.md

Rules for AI coding agents (Claude Code, Codex, Cursor and others) working on noname. They apply in full to every change. [CONTRIBUTING.md](CONTRIBUTING.md) has the details for humans.

## Project

noname is a terminal UI for Claude Code, written in Rust (ratatui and crossterm). It also drives Codex, opencode and Antigravity as alternative engines. Single crate: sources in `src/`, integration tests in `tests/`, packaging templates in `packaging/`.

## Hard rules

1. **Never push to `main`.** Work on a branch and open a pull request. Branch protection rejects direct pushes anyway.
2. **Never merge or approve a pull request.** Only a maintainer (@Silvertree2010 or @LudaLunizz) does that, after a review.
3. **Never create tags or releases, and never bump the version**, unless a maintainer asks for it explicitly. Never create a stable tag (`vX.Y.0`). Stable releases belong to @Silvertree2010 alone.
4. **Never touch the package manager repositories** [homebrew-noname](https://github.com/noname-tools/homebrew-noname) and [scoop-noname](https://github.com/noname-tools/scoop-noname). The release workflow writes them.
5. **Leave `packaging/homebrew/`, `packaging/scoop/` and `.github/workflows/release.yml` alone** unless a maintainer asks for a change there.
6. **Never commit secrets**: tokens, keys, `.env` files, personal paths or personal data.

## Before you open a pull request

Run every check and fix what fails. A pull request with a red check is not ready.

```sh
cargo fmt --all
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo deslopfy
```

### deslopfy

[deslopfy](https://github.com/Miki000000/deslopfy) is required. Install it with `cargo install deslopfy` (needs rustc 1.98 or newer). The codebase is at **0 violations** and every pull request keeps it there.

- Fix findings in the code: log or propagate the error instead of dropping it, move blocking calls off async runtimes, do not hide failures behind defaults.
- If a finding truly does not apply, mark the line `// lint-allow(<rule>): <real reason>`. The reason must explain why the code is correct, not that the linter complained.
- Do not add wrapper types, enums or helper functions whose only purpose is silencing deslopfy or clippy.

## Code style

- Match the surrounding code: naming, module layout, error handling.
- Public items get a `///` doc comment that says what the item does. No comments that only restate the code, no commented-out code.
- Errors are handled or propagated, never ignored silently. `let _ =` needs a `lint-allow` with a reason.
- Add a test for every bug fix and every new behavior that can be tested without a live engine.
- Add no new dependency unless it is clearly needed, and say why in the pull request.
- Keep changes focused. No drive-by refactors, reformatting or renames outside the task.

## Commits and pull requests

- English everywhere: code, comments, commits, pull requests.
- Commit subject in the imperative, at most about 70 characters (`Fix scrolling in the diff view`). Use the body for the why.
- One topic per pull request. Fill in the template: what changed, why, and how it was tested.
- Do not mention the agent or add AI co-author trailers to commits.

## Releases (for context)

Versions `0.MINOR.0` are stable, `0.MINOR.PATCH` with `PATCH > 0` are nightly. Users choose `stable`, `nightly` or `off` under `/noname` → **updates**. The self-update code lives in `src/upd.rs`; stable detection is `upd::stable`. See [CONTRIBUTING.md](CONTRIBUTING.md#releases-and-versions).

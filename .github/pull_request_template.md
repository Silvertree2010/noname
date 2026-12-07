## What and why

<!-- What does this change, and why is it needed? Link the issue if there is one. -->

## How it was tested

<!-- Commands you ran, terminals and platforms you tried. -->

## Checklist

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --locked --all-targets --all-features -- -D warnings` and the same with `--no-default-features`
- [ ] `cargo test --locked`
- [ ] `cargo deslopfy` reports 0 violations
- [ ] No changes to `packaging/homebrew/`, `packaging/scoop/` or the release workflow, unless a maintainer asked for them

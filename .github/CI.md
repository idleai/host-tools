# CI and dependency inputs

Fresh PR, main, and manually started builds resolve the latest compatible
internal Cargo packages and complete native or consumer releases. The committed
`Cargo.lock` supplies the initial third-party selection. CI records the selected
lockfile, release tags, and checksums once, then restores that record before
computing Rust cache keys. All checks, packaging, and release verification reuse
the same recorded selection, even if another release appears while they run.

After an upstream release finishes publishing, start a new downstream build or
rerun the entire workflow to adopt it. Retrying only failed downstream jobs reuses
the original dependency artifact. Compatible releases need no dependency-update
commit; a new API outside the declared version range still needs a manifest
change.

The optional `dependency_mode=locked` input replays the committed `Cargo.lock`
and `.github/released-dependencies.lock.json`. Supplying a prepared dependency
artifact always restores that exact selection instead of resolving again.
Release retries retain their prepared selection, and release version commits
retain the tested inputs for explicit replay. Local build commands also resolve
once unless `IDLE_RELEASE_INPUTS` supplies an existing record.

The release watcher checks for new upstream versions every six hours. When
the selection changes, it starts a full CI run on main. A fresh PR resolves
dependencies immediately.

After preflight, native and WebAssembly jobs run in parallel in separate
checkouts. Both restore the same dependency record. Run `scripts/check.sh`
to exercise both targets locally. To reproduce one job, use `--native` or
`--wasm`. The standalone `scripts/lint.sh` still checks both targets.
Full-platform replays use the combined command for compatibility with older
tags that predate the target flags.

`CI required` waits for both jobs and every selected auxiliary check. Failed,
cancelled and unexpectedly skipped jobs block the merge. Same-repository
PRs and ordinary branch runs use `IDLE_LINUX_RUNNER`. Forks and verification
of a supplied release revision use `IDLE_HOSTED_LINUX_RUNNER`.

On self-hosted Linux the native job uses cargo-nextest to run the workspace
tests in parallel while Cargo runs doctests. To reproduce that selection
with Nextest installed, use `IDLE_RUST_TEST_RUNNER=nextest scripts/check.sh --native`.
Other runs use `cargo test`, including doctests. The Dev Tunnels SDK tests
and collector smoke test also run in the native job.

Release verification runs on the prepared version commit. After the checks
pass, the release workflow records `CI required` for that commit and promotes
it to main if the source revision is still current. The promotion triggers
CI again. A push from the release bot does not start another release.

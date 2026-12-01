# AGENTS.md

Rules for coding agents operating in `rustab`.

## Testing Policy
- **Ban agent-written inline unit tests**: do NOT add `#[cfg(test)] mod tests` blocks inside `crates/rustab-protocol/src/`, `crates/rustab-mediator/src/`, or `crates/rustab-cli/src/`.
- Put all Rust behavioral, concurrency, fault-injection, and protocol verification in **Deterministic Simulation Tests** (`crates/rustab-sim`).
- Put all browser-extension and wire-contract verification in **deterministic simulation and differential tests** (`extensions/shared/background_core.test.js` and the Rust<->Node differential suite in `crates/rustab-sim`).

## Code Hygiene
- **Zero code comments**: do not write `//`, `///`, `//!`, or `/* */` comments in Rust or JS source files. Sole exception: functional `clap` `///` doc-strings in `crates/rustab-cli/src/cli.rs` that power CLI `--help` output.
- **No cruft folders**: do not create standalone documentation folders or `.skills/` directories; keep user/packager instructions in `README.md` and agent rules here.

## Architecture & TigerStyle
- **Type-system state machines**: encode browser kinds, manifest families, framing modes, RPC calls/outcomes, and scoped vs legacy tab/window IDs in Rust enums and newtypes (`NonZeroU32`, etc.) so invalid states are unrepresentable at compile time.
- **No shared mutable state**: avoid `Arc<Mutex<_>>`, `RwLock`, and global mutable atomics (`static AtomicU64`). Use single-owner Tokio actors (`mpsc`/oneshot) and pure Sans-I/O cores decoupled from clocks, sockets, stdio, and the filesystem.
- **Parallelize independent async I/O**: fan out multi-browser RPCs and independent probes with `tokio::join!` or `tokio::task::JoinSet` rather than sequential `.await` loops.
- **TigerStyle invariants & bounds**: assert key invariants (`assert!`), enforce explicit message-size/queue/timeout caps, never pre-allocate untrusted frame lengths, and never silently swallow I/O or protocol errors.

## Verification & Release Contract
- Use the Nix toolchain for all checks: run `nix develop -c ./scripts/validate fast` during iteration and `nix develop -c ./scripts/validate full` before finishing.
- Treat browser extension manifests, native-host manifests, and signed artifacts as part of the product: never edit `extensions/shared/background_core.js` or `extensions/firefox/*` without refreshing `extensions/firefox-signed/rustab@rustab.dev.xpi` via `nix run .#refresh-firefox-xpi` (verified by `python3 scripts/check_versions.py`).
- Colocated `jj` on Git: prefer `jj` for local history/recovery if needed, keep Git/GitHub compatibility, and never commit `.jj/`, signing keys, credentials, or private browser data.

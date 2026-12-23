# Troubleshooting

This guide covers common runtime and build failures in `clever-hot-reload` and how to run the repository verification checks.

## Compile errors during hot reload

In both Air mode and Worker mode, a failed build does not terminate `clever-hot-reload`.

- **Air mode.** `clever-hot-reload` prints the compiler output (capped at 256 KiB per stream) to `stderr` with `keeping watcher alive` and waits for the next file edit. The previous child process is left untouched until a new build succeeds.
- **Worker mode.** If a Worker is already running when a watcher-triggered build fails, `clever-hot-reload` emits `BUILD_ERR <escaped-output>` on `stdout` and keeps the surviving Worker serving `call` and `status` requests. Because `SAVE_STATE` ran before compilation started, even a subsequent trap on the surviving Worker leaves the pre-build snapshot intact for recovery once you fix the compile error.
- **Initial build failure.** If the first build fails before any Worker starts, subsequent `call` or `save` commands return `NOT_RUNNING worker unavailable (last build failed)` until a fixed source file triggers a successful rebuild.

## Missing `libhr_worker.a` or `HR_WORKER_LIB` errors

If `clever-hot-reload --worker` exits with code `2` and prints `could not locate libhr_worker.a`, build the Rust workspace:

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
```

Check these causes if the error persists:

- **`HR_WORKER_LIB` points to a missing path.** During `--worker` auto-linking, if `HR_WORKER_LIB` is set and non-empty, `clever-hot-reload` validates that the path exists as a regular file and fails immediately with exit code `2` rather than falling back. `HR_WORKER_LIB` is ignored when `--build-cmd` is set or when `--link` already passes `libhr_worker.a` or `libhr_proc.a`. Fix the path or run `unset HR_WORKER_LIB`.
- **Relocated binary without a `hot_reload` path dependency.** If you copied `build/clever-hot-reload` outside the repository, either place `libhr_worker.a` next to the binary, pass `--link /path/to/libhr_worker.a`, or set `HR_WORKER_LIB=/path/to/libhr_worker.a`.
- **Custom `--build-cmd`.** Auto-linking and `HR_WORKER_LIB` lookup are skipped when `--build-cmd` is set; include `--caps=host --link <path/to/libhr_worker.a>` inside your custom command.

## Payload limit and `HELLO` negotiation errors

Default frame payloads are capped at `16777216` bytes (16 MiB), configurable with `--max-payload` in `64..=1073741824`.

- **`request payload too large` or `response payload too large`.** Increase `--max-payload` on the host. If your Worker passes an explicit `maximumPayload` cap to `runWorkerStdio` or `runWorkerStream`, raise that cap too because the Worker clamps `HELLO` negotiation to `min(workerCap, requested)`.
- **`legacy 4-byte worker does not support HELLO max-payload negotiation`.** You passed `--max-payload > 16777216` to a Worker compiled against an older 4-byte `HELLO` handler. Rebuild the Worker with the current `hot_reload` package or lower `--max-payload` to `16777216` or less.
- **`stdin line exceeded ... bytes, discarding oversized line`.** In `--worker` CLI mode, each `stdin` line is capped at `--max-payload + 6` bytes. Raise `--max-payload` or send smaller `call` payloads.
- **`worker rejected LOAD_STATE`.** Your new Worker binary rejected the serialized bytes saved by the previous generation (for example, after changing a state struct layout). Send `reset-state` followed by `reload` on `stdin`, or launch `clever-hot-reload --worker --on-load-error=fresh` when developing across schema changes.

## PTY, stdio, and pipe issues

- **Worker crashes immediately with `invalid worker response header`.** Check that your Worker never prints text to `stdout` (`io.out`). File descriptor 1 carries binary frames only; send all logs to `stderr` (`io.err`).
- **Interactive terminal app stops or hangs.** In Direct mode (`--no-hot-reload`), the child stays in the host's foreground process group. In Air mode, `clever-hot-reload` skips `setpgid(0, 0)` automatically whenever `isatty(0) != 0` so TTY reads do not trigger `SIGTTIN`. If your wrapper redirects `stdin` through a non-TTY pipe, pass `--no-hot-reload` or use a PTY (`script -qec ... /dev/null`).
- **Chatty Worker logs.** While idle, the host forwards Worker `stderr` live and discards its temporary drain buffer, so writing large output to `stderr` does not deadlock the 64 KiB OS pipe buffer. Each request allocates a fresh crash-tail buffer holding up to 64 KiB collected during that request for `CRASH` and `TIMEOUT` reports, so earlier idle logs are not included in later crash reports.
- **Watcher warning `scan failed or exceeded 16 MiB`.** A watched directory contains too many files for the 16 MiB scan buffer, or a directory became unreadable. Move large generated directories into an ignored name (`target`, `out`, `build`, `node_modules`, or a hidden directory starting with `.`).

## Verification commands

`scripts/verify.sh` runs the same checks locally as `.github/workflows/ci.yml`:

```bash
# List available verification steps
scripts/verify.sh --list

# Run all core steps: prereqs, fmt, check, clippy, native, tests, e2e
scripts/verify.sh

# Run specific steps with bounded parallelism
HOT_RELOAD_VERIFY_JOBS=2 scripts/verify.sh prereqs fmt check clippy native
```

### Verification steps and environment variables

| Step | What it checks |
| --- | --- |
| `prereqs` | Verifies `clever` (matching `clever-toolchain` `0.4.2`), `cargo`, `rustc`, `clippy`, `cc`, `python3`, and GNU `timeout` |
| `fmt` | Runs `clever fmt --check` on every tracked `.clvr` file |
| `check` | Runs `clever check` on every `.clvr` file under `src/` and `examples/` |
| `clippy` | Runs `cargo clippy --workspace --all-targets --manifest-path native/Cargo.toml -- -D warnings` |
| `native` | Runs `cargo test --workspace --manifest-path native/Cargo.toml` |
| `tests` | Runs targeted `clever test --law --json --all` for every `test "..."` block and `law` under `src/` |
| `e2e` | Runs `./tests/e2e.sh` covering Direct, PTY, Air, symlink watching, Worker state reload, `stderr` flood, trap tail, timeout, pipelined reloads, and `libhr_worker.a` auto-discovery |
| `prove` (opt-in) | Runs `clever prove src/protocol/protocol.clvr` (requires Lean 4 and `elan`) |

Key environment variables for `scripts/verify.sh`:

- `HOT_RELOAD_VERIFY_JOBS`: parallel workers for `check` and `tests` (`1..=64`, default `min(nproc, 4)`).
- `HOT_RELOAD_LAW_SAMPLES`: property-test sample count per `law` or parameterized `test` (`1..=100000`, default `50`).
- `HOT_RELOAD_TIMEOUT_<STEP>`: per-command timeout in seconds (`1..=86400`), for example `HOT_RELOAD_TIMEOUT_E2E=900`.
- `HOT_RELOAD_VERIFY_LOG_DIR`: directory to keep logs across runs (defaults to a temporary directory removed on success).
- `CLEVER`: explicit path to the `clever` binary.

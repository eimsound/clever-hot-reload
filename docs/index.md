# clever-hot-reload

`clever-hot-reload` is a hot reloader and stateful Worker host for [CleverLang](https://github.com/cleverlang), packaged under the Clever module name `hot_reload`. It watches Clever projects and their local `[deps]` paths, runs incremental native builds with `clever c --exe --split-units`, and restarts either stateless processes or stateful Workers that preserve live memory across rebuilds.

The core watcher, binary protocol, debouncer, signal loop, and Worker host live in Clever under `src/`. A small `#![no_std]` Rust POSIX bridge under `native/` supplies only the operating system calls that Clever's standard library does not expose, with zero external Rust crate dependencies and zero C source files.

## Architecture

`clever-hot-reload` runs in three execution modes. Direct mode compiles once and runs the target binary in the foreground. Air mode watches source files, rebuilds on change, stops the previous process, and starts the new binary. Worker mode adds a length-prefixed binary protocol over `stdin` and `stdout` pipes so a long-lived host saves state before stopping the old Worker and loads that state into the rebuilt Worker.

```mermaid
flowchart LR
  subgraph Watch["Watcher and builder (Clever)"]
    SCAN["Tree scan and clever.toml deps discovery"]
    DEB["Debouncer (default 150 ms)"]
    BLD["Incremental clever c --exe --split-units"]
  end

  subgraph Air["Air mode (default)"]
    AIR_RUN["Restart target binary with inherited stdio"]
    AIR_SIG["SIGTERM then SIGKILL after grace window"]
  end

  subgraph Worker["Worker mode (--worker or WorkerHost)"]
    HOST["Host CLI or embedded WorkerHost"]
    PROTO["5-byte binary frames on stdin and stdout pipes"]
    WPROC["Worker binary linked with libhr_worker.a"]
    STDERR["Live stderr forwarding and 64 KiB crash tail"]
  end

  SCAN --> DEB
  DEB --> BLD
  BLD --> AIR_RUN
  AIR_RUN --> AIR_SIG
  BLD --> HOST
  HOST --> PROTO
  PROTO --> WPROC
  WPROC --> STDERR
  STDERR --> HOST
```

- **Scoped native bridge capabilities.** The host binary links `native/target/release/libhr_proc.a` under `--caps=host`. It splits host OS calls across three capabilities: `HrHostProc` for child processes and pipes, `HrHostFs` for cross-directory filesystem metadata and tree scans, and `HrHostStdio` for unbuffered standard I/O. Worker binaries link only `native/target/release/libhr_worker.a`, which exports `hr_stdio_read` and `hr_stdio_write` through `HrWorkerStdio`. This native bridge exposes no host process or cross-directory filesystem symbols, while the Worker's `main` still receives Clever's standard `Io` capabilities.
- **Zero-dependency `#![no_std]` Rust bridge.** Release builds of `hr_proc` and `hr_worker` compile with `edition = "2024"`, `lto = "thin"`, `panic = "abort"`, and an empty `[dependencies]` table. Signal trapping (`Net.trapSignals` and `Net.stopped`), signal-aware waiting (`Net.wait`), graceful `SIGTERM` to `SIGKILL` shutdown, framing, manifest parsing, and debouncing stay in Clever.
- **Fault isolation in Worker mode.** The host keeps running when compilation fails, when a Worker triggers a runtime trap (`SIGILL` or `SIGTRAP` with `clv_install_trap_report()` output on `stderr`), or when a Worker hangs past `--timeout`.

## Platform and toolchain requirements

`clever-hot-reload` targets POSIX systems (Linux and macOS). Automated verification runs on Linux (`ubuntu-24.04`), and `scripts/install-clever.sh` provides checksum-pinned Clever archives for Linux `x86_64` and `arm64`.

| Requirement | Version or detail | Source of truth |
| --- | --- | --- |
| CleverLang (build and runtime) | `0.4.2` | `clever-toolchain` |
| Rust `cargo` and `rustc` (build) | `>= 1.95.0` (CI runs `1.99.1`) | `native/Cargo.toml`, `.github/workflows/ci.yml` |
| C compiler `cc` (build) | System C toolchain for `clever c --exe` | `scripts/verify.sh` |
| Required for `scripts/verify.sh prereqs` | `cargo clippy`, `python3`, and GNU `timeout`, alongside the build tools above | `scripts/verify.sh` |
| Optional verification tools | `script` (`bsdutils`) for the PTY test in `tests/e2e.sh`, Lean 4 (`elan`) for `prove` | `scripts/verify.sh`, `.github/workflows/ci.yml` |

On Linux, spawned child processes also configure `PR_SET_PDEATHSIG` with `SIGTERM` so children exit if the host terminates unexpectedly.

## Documentation map

| Guide | What it covers |
| --- | --- |
| [Quickstart](quickstart.md) | Install toolchains, build `libhr_proc.a`, `libhr_worker.a`, and `clever-hot-reload`, and run the included `hello_cli` and `stateful_worker` examples |
| [Modes and CLI](modes-and-cli.md) | Direct, Air, and Worker modes, all CLI options with defaults and ranges, exit codes, file watching and ignore rules, debouncing, and signals |
| [Worker protocol](worker-protocol.md) | Implement `WorkerHandler`, run `runWorkerStdio` or `runWorkerStream`, wire frame format, `HELLO` payload limit negotiation, `SAVE_STATE` and `LOAD_STATE` reloads, legacy 4-byte compatibility, linking `libhr_worker.a`, and embedding `WorkerHost` |
| [Troubleshooting](troubleshooting.md) | Diagnose compile errors, payload limit rejections, missing `libhr_worker.a`, PTY and stdio issues, and run the verification suite |

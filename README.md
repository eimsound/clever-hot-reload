# clever-hot-reload (`hot_reload`)

A general-purpose hot reloader and stateful Worker host for [CleverLang](https://github.com/cleverlang), written in Clever with a minimal zero-crate, `#![no_std]` Rust POSIX bridge (`native/src/`, zero C source files).

**Documentation:** [Online docs](https://eimsound.github.io/clever-hot-reload/) ([English](docs/index.md) | [简体中文](docs/zh/index.md)). Build the bilingual site locally with `bash scripts/build-docs.sh` (requires `uv`).

- **Capability-safe Clever core + minimal `#![no_std]` Rust OS bridge** — no C files anywhere in the repository; the release Rust bridges (`hr_proc` for hosts, `hr_worker` for Workers) are `#![no_std]` with zero external crates and ThinLTO (`lto = "thin"`, `panic = "abort"`, zero `libstd`/`gimli`/`libgcc_s.so.1` bloat), exposed in Clever through least-privilege capabilities (`cap class HrHostProc`, `cap class HrHostFs`, `cap class HrHostStdio` for hosts and `cap class HrWorkerStdio` with only `stdioRead`/`stdioWrite` for Workers, built with `--caps=host`), never disguised as `pure extern`. Signal handling (`Net.trapSignals`/`Net.stopped`), signal-aware sleep (`Net.wait`), timed wait, graceful `SIGTERM` → `SIGKILL` stop, tail buffering, framing, manifest parsing, source-filter rules, debouncing, and reload scheduling all live in Clever.
- **Framework-agnostic** — zero dependency on any specific application or UI toolkit; works with any Clever CLI, server, daemon, or external host.
- **Three execution modes**:
  1. **Direct mode (`--no-hot-reload` / `--hot-reload=false`)** — builds once and runs the target binary directly in the host's foreground process group (full TTY / interactive support).
  2. **`air` mode (default)** — watches the project and its transitive `[deps]` relative paths from `clever.toml`, triggers incremental `clever c <entry> --exe --split-units` builds (leveraging Clever's `out/` + `flow/` + `obj/` 3-tier cache), cleanly stops the old process, and restarts the new one.
  3. **Stateful Worker mode (`--worker` or embedded `WorkerHost`)** — preserves live application state across hot reloads via a length-prefixed binary frame protocol (`SAVE_STATE` → incremental recompile → kill old process to reclaim memory → spawn new Worker → `HELLO` + `LOAD_STATE`), forwarding Worker `stderr` live while isolating runtime traps (`clv_install_trap_report()`), crashes, timeouts, and compile errors without crashing the host.

---

## Architecture

```text
clever-hot-reload/
├── clever.toml                     # package `hot_reload`, bin `clever-hot-reload`
├── native/
│   ├── Cargo.toml                  # Zero-dependency `#![no_std]` Rust workspace (`hr_proc` + `hr_worker`, ThinLTO, panic = "abort")
│   ├── src/
│   │   ├── lib.rs                  # Minimal `#![no_std]` POSIX OS bridge: crate docs, modules, panic handler
│   │   ├── sys.rs                  # libc constants, structs, and extern bindings
│   │   ├── os.rs, fd.rs, buf.rs    # Clock/fd/path helpers, refcounted fds, malloc-backed buffer and (dev, ino) set
│   │   ├── proc/                   # Generational process table (`mod.rs`), `spawn.rs`, `control.rs` (poll/status/kill/free)
│   │   ├── pipe.rs                 # 2-fd poll, non-blocking pipe I/O, host stdio
│   │   ├── fs.rs                   # Cross-directory metadata/read/mkdir and relative tree scan
│   │   └── stdio.rs                # Shared `#![no_std]` unbuffered stdio primitives (`hr_stdio_read`, `hr_stdio_write`)
│   └── worker/
│       ├── Cargo.toml              # Minimal 2-function Worker staticlib (`hr_worker`)
│       └── src/lib.rs              # Exports only `hr_stdio_read` + `hr_stdio_write`
├── src/
│   ├── lib.clvr                    # Root re-exports (`import hot_reload.*`)
│   ├── main.clvr                   # CLI entrypoint (`clever-hot-reload`)
│   ├── proc/proc.clvr              # `cap class HrHostProc`, `HrHostFs`, `HrHostStdio` + pure-Clever sleep, timed wait, graceful stop, tail-buffered pipe I/O
│   ├── protocol/protocol.clvr      # Binary frame codec `[op: U8][len: U32 LE][payload]` + kernel proofs + tests
│   ├── worker/worker.clvr          # Worker runtime (`cap class HrWorkerStdio`, `WorkerHandler` trait, `ResponseOp`, `dispatchFrame`, `runWorkerStdio`, zero `self.proc`/`std.io` dep)
│   ├── worker_stream/worker_stream.clvr # Generic `std.io.{Read, Write}` stream transport (`runWorkerStream`) + `MemStream` tests
│   ├── watcher/watcher.clvr        # `clever.toml` `[deps]` discovery, SSOT filter rules, `WatchSession`, snapshot diff, debouncer
│   └── runner/
│       ├── build.clvr              # `BuildConfig`, `LaunchConfig`, and incremental builder
│       ├── direct.clvr, air.clvr   # Direct and `air` runners
│       ├── worker_host.clvr        # Reusable `WorkerHost` lifecycle (`HostPhase`, `SavedSnapshot`, `ReloadReport`, `status()`)
│       ├── worker_cli.clvr         # `--worker` CLI loop (drives compilation & logging externally)
│       ├── stdin_lines.clvr        # Bounded stdin line framing
│       └── log.clvr                # Host logging + stdout line escaping
├── examples/
│   ├── hello_cli/                  # Pure-Clever CLI/daemon example for direct & `air` modes
│   └── stateful_worker/            # Stateful Worker example preserving counter + label across reloads
└── tests/
    └── e2e.sh                      # End-to-end verification suite
```

### Responsibility Split (Clever vs. Rust Bridge)

Everything Clever's standard capabilities can express stays in Clever:
- **Clever (`src/`)**: binary protocol framing & proofs, Worker dispatch loop, `clever.toml` `[deps]` discovery, relative-path filtering, snapshot diffing, debouncer state machine, `SIGINT`/`SIGTERM` trapping (`Net.trapSignals`/`Net.stopped`), signal-aware sleeping (`Net.wait`), timed child waiting (`procWaitTimeout`), graceful `SIGTERM` → `SIGKILL` shutdown (`procStop`), live stderr forwarding & 64 KiB tail window (`appendTail`), total-deadline frame I/O, incremental compiler orchestration, and `WorkerHost` lifecycle/crash isolation.
- **Rust staticlib (`native/src/`)**: only the thin FFI primitives missing from Clever's prelude (exposed via `cap class HrHostProc`, `cap class HrHostFs`, `cap class HrHostStdio`, and the decoupled 2-symbol `cap class HrWorkerStdio` in `hot_reload.worker`) — `Command::spawn` with safe `process_group(0)` (skipped on inherited TTYs to avoid `SIGTTIN`), preserved child spawn `errno`, and Linux `PR_SET_PDEATHSIG`, generational handle table preventing ABA reuse, `Arc<OwnedFd>`-guarded 2-fd `poll` & non-blocking binary pipe/unbuffered stdio I/O, and parameterized cross-directory relative-path `fs` metadata/read/self-exe/scan (since Clever's `Fs` sandboxes away `..`).

---

## Building the CLI

```sh
# 1. Build the minimal `#![no_std]` Rust bridges (zero external crates, ThinLTO)
cargo build --release --workspace --manifest-path native/Cargo.toml

# 2. Build the Clever release executable linking `libhr_proc.a` (`--caps=host` binds `HrHostProc`, `HrHostFs`, `HrHostStdio`)
mkdir -p build
clever c src/main.clvr --exe --split-units --release --caps=host --link native/target/release/libhr_proc.a -o build/clever-hot-reload
```

---

## CLI Usage

```sh
clever-hot-reload [options] [entry.clvr | project-dir] [-- <app-args...>]
```

### Common Options

All value-taking long options support both `--option <value>` and `--option=<value>` uniformly (including `--caps host` / `--caps=host`, `--on-load-error fail|fresh` / `--on-load-error=fail|fresh`, and `--hot-reload[=true|false]`). Boolean-only flags (such as `--worker`, `--no-hot-reload`, `--dev`) reject `=...`, and invalid, empty, or out-of-range CLI values exit cleanly with code `2`.

| Option | Description |
|---|---|
| `--worker` | Run in stateful Worker host mode (`SAVE_STATE` / `LOAD_STATE`, auto-enables `--caps=host` and auto-links `libhr_worker.a`) |
| `--no-hot-reload` / `--hot-reload[=true\|false]` | Enable or disable hot reload (default: `true`; `false` builds once and runs directly in foreground without watching) |
| `-w, --watch <path>` | Add extra file/directory to watch (repeatable; `clever.toml` `[deps]` relative paths are discovered automatically) |
| `--link <file>` | Forward staticlib/object files to `clever c --link` (repeatable; in `--worker` mode without `--build-cmd`, `libhr_worker.a` is auto-discovered unless already provided via `--link` or overridden with `HR_WORKER_LIB`) |
| `--caps <host>` / `--caps=host` | Forward `--caps=host` to `clever c` (auto-enabled in `--worker` mode) |
| `--on-load-error <fail\|fresh>` / `--on-load-error=fail\|fresh` | Behavior when a reloaded Worker rejects `LOAD_STATE` (default: `fail`) |
| `--max-payload <bytes>` | Maximum protocol frame payload size in bytes, negotiated with the Worker during `HELLO` (default: `16777216`, range: `64..=1073741824`) |
| `--debounce <ms>` | Debounce window after file changes in ms (default: `150`, range: `0..=3600000`) |
| `--poll <ms>` | Watch polling interval in ms (default: `50`, range: `10..=3600000`) |
| `--timeout <ms>` | Worker RPC total frame timeout in ms (default: `5000`, range: `100..=86400000`) |
| `--grace <ms>` | Graceful `SIGTERM` wait before `SIGKILL` in ms (default: `1500`, range: `0..=3600000`) |
| `-o, --out <path>` | Output executable path (default: `<project>/.hot-reload/app`; resolved to absolute path) |
| `--build-cmd <cmd>` | Custom shell build command overriding `clever c ...` |
| `--clever <path>` | Path to `clever` binary (default: `$CLEVER` or `clever`) |
| `--dev` / `--release` / `--asan` / `-g` | Forward profile or debug flags to `clever c` |
| `--no-split-units` | Disable `--split-units` |
| `-- <app-args...>` | Forward remaining arguments to the spawned target executable |

### Examples

```sh
# 1. Watch & auto-reload a CLI / daemon (`air` mode)
./build/clever-hot-reload examples/hello_cli -- --loop

# 2. Direct single build & run (disable hot reload)
./build/clever-hot-reload --no-hot-reload examples/hello_cli -- hello

# 3. Run the stateful Worker example interactively (`libhr_worker.a` is auto-discovered & linked)
./build/clever-hot-reload --worker examples/stateful_worker
# (Override the worker staticlib location with `HR_WORKER_LIB=/path/to/libhr_worker.a` or `--link <path>`)
# Interactive stdin commands (stdout emits strictly one escaped record per line):
#   call inc
#   call label my-session
#   call get
#   status
#   reload
#   reset-state     # drop saved state so next reload starts fresh
#   call trap       # triggers a Worker trap; host stays alive and prints trap diagnostics
#   quit
```

### Worker CLI Stdout Line Protocol (`--worker`)

In `--worker` mode, `clever-hot-reload` reads newline-delimited commands from `stdin` (`call [payload]`, `status`, `save`, `reload`, `reset-state`, `quit` / `exit`; any trailing unterminated command at `stdin` EOF is also flushed and executed, while lines exceeding `--max-payload` + framing overhead are discarded with a warning on `stderr`). Host diagnostics and live Worker `stderr` are written to `stderr`, and `stdout` emits strictly single-line escaped records where `\`, `\n`, and `\r` are escaped as `\\`, `\n`, and `\r`:

| Record | When Emitted |
|---|---|
| `READY gen=<n>` | Initial Worker compiled, spawned, and completed the `HELLO` handshake |
| `OK <payload>` | Successful `call` reply from the Worker (UTF-8 lossy, escaped) |
| `ERR <message>` | Application error (`FrameOp.Err`) returned by the Worker for `call` or `save` |
| `CRASH <exit-status> \| <stderr-tail>` | Worker crashed or trapped during `call` or `save` (includes trailing 64 KiB `stderr` tail, escaped) |
| `TIMEOUT <stderr-tail>` | Worker timed out during `call` or `save` and was terminated |
| `NOT_RUNNING <reason>` | `call` or `save` attempted while no Worker process is running (reports crash/timeout stop reason or build failure) |
| `STATUS gen=<n> state=<running\|stopped> pid=<pid> saved_bytes=<n> saved_gen=<n>` | Reply to `status` |
| `SAVED bytes=<n> gen=<n>` | Reply to `save` after a successful `SAVE_STATE` snapshot |
| `STATE_RESET` | Reply to `reset-state` after dropping any cached saved state |
| `RELOADED gen=<n> state_bytes=<n>` | Worker hot-reloaded successfully (from either a manual `reload` command or a file-watcher change) |
| `RELOAD_ERR <error>` | Synchronous failure reply to a manual `reload` command on `stdin` |
| `BUILD_ERR <error>` | Startup build/start failure or file-watcher triggered build/reload failure (host stays alive and keeps watching) |
| `BYE` | Reply to `quit` / `exit` prior to graceful Worker shutdown |

> **`RELOAD_ERR` vs. `BUILD_ERR`**: `RELOAD_ERR` is strictly the synchronous response to an explicit `reload` command sent on `stdin`, whereas `BUILD_ERR` is emitted asynchronously when the initial startup build/spawn fails or when a file-watcher triggered reload fails.

---

## Binary Frame Protocol (`hot_reload.protocol`)

Every message between Host and Worker is a length-prefixed little-endian binary frame:

```text
+--------+--------------------+------------------------+
| op: U8 | payload_len: U32LE | payload: payload_len B |
+--------+--------------------+------------------------+
```

| Opcode | Value | Direction | Meaning |
|---|---|---|---|
| `FrameOp.Hello` | `1` | Host → Worker | Handshake (`[protocol_version: U32 LE]` or 8-byte `[protocol_version: U32 LE][max_payload: U32 LE]`; backward-compatible with legacy 4-byte peers) |
| `FrameOp.Call` | `2` | Host → Worker | Invoke application handler with opaque payload bytes |
| `FrameOp.SaveState` | `3` | Host → Worker | Serialize live Worker state prior to hot reload |
| `FrameOp.LoadState` | `4` | Host → Worker | Restore saved state bytes into newly spawned Worker |
| `FrameOp.Shutdown` | `5` | Host → Worker | Request clean exit |
| `FrameOp.Ok` | `128` | Worker → Host | Success response with payload bytes |
| `FrameOp.Err` | `129` | Worker → Host | Application error response with UTF-8 message bytes |

> **Important for Worker apps**: `stdout` (fd 1) is reserved exclusively for binary protocol frames. Write application logs to `stderr` (`io.err`); the host forwards Worker `stderr` live and preserves the trailing 64 KiB for crash/trap reports.
>
> **Automatic `libhr_worker.a` discovery (`--worker`)**: When `--worker` is used without `--build-cmd` and no `--link` entry already supplies `libhr_worker.a` or `libhr_proc.a`, `clever-hot-reload` automatically searches (in order): (1) `$HR_WORKER_LIB` (validated if set and non-empty), (2) `<exe_dir>/libhr_worker.a`, `<exe_dir>/../native/target/release/libhr_worker.a`, and `<exe_dir>/../native/target/debug/libhr_worker.a`, and (3) `<dep_dir>/native/target/{release,debug}/libhr_worker.a` for any `hot_reload` / `clever_hot_reload` `path` dependency in the project's `clever.toml`.
>
> **Handshake `maxPayload` negotiation**: `WorkerHost` sends an 8-byte `HELLO` payload `[version: U32 LE][max_payload: U32 LE]`. `runWorkerStdio` / `runWorkerStream` automatically negotiate the session frame limit (adopting the host's requested limit in default mode, or clamping to `min(workerCap, requested)` when an explicit cap was supplied) and echo it in the 8-byte `HELLO` `Ok` response with zero changes required to existing `WorkerHandler.onHello` implementations. Legacy 4-byte Workers remain supported whenever `--max-payload <= 16777216`; note that when `--max-payload < 16777216`, a legacy 4-byte Worker is unaware of the lower limit, so the Host enforces it unilaterally and treats any Worker reply exceeding `--max-payload` as a protocol error / crash.

---

## Integrating `hot_reload` into Your Project

### 1. Building a Hot-Reloadable Stateful Worker

Add `hot_reload` to your project's `clever.toml`:

```toml
[package]
name = "my_worker"

[deps]
hot_reload = { path = "../clever-hot-reload" }
```

Implement `WorkerHandler` on your state record, accept `stdio: &mut HrWorkerStdio` in `main`, and handle `WorkerExit`:

```clever
package my_worker

import hot_reload.protocol.*
import hot_reload.worker.HrWorkerStdio
import hot_reload.worker.*

data AppState(val counter: U64)

impl WorkerHandler for AppState {
  fun onHello(&mut this, payload: &Bytes, out: &mut Buf<U8>): ResponseOp {
    out.append(encodeHelloPayload(PROTOCOL_VERSION))
    ResponseOp.Ok
  }

  fun onCall(&mut this, payload: &Bytes, out: &mut Buf<U8>): ResponseOp {
    this = this.copy(counter = this.counter +% 1u64)
    out.pushLe64(this.counter)
    ResponseOp.Ok
  }

  fun onSaveState(&mut this, out: &mut Buf<U8>): ResponseOp {
    out.pushLe64(this.counter)
    ResponseOp.Ok
  }

  fun onLoadState(&mut this, state: &Bytes, out: &mut Buf<U8>): ResponseOp {
    if (state.len != 8u64) {
      out.append(b"invalid state")
      return ResponseOp.Err
    }
    this = AppState(state.loadLe64(0u64))
    ResponseOp.Ok
  }
}

partial fun main(io: Io, stdio: &mut HrWorkerStdio): U8 {
  val (_, err0, _, _, _, _, _, _) = io
  var err = err0
  var state = AppState(0u64)
  when (runWorkerStdio(state, stdio)) {
    WorkerExit.Shutdown -> 0u8
    WorkerExit.Eof -> 0u8
    else -> {
      err.println(b"worker exited with protocol/io error")
      1u8
    }
  }
}
```

### 2. Embedding `WorkerHost` in an External Long-Lived Host (GUI / Server / Cuju)

Any Clever host (or foreign host speaking the 5-byte frame protocol over child `stdin`/`stdout` pipes) can supervise a hot-reloadable Clever Worker directly without spawning the CLI wrapper:

- **From a Clever host**: import `hot_reload.runner.*` and `hot_reload.watcher.*`, build with `--caps=host --link native/target/release/libhr_proc.a`, instantiate `var host = workerHost()` and `var watcher = watchSession(hostFs, projectDir, extraWatch, debounceMs)`, compile via `compileTarget(hostProc, hostFs, ...)` (or your own builder), spawn/reload via `host.spawnAndHydrate(hostProc, hostStdio, launchCfg, clock, net, poller)` / `host.reloadBinary(hostProc, hostStdio, launchCfg, clock, net, poller)`, snapshot via `host.saveStateNow(hostProc, hostStdio, ...)`, inspect `host.status(hostProc)`, forward requests via `host.call(hostProc, hostStdio, payload, clock, net, poller)`, and call `host.drainStderr(hostProc, hostStdio)` while idle.
- **From a non-Clever host** (e.g., an external GUI shell): spawn the Clever Worker executable with redirected `stdin`/`stdout`/`stderr` pipes, speak the 5-byte `[op: U8][len: U32 LE][payload]` protocol directly, and run `clever c <worker_entry> --exe --split-units --caps=host --link <path/to/libhr_worker.a> -o <bin>` on source changes. If the Worker traps, read the exit status (`SIGILL`/`SIGTRAP`) and capture `stderr` (which includes Clever's `clv_install_trap_report()` diagnostic) while keeping the host alive.

---

## Verification & Tests

```sh
# 1. Build & unit-test Rust bridges
cargo test --workspace --manifest-path native/Cargo.toml
cargo build --release --workspace --manifest-path native/Cargo.toml

# 2. Type, ownership, capability, and formatting checks
clever fmt --check src/proc/proc.clvr src/protocol/protocol.clvr src/worker/worker.clvr \
  src/worker_stream/worker_stream.clvr src/watcher/watcher.clvr src/runner/*.clvr \
  src/lib.clvr src/main.clvr examples/hello_cli/src/main.clvr examples/stateful_worker/src/main.clvr
clever check src/main.clvr
clever check examples/hello_cli/src/main.clvr
clever check examples/stateful_worker/src/main.clvr

# 3. Protocol proofs (machine-checks `u32LeRoundTrip`, `validOpDiscriminant`,
#    `frameOpDiscriminantRoundTrip`, `requestResponsePartition`, `headerRoundTrip`,
#    `helloVersionRoundTrip`, and `helloMaxPayloadRoundTrip`)
clever prove src/protocol/protocol.clvr

# 4. Unit tests (pass `--n 10` or `--law <name>` for fast iteration; default `--n 1000`
#    can take >2 minutes on modules with heavy derived `String`/`Bytes` property laws)
clever test src/protocol/protocol.clvr
clever test src/worker/worker.clvr
clever test src/worker_stream/worker_stream.clvr
clever test src/proc/proc.clvr --n 10
clever test src/watcher/watcher.clvr --n 10
for f in log stdin_lines worker_host; do clever test src/runner/$f.clvr --n 10; done
clever test src/main.clvr --n 10

# 5. End-to-end integration tests (direct mode, `--option=value` + range validation, PTY
#    interactive test, air mode under hidden ancestors + relative target + external/nested
#    deps + symlinked source watching, stateful worker + >128 KiB stderr flood + multi-line
#    escaping + trap tail + timeout + reset-state + stdin EOF flush + crash-vs-build-error)
./tests/e2e.sh
```

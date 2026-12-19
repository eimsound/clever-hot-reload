# Modes and CLI

`clever-hot-reload` accepts options, an optional entry file or project directory, and optional application arguments after `--`:

```bash
clever-hot-reload [options] [entry.clvr | project-dir] [-- <app-args...>]
```

When you omit the target path, `clever-hot-reload` defaults to `.`. If the target is a directory, it resolves `src/main.clvr` first, then `main.clvr`. If the target is a file path, it canonicalizes the path and walks up to 64 parent directories looking for `clever.toml` to determine the project directory.

## Execution modes

`clever-hot-reload` provides three modes.

### Direct mode

Enable Direct mode with `--no-hot-reload` or `--hot-reload=false`. `clever-hot-reload` compiles the target once and runs the output binary directly in the host's foreground process group (`HR_SPAWN_INHERIT`). Interactive terminal reads work without `SIGTTIN` stops, and no file watcher starts. Direct mode exits with the child's exit code (or `128 + signal` when terminated by a signal), the build exit code on compile failure, or `127` if spawning fails.

### Air mode

Air mode is the default when neither `--no-hot-reload` nor `--worker` is set. `clever-hot-reload` performs an initial build, starts the target binary, and polls watched roots for changes. When a change settles past the debounce window, it refreshes `[deps]` roots, compiles the new binary, stops the previous child process, and starts the replacement.

If the initial build or a subsequent rebuild fails, Air mode logs the compiler output to `stderr` and keeps watching. When you fix the error, the next file change triggers a clean rebuild and restart.

### Worker mode

Enable Worker mode with `--worker`. Worker mode supervises a stateful Clever Worker over `stdin` and `stdout` binary pipes while exposing a newline-delimited command protocol on the host's own `stdin` and `stdout`.

`--worker` automatically enables `--caps=host` and searches for `libhr_worker.a` when `--build-cmd` is not set. `--worker` cannot be combined with `--no-hot-reload` or `--hot-reload=false`; combining them exits with code `2`.

During a watcher-triggered rebuild, `clever-hot-reload` captures `SAVE_STATE` before launching the compiler and runs the build non-blockingly so the surviving Worker continues serving `call` and `status` commands. If a `call` mutates the surviving Worker during the build (and `reset-state` was not called), the host takes a fresh `SAVE_STATE` snapshot right before swapping to the new binary. File edits arriving during a build coalesce into a single follow-up rebuild once the active build completes.

An explicit `reload` command on `stdin` pauses dispatch of subsequent buffered `stdin` lines until that reload emits `RELOADED` or `RELOAD_ERR`, preserving exact request and response order for pipelined input such as `call inc\nreload\ncall get\nquit\n`.

## CLI options

Every long option that takes a value accepts both `--option <value>` and `--option=<value>`, except `--hot-reload`, which only accepts the bare flag or an inline value (`--hot-reload`, `--hot-reload=true`, or `--hot-reload=false`). Space-separated `--hot-reload false` is not parsed as a boolean value pair; `--hot-reload` enables hot reload and `false` becomes the positional target path. Boolean flags (`--help`, `--version`, `--worker`, `--no-hot-reload`, `--no-split-units`, `--dev`, `--release`, `--asan`) reject `=...`. Invalid, empty, unknown, or out-of-range arguments exit with code `2`.

| Option | Default | Valid range or values | Description |
| --- | --- | --- | --- |
| `--worker` | off | boolean flag | Run in stateful Worker host mode; enables `--caps=host` and auto-links `libhr_worker.a` |
| `--no-hot-reload` | off | boolean flag | Build once and run directly in foreground without watching |
| `--hot-reload`, `--hot-reload=true`, `--hot-reload=false` | `true` | bare flag (`true`) or inline `=true` / `=false` | Enable or disable hot reload (only the inline `=false` form disables hot reload; `--hot-reload false` is not accepted) |
| `-w, --watch <path>` | none | non-empty path (repeatable) | Add an extra file or directory to watch |
| `--link <file>` | none | non-empty path (repeatable) | Forward a static library or object file to `clever c --link` |
| `--caps <host>` | off (on in `--worker`) | `host` | Forward `--caps=host` to `clever c` |
| `--on-load-error <policy>` | `fail` | `fail`, `fresh` | Behavior when a reloaded Worker returns `FrameOp.Err` for `LOAD_STATE` |
| `--max-payload <bytes>` | `16777216` (16 MiB) | `64..=1073741824` (64 B to 1 GiB) | Maximum protocol frame payload size negotiated during `HELLO` |
| `--debounce <ms>` | `150` | `0..=3600000` | Debounce window in milliseconds after file changes |
| `--poll <ms>` | `50` | `10..=3600000` | Watch polling interval in milliseconds |
| `--timeout <ms>` | `5000` | `100..=86400000` | Total frame timeout in milliseconds for Worker RPC calls |
| `--grace <ms>` | `1500` | `0..=3600000` | Wait time in milliseconds after `SIGTERM` before sending `SIGKILL` |
| `-o, --out <path>` | `<project>/.hot-reload/app` | non-empty path | Output executable path, resolved to an absolute canonical path |
| `--build-cmd <cmd>` | none | non-empty shell command | Run `/bin/sh -c <cmd>` in the project directory instead of `clever c ...` |
| `--clever <path>` | `$CLEVER` or `clever` | non-empty path | Path to the `clever` compiler binary |
| `--dev`, `--release`, `--asan` | none | boolean flags | Build profile forwarded to `clever c` (last flag wins if repeated) |
| `-g` | off | boolean flag | Forward debug build flag `-g` to `clever c` |
| `--no-split-units` | off (`--split-units` on) | boolean flag | Disable `--split-units` incremental C units |
| `--version` | none | boolean flag | Print `clever-hot-reload 0.1.0` to `stdout` and exit `0` |
| `-h, --help` | none | boolean flag | Print usage summary to `stderr` and exit `0` |
| `-- <app-args...>` | none | arbitrary strings | Forward all following arguments verbatim to the target executable |

### Environment variables

| Variable | Effect |
| --- | --- |
| `CLEVER` | Default `clever` binary path when `--clever` is not passed |
| `HR_WORKER_LIB` | Explicit path to `libhr_worker.a` when `--worker` auto-links the Worker bridge; if set and non-empty during auto-linking, it must exist as a regular file or `clever-hot-reload` exits with code `2`. Ignored when `--build-cmd` is set or when `--link` already passes `libhr_worker.a` or `libhr_proc.a`. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Normal exit (`--help`, `--version`, clean Air or Worker shutdown on `SIGINT`/`SIGTERM` or `quit`, or Direct mode child exit `0`) |
| `2` | Invalid CLI option or value, conflicting `--worker` and `--no-hot-reload`, missing `libhr_worker.a` in `--worker` mode, or an invalid `HR_WORKER_LIB` during `--worker` auto-linking |
| `127` | Direct mode failed to spawn the build command or compiled binary |
| Child or build exit code | Direct mode propagates the compiler exit code (or `1` if zero on failure) or the target binary's exit code (`128 + signal` when killed by a signal) |

## File watching and ignore rules

`clever-hot-reload` discovers watch roots automatically from the project directory, any `-w` / `--watch` paths, and transitive local `path = "..."` entries under `[deps]`, `[deps.<name>]`, `[override]`, and `[override.<name>]` in `clever.toml`.

Roots that are already covered by a parent directory root under the active watch filter are pruned to avoid duplicate scans. Before each rebuild, the watcher re-reads `clever.toml` so newly added path dependencies are picked up without restarting the watcher.

Filtering applies only to paths relative to each watched root. Ancestor directories above the watched root are never inspected, so projects stored under hidden directories (such as `.worktrees/project`) or directories named `build/` are watched normally.

### Default filter rules

| Rule category | Default entries |
| --- | --- |
| Ignored directories below root | `target`, `out`, `build`, `node_modules`, and any directory whose name starts with `.` (such as `.git`, `.hot-reload`, `.cache`) |
| Ignored files below directory root | Any file whose name starts with `.` or ends with `~` |
| Watched file extensions | `.clvr`, `.clvs`, `.toml`, `.rs` |
| Watched exact file names | `clever-toolchain` |
| Automatically excluded paths | The resolved output binary path (`-o` or `<project>/.hot-reload/app`) |

Explicit single-file roots passed with `-w` (for example `-w config.json`) are watched regardless of extension unless they match an excluded path. Symlinked source files inside a watched root are followed when reading timestamps and sizes.

In steady state, each poll scans roots into a reusable buffer and compares the raw scan bytes against the previous scan, skipping snapshot map allocations when nothing changed. Each root scan has a 16 MiB buffer cap; if a root exceeds 16 MiB or fails to scan, the watcher logs a warning and keeps the previous snapshot for that root.

## Debouncing and signal handling

When a poll detects added, modified, or removed files, the debouncer records the event timestamp and waits until `--debounce` milliseconds (default `150`) elapse with no further changes. While a change is pending, the watcher clamps its sleep interval to the remaining debounce time so rebuilds start on schedule rather than waiting for a full `--poll` interval.

`clever-hot-reload` traps `SIGINT` and `SIGTERM` through Clever's `Net.trapSignals()` and `Net.stopped()`. When stopping a running child process (`procStop`), the host closes the child's `stdin`, sends `SIGTERM`, waits up to `--grace` milliseconds (default `1500`), and escalates to `SIGKILL` (waiting up to `5000` milliseconds) if the process has not exited.

In Air mode, `clever-hot-reload` places the child in its own process group (`setpgid(0, 0)`) unless `stdin` is an interactive TTY (`isatty(0) != 0`), which prevents background process groups from stopping with `SIGTTIN` on terminal reads. In Worker mode, the Worker always runs in its own process group with piped `stdin`, `stdout`, and `stderr`. On Linux, all spawned children also set `PR_SET_PDEATHSIG` to `SIGTERM`.

If `SIGTERM` or `SIGINT` arrives while an explicit `reload` command is compiling in Worker mode, `clever-hot-reload` cancels the in-flight build and emits `RELOAD_ERR cancelled` before shutting down the Worker.

## Worker CLI commands and stdout records

In `--worker` mode, host diagnostics and live Worker `stderr` go to `stderr`. Host `stdin` accepts newline-delimited commands, and host `stdout` emits one escaped record per line (`\` becomes `\\`, `\n` becomes `\n`, and `\r` becomes `\r`).

Each `stdin` line is bounded to `--max-payload + 6` bytes (`5` bytes for `"call "` plus `1` byte for an optional trailing `\r`). Lines longer than that limit are discarded with a warning on `stderr`. Any trailing unterminated command at `stdin` EOF is flushed and executed.

### Stdin commands

| Command | Behavior |
| --- | --- |
| `call [payload]` | Send `FrameOp.Call` with the text after `call ` (empty payload if bare `call`). Any unrecognized line is also sent as a `CALL` payload. |
| `status` | Query generation, running state, PID, and saved state metadata |
| `save` | Send `FrameOp.SaveState` now and cache the returned bytes |
| `reload` | Capture state, recompile, stop the old Worker, spawn the new Worker, and hydrate saved state |
| `reset-state` | Clear the host's cached state snapshot. When no Worker is running (for example, after a crash or a failed `LOAD_STATE`), the next `reload` starts fresh; if a Worker is still running, the next `reload` calls `SAVE_STATE` again and captures its current in-memory state. |
| `quit` or `exit` | Cancel any active build, emit `BYE`, gracefully stop the Worker, and exit `0` |

### Stdout records

| Record | When emitted |
| --- | --- |
| `READY gen=<n>` | Initial Worker built, started, and completed the `HELLO` handshake |
| `OK <payload>` | Successful `CALL` reply from the Worker (UTF-8 lossy, single-line escaped) |
| `ERR <message>` | Application error (`FrameOp.Err`) returned for `call` or `save` |
| <code>CRASH &lt;exit-status&gt; &#124; &lt;stderr-tail&gt;</code> | Worker crashed or trapped during `call` or `save` (includes trailing 64 KiB `stderr` tail) |
| `TIMEOUT <stderr-tail>` | Worker exceeded `--timeout` during `call` or `save` and was terminated |
| `NOT_RUNNING <reason>` | `call` or `save` attempted while no Worker process is running |
| <code>STATUS gen=&lt;n&gt; state=&lt;running&#124;stopped&gt; pid=&lt;pid&gt; saved_bytes=&lt;n&gt; saved_gen=&lt;n&gt;</code> | Reply to `status` |
| `SAVED bytes=<n> gen=<n>` | Reply to `save` after a successful `SAVE_STATE` |
| `STATE_RESET` | Reply to `reset-state` after clearing the host's cached snapshot |
| `RELOADED gen=<n> state_bytes=<n>` | Worker hot-reloaded successfully (from a manual `reload` or a watcher rebuild) |
| `RELOAD_ERR <error>` | Synchronous failure reply to a manual `reload` command (or `RELOAD_ERR cancelled` on signal interruption) |
| `BUILD_ERR <error>` | Initial build/start failure or watcher-triggered build/reload failure (host stays alive) |
| `BYE` | Reply to `quit` or `exit` before shutdown |

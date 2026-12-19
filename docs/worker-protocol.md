# Worker protocol

Worker mode preserves live application state across hot reloads by running your Clever application as a separate child process communicating over length-prefixed binary frames.

## Wire frame format

Every message between the host and the Worker uses a 5-byte little-endian header followed by the payload bytes (`FRAME_HEADER_SIZE = 5`):

```text
+--------+--------------------+------------------------+
| op: U8 | payload_len: U32LE | payload: payload_len B |
+--------+--------------------+------------------------+
```

The protocol version constant is `PROTOCOL_VERSION = 1u32`.

| Opcode | Wire value | Direction | Meaning |
| --- | --- | --- | --- |
| `FrameOp.Hello` | `1` | Host to Worker | Handshake carrying protocol version and optional max payload |
| `FrameOp.Call` | `2` | Host to Worker | Invoke application handler with opaque payload bytes |
| `FrameOp.SaveState` | `3` | Host to Worker | Serialize live Worker state before hot reload |
| `FrameOp.LoadState` | `4` | Host to Worker | Restore saved state bytes into a newly spawned Worker |
| `FrameOp.Shutdown` | `5` | Host to Worker | Request clean Worker exit (`dispatchFrame` replies `Ok` with `b"bye"`) |
| `FrameOp.Ok` | `128` | Worker to host | Success response with opaque payload bytes |
| `FrameOp.Err` | `129` | Worker to host | Application error response with UTF-8 error message bytes |

All seven opcodes and the header round-trip properties (`u32LeRoundTrip`, `validOpDiscriminant`, `frameOpDiscriminantRoundTrip`, `requestResponsePartition`, `headerRoundTrip`, `helloVersionRoundTrip`, and `helloMaxPayloadRoundTrip`) are machine-checked in `src/protocol/protocol.clvr`.

## `HELLO` handshake and `maxPayload` negotiation

When `WorkerHost` spawns a Worker, it sends `FrameOp.Hello` with an 8-byte payload encoded by `encodeHelloPayloadWithMax(PROTOCOL_VERSION, maximumPayload)`:

```text
+--------------------------+---------------------------+
| protocol_version: U32 LE | maximum_payload: U32 LE   |
+--------------------------+---------------------------+
```

Valid negotiated payload limits lie in `64..=1073741824` bytes (`MIN_FRAME_PAYLOAD = 64u32`, `MAX_NEGOTIATED_PAYLOAD = 1_073_741_824u32`), with default `MAX_FRAME_PAYLOAD = 16_777_216u32` (16 MiB).

On the Worker side, `runWorkerStdio` and `runWorkerStream` run `applyHelloNegotiation` automatically after calling `WorkerHandler.onHello`:

1. If `onHello` returns `ResponseOp.Ok` and the request carries the full 8-byte extended `HELLO` payload (`version: U32 LE` [4 bytes] + `maximumPayload: U32 LE` [4 bytes]) with a valid `maximumPayload`, the Worker adopts the host's requested limit directly when no explicit cap was passed to `runWorkerStdio` or `runWorkerStream`. If the Worker passed an explicit `maximumPayload` cap, the Worker clamps the negotiated limit to `min(workerCap, requested)`.
2. The Worker always rewrites the `HELLO` `Ok` reply to an authoritative 8-byte payload (`version: U32 LE` [4 bytes] + `negotiatedMaximumPayload: U32 LE` [4 bytes]), preserving bytes `0..4` from `onHello` or defaulting to `PROTOCOL_VERSION` if fewer than 4 bytes were written. Existing `onHello` implementations that write a 4-byte `encodeHelloPayload(PROTOCOL_VERSION)` work without changes.
3. On the host side, `validateHelloHandshakeResponse` checks the protocol version field against `PROTOCOL_VERSION` (`1`) only when the response payload has at least 4 bytes. An empty `Ok` handshake response (or any response shorter than 4 bytes) skips the version check and is accepted at the configured limit when `--max-payload <= 16777216` (the default limit). When bytes `4..8` are present, the host verifies that `negotiatedMaximumPayload` lies in `64..=configuredMaximumPayload` and sets `sessionMaximumPayload` to that negotiated value for all subsequent frames.

If a Worker handler produces a reply larger than the active negotiated limit, `encodeReplyOrErr` converts it into a `FrameOp.Err` frame (`response payload too large (<actual> > <limit>)`) instead of dropping the connection. If the host attempts to send a request larger than `sessionMaximumPayload`, `WorkerHost.request` returns `HostCallResult.WorkerErr` without terminating the Worker.

### Legacy 4-byte Worker compatibility

Older Workers that reply with a 4-byte `[protocol_version: U32 LE]` `HELLO` payload remain compatible whenever the host's `--max-payload` is at most `16777216` (16 MiB).

- When `--max-payload > 16777216`, `WorkerHost` rejects a 4-byte `HELLO` reply during startup because the legacy Worker cannot raise its 16 MiB internal frame cap.
- When `--max-payload < 16777216`, `WorkerHost` accepts the 4-byte `HELLO` reply and enforces the lower limit unilaterally; any Worker reply larger than `--max-payload` fails header decoding on the host and is treated as a protocol error and crash.

## State preservation lifecycle (`SAVE_STATE` and `LOAD_STATE`)

```mermaid
sequenceDiagram
  participant H as WorkerHost
  participant W1 as Worker gen 1
  participant C as clever c builder
  participant W2 as Worker gen 2

  H->>W1: SAVE_STATE (empty payload)
  W1-->>H: OK (serialized state bytes)
  H->>C: Recompile Worker binary
  C-->>H: Build succeeded
  H->>W1: SHUTDOWN (500 ms timeout) then SIGTERM/SIGKILL
  H->>W2: Spawn new binary with pipes
  H->>W2: HELLO [version=1, max_payload]
  W2-->>H: OK [version=1, negotiated_max_payload]
  H->>W2: LOAD_STATE (serialized state bytes)
  W2-->>H: OK (empty payload)
```

In `--worker` CLI mode, `SAVE_STATE` runs before starting the compiler so the pre-build snapshot is already cached if the build fails and the surviving old Worker later traps. If a `call` runs on the surviving Worker while the build is in flight (and `reset-state` was not issued), the CLI calls `SAVE_STATE` again right before `reloadBinary` to capture those updates.

Stopping the old Worker before spawning the new Worker reclaims all memory from the previous generation before the new generation allocates its state.

### Handling incompatible state schemas

When a code change alters your serialized state format, `onLoadState` can return `ResponseOp.Err` with an error message:

- Under the default `--on-load-error=fail`, the host stops the newly spawned Worker and returns an error (`RELOAD_ERR` or `BUILD_ERR`). You can send `reset-state` on `stdin` and run `reload` to start fresh.
- Under `--on-load-error=fresh`, the host clears its cached snapshot, logs a warning to `stderr`, and keeps the newly spawned Worker process running (`state_bytes=0`). The host does not restart the Worker or roll back any state mutations that `onLoadState` already made before returning `ResponseOp.Err`, so validate incoming bytes before mutating application state.

## Implementing a stateful Worker

Add `hot_reload` to your project's `clever.toml`:

```toml
[package]
name = "my_worker"

[deps]
hot_reload = { path = "../clever-hot-reload" }
```

Implement the `WorkerHandler` trait (`src/worker/worker.clvr`) on your state type:

```clever
package my_worker

import hot_reload.protocol.*
import hot_reload.worker.HrWorkerStdio
import hot_reload.worker.*

data AppState(val counter: U64)

impl WorkerHandler for AppState {
  fun onHello(&mut this, payload: &Bytes, output: &mut Buf<U8>): ResponseOp {
    output.append(encodeHelloPayload(PROTOCOL_VERSION))
    ResponseOp.Ok
  }

  fun onCall(&mut this, payload: &Bytes, output: &mut Buf<U8>): ResponseOp {
    this = this.copy(counter = this.counter +% 1u64)
    output.pushLe64(this.counter)
    ResponseOp.Ok
  }

  fun onSaveState(&mut this, output: &mut Buf<U8>): ResponseOp {
    output.pushLe64(this.counter)
    ResponseOp.Ok
  }

  fun onLoadState(&mut this, state: &Bytes, output: &mut Buf<U8>): ResponseOp {
    if (state.len != 8u64) {
      output.append(b"invalid state length")
      return ResponseOp.Err
    }
    this = AppState(state.loadLe64(0u64))
    ResponseOp.Ok
  }
}

partial fun main(io: Io, standardIo: &mut HrWorkerStdio): U8 {
  val (_, initialError, _, _, _, _, _, _) = io
  var standardError = initialError
  var state = AppState(0u64)
  when (runWorkerStdio(state, standardIo)) {
    WorkerExit.Shutdown -> 0u8
    WorkerExit.Eof -> 0u8
    else -> {
      standardError.println(b"worker exited with protocol or I/O error")
      1u8
    }
  }
}
```

### Stdout and stderr rules

`stdout` (file descriptor 1) is reserved exclusively for binary protocol frames. Writing log lines or debug text to `stdout` corrupts the frame header and causes the host to report a protocol crash.

Write all Worker logs to `stderr` (`io.err`, file descriptor 2). While idle, the host forwards Worker `stderr` live and discards its temporary drain buffer so pipes do not block. During each request, the host allocates a fresh crash-tail buffer that forwards `stderr` live and retains up to the trailing 64 KiB (`65536` bytes) collected during that request for `CRASH` and `TIMEOUT` reports, including Clever's `clv_install_trap_report()` message. Earlier idle logs are not included in later crash reports.

### Choosing `runWorkerStdio` versus `runWorkerStream`

`hot_reload` provides two Worker loops:

- **`runWorkerStdio(handler, standardIo, maximumPayload = null)`.** Defined in `hot_reload.worker`, this loop uses the two-symbol `HrWorkerStdio` capability (`hr_stdio_read` and `hr_stdio_write`) over unbuffered POSIX `stdin` and `stdout`. Importing `hot_reload.worker.*` does not pull `self.proc`, `std.io`, or `std.time` into the Worker binary.
- **`runWorkerStream(handler, reader, readHandle, writer, writeHandle, maximumPayload = null)`.** Defined in `hot_reload.worker_stream`, this pure Clever loop runs over any `std.io.Read` and `std.io.Write` pair, such as `MemStream` in unit tests or socket streams. It supports the same `HELLO` negotiation and `WorkerExit` outcomes (`Shutdown`, `Eof`, `ProtocolError`, `IoError`).

## Linking `libhr_worker.a`

A stdio Worker using `HrWorkerStdio` must be compiled with `--caps=host` and linked against `libhr_worker.a` (or `libhr_proc.a`, which also exports `hr_stdio_read` and `hr_stdio_write`).

Build `libhr_worker.a` once from the `clever-hot-reload` repository:

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
```

When you run `clever-hot-reload --worker` without `--build-cmd` and without passing `--link` for `libhr_worker.a` or `libhr_proc.a`, `clever-hot-reload` automatically searches in this order:

1. `$HR_WORKER_LIB`, if set and non-empty (must point to an existing regular file, otherwise exit code `2`).
2. Paths relative to the running `clever-hot-reload` executable: `<exe_dir>/libhr_worker.a`, `<exe_dir>/../native/target/release/libhr_worker.a`, and `<exe_dir>/../native/target/debug/libhr_worker.a`.
3. `<dep_dir>/native/target/release/libhr_worker.a` and `<dep_dir>/native/target/debug/libhr_worker.a` for any `hot_reload` or `clever_hot_reload` `path` dependency in the target project's `clever.toml` (`[override]` entries take precedence over `[deps]`).

If you compile a Worker manually or through `--build-cmd`, create the output directory first and pass the flags explicitly (`clever-hot-reload` creates `.hot-reload` automatically in `src/runner/build.clvr`, whereas a manual `clever c` invocation does not):

```bash
mkdir -p .hot-reload
clever c src/main.clvr --exe --split-units --caps=host \
  --link /path/to/clever-hot-reload/native/target/release/libhr_worker.a \
  -o .hot-reload/app
```

## Embedding `WorkerHost` in your own host

Long-lived Clever applications (such as a GUI shell or server) can supervise a hot-reloadable Worker directly without spawning the `clever-hot-reload` CLI:

1. Import `hot_reload.runner.*` and `hot_reload.watcher.*` and compile your host binary with `--caps=host --link native/target/release/libhr_proc.a`.
2. Create `var host = workerHost(callTimeoutMilliseconds, graceMilliseconds, maximumPayload, freshOnLoadError)` and `var watcher = watchSession(hostFs, projectDir, extraWatch, debounceMs)`.
3. Compile the Worker with `compileTarget(hostProc, hostFs, buildConfig, clock, net, poller)` or your own build pipeline, and call `host.recordBuildFailure(output)` if compilation fails.
4. Start or swap Workers with `host.spawnAndHydrate(...)` and `host.reloadBinary(...)`, snapshot state with `host.saveStateNow(...)`, forward requests with `host.call(...)`, inspect state with `host.status(hostProc)`, and call `host.drainStderr(hostProc, hostStdio)` while idle.

Non-Clever hosts can speak the same 5-byte binary frame protocol over child `stdin` and `stdout` pipes, forward `stderr`, and invoke `clever c <entry> --exe --split-units --caps=host --link <path/to/libhr_worker.a> -o <bin>` on source edits.

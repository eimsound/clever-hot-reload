# Quickstart

This guide builds `clever-hot-reload` from source and runs the two examples in `examples/`.

## Prerequisites

Install these tools to build and run `clever-hot-reload`:

1. **CleverLang `0.4.2`.** On Linux `x86_64` or `arm64`, install the checksum-verified archive pinned by `clever-toolchain`:

    ```bash
    bin_dir=$(scripts/install-clever.sh)
    export PATH="$bin_dir:$PATH"
    clever --version
    ```

    `scripts/install-clever.sh` downloads `clever-0.4.2-linux-x86_64.tar.gz` or `clever-0.4.2-linux-arm64.tar.gz` into `${XDG_CACHE_HOME:-$HOME/.cache}/clever-hot-reload/clever` (or a custom directory passed as the first argument) and verifies its byte size and SHA-256 checksum.

2. **Rust `>= 1.95.0`.** Both `native/Cargo.toml` (`hr_proc`) and `native/worker/Cargo.toml` (`hr_worker`) set `rust-version = "1.95.0"` and `edition = "2024"`. CI uses Rust `1.99.1`.
3. **A system C compiler (`cc`).** `clever c --exe` invokes `cc` to compile and link generated C units.

To run the repository verification script (`scripts/verify.sh`), also install these verification prerequisites required by `scripts/verify.sh prereqs`:

- **`cargo clippy`** (`rustup component add clippy`) for Rust lint checks.
- **Python 3 (`python3`)** for test discovery and JSON verdict verification.
- **GNU `timeout`** (from GNU coreutils) for bounded command execution.

`script` (from `bsdutils`) is optional and enables the PTY direct-mode test in `tests/e2e.sh`; Lean 4 (`elan`) is optional for the `prove` step.

Verify that all build and verification prerequisites are available:

```bash
scripts/verify.sh prereqs
```

## Build `clever-hot-reload`

Build the two `#![no_std]` Rust static libraries first, then compile the Clever CLI binary linking `libhr_proc.a` with host capabilities:

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
mkdir -p build
clever c src/main.clvr --exe --split-units --release --caps=host \
  --link native/target/release/libhr_proc.a \
  -o build/clever-hot-reload
```

Confirm the binary runs:

```bash
./build/clever-hot-reload --version
```

The command prints `clever-hot-reload 0.1.0`.

## Run Air mode on `examples/hello_cli`

`examples/hello_cli` is a pure Clever CLI program with no native dependencies. Passing `--loop` after `--` keeps it running until `SIGTERM` or `SIGINT`.

Start Air mode:

```bash
./build/clever-hot-reload examples/hello_cli -- --loop
```

`clever-hot-reload` compiles `examples/hello_cli/src/main.clvr` to `examples/hello_cli/.hot-reload/app`, prints `hello_cli v1`, and watches `examples/hello_cli`.

In a second terminal, change `greetingVersion()` in `examples/hello_cli/src/main.clvr` from `"v1"` to `"v2"`. After at least 150 ms with no further changes, the watcher rebuilds the binary, stops the old process with `SIGTERM`, and starts the new binary printing `hello_cli v2`. Press `Ctrl-C` to shut down the watcher and child process cleanly.

To build once and run directly without watching, pass `--no-hot-reload`:

```bash
./build/clever-hot-reload --no-hot-reload examples/hello_cli -- hello
```

With the `"v2"` edit in place, this prints `hello_cli v2 arg=hello` and exits with the child's status code (`0`).

## Run Worker mode on `examples/stateful_worker`

`examples/stateful_worker` implements `WorkerHandler` on `CounterState(val count: U64, val label: String)`. In `--worker` mode, `clever-hot-reload` automatically enables `--caps=host` and locates `native/target/release/libhr_worker.a` relative to `build/clever-hot-reload`.

Start the stateful Worker interactively:

```bash
./build/clever-hot-reload --worker examples/stateful_worker
```

Wait for `READY gen=1` on `stdout`, then send commands on `stdin`:

```text
call inc
call inc
call label demo
call get
status
```

You receive single-line records on `stdout`:

```text
OK v1:count=1
OK v1:count=2
OK v1:label=demo
OK v1:count=2:label=demo
STATUS gen=1 state=running pid=<pid> saved_bytes=0 saved_gen=0
```

Now edit `examples/stateful_worker/src/main.clvr` in another terminal. Change `fun workerTag(): String = "v1"` to `"v2"` and `const STEP: U64 = 1u64` to `10u64`.

The host saves the current state (`SAVE_STATE`), recompiles the binary, stops generation 1, spawns generation 2, negotiates `HELLO`, restores the state (`LOAD_STATE`), and prints `RELOADED gen=2 state_bytes=16`.

Run `call get` and `call inc` on `stdin`:

```text
call get
call inc
```

The new Worker keeps the previous counter and label and applies the updated `STEP` value:

```text
OK v2:count=2:label=demo
OK v2:count=12
```

To see runtime trap isolation, run `call trap`. The Worker divides by zero and exits with a trap report on `stderr`, while the host stays alive and prints a single-line `CRASH` record. Run `reload` to restart the Worker from the last saved snapshot, or `reset-state` followed by `reload` to start with a fresh state. Type `quit` to shut down the Worker and exit.

## Next steps

- Read [Modes and CLI](modes-and-cli.md) for all flags, environment variables, watch filters, and signal behavior.
- Read [Worker protocol](worker-protocol.md) to add stateful hot reload to your own Clever application or embed `WorkerHost`.

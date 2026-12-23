# 快速上手

本页介绍如何从源码构建 `clever-hot-reload`，并运行 `examples/` 下的两个示例。

## 前置依赖

构建并运行 `clever-hot-reload` 需要安装以下工具链：

1. **CleverLang `0.4.2`。** 在 Linux `x86_64` 或 `arm64` 上，可直接运行脚本安装 `clever-toolchain` 锁定的版本：

    ```bash
    bin_dir=$(scripts/install-clever.sh)
    export PATH="$bin_dir:$PATH"
    clever --version
    ```

    `scripts/install-clever.sh` 会将 `clever-0.4.2-linux-x86_64.tar.gz` 或 `clever-0.4.2-linux-arm64.tar.gz` 下载到 `${XDG_CACHE_HOME:-$HOME/.cache}/clever-hot-reload/clever`（也可通过第一个参数指定目标目录），并校验文件字节数与 SHA-256。

2. **Rust `>= 1.95.0`。** `native/Cargo.toml`（`hr_proc`）与 `native/worker/Cargo.toml`（`hr_worker`）均要求 `rust-version = "1.95.0"` 和 `edition = "2024"`。CI 环境使用 Rust `1.99.1`。
3. **系统 C 编译器（`cc`）。** `clever c --exe` 通过 `cc` 编译并链接生成的 C 单元。

如需运行仓库验证脚本 `scripts/verify.sh`，还需安装 `scripts/verify.sh prereqs` 额外要求的工具：

- **`cargo clippy`**（可通过 `rustup component add clippy` 安装），用于 Rust 静态检查。
- **Python 3（`python3`）**，用于发现测试与校验 JSON 结果。
- **GNU `timeout`**（来自 GNU coreutils），用于限制验证命令超时。

`script`（来自 `bsdutils`）为可选项，用于运行 `tests/e2e.sh` 中的 PTY Direct 模式测试；Lean 4（`elan`）为可选项，用于运行 `prove` 步骤。

执行以下命令确认构建与验证依赖均已就绪：

```bash
scripts/verify.sh prereqs
```

## 构建 `clever-hot-reload`

先编译两个 `#![no_std]` Rust 静态库，再使用 `--caps=host` 链接 `libhr_proc.a` 编译宿主命令行工具：

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
mkdir -p build
clever c src/main.clvr --exe --split-units --release --caps=host \
  --link native/target/release/libhr_proc.a \
  -o build/clever-hot-reload
```

确认二进制可正常运行：

```bash
./build/clever-hot-reload --version
```

该命令输出 `clever-hot-reload 0.1.0`。

## 使用 Air 模式运行 `examples/hello_cli`

`examples/hello_cli` 是不依赖原生库的纯 Clever 命令行程序。在 `--` 之后传入 `--loop` 可让程序保持运行，直到收到 `SIGTERM` 或 `SIGINT`。

启动 Air 模式：

```bash
./build/clever-hot-reload examples/hello_cli -- --loop
```

`clever-hot-reload` 会将 `examples/hello_cli/src/main.clvr` 编译到 `examples/hello_cli/.hot-reload/app`，打印 `hello_cli v1` 并开始监听 `examples/hello_cli`。

打开另一个终端，把 `examples/hello_cli/src/main.clvr` 中的 `greetingVersion()` 从 `"v1"` 改为 `"v2"`。经过至少 150 毫秒且无进一步改动后，监听进程会重新编译二进制、向旧进程发送 `SIGTERM` 停机，并启动新进程打印 `hello_cli v2`。按 `Ctrl-C` 可干净地停止监听进程与子进程。

如果只想单次编译并直接在前台运行，传入 `--no-hot-reload`：

```bash
./build/clever-hot-reload --no-hot-reload examples/hello_cli -- hello
```

保留上面的 `"v2"` 改动时，程序会输出 `hello_cli v2 arg=hello`，并以子进程的退出码（`0`）退出。

## 使用 Worker 模式运行 `examples/stateful_worker`

`examples/stateful_worker` 在 `CounterState(val count: U64, val label: String)` 上实现了 `WorkerHandler`。启用 `--worker` 时，`clever-hot-reload` 会自动开启 `--caps=host`，并相对于 `build/clever-hot-reload` 自动查找 `native/target/release/libhr_worker.a`。

以交互方式启动有状态 Worker：

```bash
./build/clever-hot-reload --worker examples/stateful_worker
```

等待 `stdout` 输出 `READY gen=1` 后，在 `stdin` 输入以下命令：

```text
call inc
call inc
call label demo
call get
status
```

`stdout` 会按行返回转义后的单行记录：

```text
OK v1:count=1
OK v1:count=2
OK v1:label=demo
OK v1:count=2:label=demo
STATUS gen=1 state=running pid=<pid> saved_bytes=0 saved_gen=0
```

接着在另一个终端修改 `examples/stateful_worker/src/main.clvr`，将 `fun workerTag(): String = "v1"` 改为 `"v2"`，将 `const STEP: U64 = 1u64` 改为 `10u64`。

宿主会先发送 `SAVE_STATE` 保存当前状态，重新编译二进制，停止第 1 代进程，启动第 2 代进程并完成 `HELLO` 握手与 `LOAD_STATE` 状态恢复，随后输出 `RELOADED gen=2 state_bytes=16`。

在 `stdin` 中继续执行 `call get` 和 `call inc`：

```text
call get
call inc
```

新的 Worker 保留了重载前的计数与标签，并应用了新的 `STEP` 值：

```text
OK v2:count=2:label=demo
OK v2:count=12
```

要观察运行时 trap 隔离，可输入 `call trap`。Worker 会因除以零而触发 trap 并在 `stderr` 输出诊断信息，宿主保持存活并在 `stdout` 打印单行 `CRASH` 记录。随后可输入 `reload` 从上一次保存的快照恢复 Worker，或依次输入 `reset-state` 与 `reload` 以空状态重新启动。输入 `quit` 可关闭 Worker 并退出宿主。

## 下一步

- 阅读[运行模式与命令行](modes-and-cli.md)，查看完整选项、环境变量、监听过滤规则与信号行为。
- 阅读[Worker 协议](worker-protocol.md)，将有状态热重载接入自己的 Clever 项目，或直接嵌入 `WorkerHost`。

# clever-hot-reload

`clever-hot-reload` 是面向 [CleverLang](https://github.com/cleverlang) 的通用热重载工具与有状态 Worker 宿主，Clever 包名为 `hot_reload`。它监听项目目录及 `clever.toml` 中的本地 `[deps]` 路径，使用 `clever c --exe --split-units` 执行增量原生编译，并重启无状态进程或可在重载间保留内存状态的有状态 Worker。

文件监听、二进制帧协议、防抖器、信号循环与 Worker 宿主核心代码全部位于 `src/` 下，用 Clever 实现。`native/` 下仅保留极小的 `#![no_std]` Rust POSIX 桥接层，提供 Clever 标准库尚未暴露的操作系统调用，不包含任何外部 Rust crate 依赖，也不包含任何 C 源文件。

## 架构概览

`clever-hot-reload` 提供三种运行模式。Direct 模式编译一次并在前台直接运行目标二进制。Air 模式监听源码改动，在变更后增量重编、停止旧进程并启动新二进制。Worker 模式在 `stdin` 与 `stdout` 管道上运行带长度前缀的二进制帧协议，使常驻宿主在停止旧 Worker 前保存运行状态，并在新 Worker 启动后恢复状态。

```mermaid
flowchart LR
  subgraph Watch["监听与构建层 (Clever)"]
    SCAN["目录树扫描与 clever.toml 依赖发现"]
    DEB["防抖器 (默认 150 ms)"]
    BLD["增量构建 clever c --exe --split-units"]
  end

  subgraph Air["Air 模式 (默认)"]
    AIR_RUN["继承标准 I/O 重启目标进程"]
    AIR_SIG["SIGTERM 后等待宽限期再发 SIGKILL"]
  end

  subgraph Worker["Worker 模式 (--worker 或 WorkerHost)"]
    HOST["宿主 CLI 或嵌入式 WorkerHost"]
    PROTO["基于 stdin 与 stdout 管道的 5 字节头二进制帧"]
    WPROC["链接 libhr_worker.a 的 Worker 进程"]
    STDERR["实时转发 stderr 与 64 KiB 崩溃尾部缓冲"]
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

- **原生桥接能力最小化拆分。** 宿主二进制在 `--caps=host` 下链接 `native/target/release/libhr_proc.a`，将宿主操作系统调用拆分为三项独立能力：`HrHostProc` 负责子进程与管道，`HrHostFs` 负责跨目录文件元数据读取与目录树扫描，`HrHostStdio` 负责无缓冲宿主标准输入输出。Worker 二进制只链接仅导出 `hr_stdio_read` 与 `hr_stdio_write` 两个函数的 `native/target/release/libhr_worker.a`，通过 `HrWorkerStdio` 访问管道。该原生桥接层不向 Worker 暴露宿主进程管理或跨目录文件系统符号，而 Worker 的 `main` 仍会按常规接收 Clever 的标准 `Io` 能力。
- **零外部依赖的 `#![no_std]` Rust 桥接层。** `hr_proc` 与 `hr_worker` 的发布构建采用 `edition = "2024"`、`lto = "thin"`、`panic = "abort"`，`[dependencies]` 为空。信号捕获（`Net.trapSignals` 与 `Net.stopped`）、信号感知等待（`Net.wait`）、`SIGTERM` 到 `SIGKILL` 的优雅停机、帧编解码、清单解析和防抖逻辑全部留在 Clever 中。
- **Worker 模式故障隔离。** 无论是编译失败、Worker 触发运行时 trap（产生 `SIGILL` 或 `SIGTRAP`，并在 `stderr` 输出 `clv_install_trap_report()` 诊断信息），还是 Worker 响应超过 `--timeout`，宿主进程都会保持运行。

## 平台与工具链要求

`clever-hot-reload` 面向 POSIX 系统（Linux 与 macOS）。自动化验证在 Linux（`ubuntu-24.04`）上运行，`scripts/install-clever.sh` 提供带校验和锁定的 Linux `x86_64` 与 `arm64` Clever 发行包。

| 依赖项 | 版本或说明 | 来源 |
| --- | --- | --- |
| CleverLang（构建与运行） | `0.4.2` | `clever-toolchain` |
| Rust `cargo` 与 `rustc`（构建） | `>= 1.95.0`（CI 使用 `1.99.1`） | `native/Cargo.toml`、`.github/workflows/ci.yml` |
| C 编译器 `cc`（构建） | 供 `clever c --exe` 编译链接的系统 C 工具链 | `scripts/verify.sh` |
| `scripts/verify.sh prereqs` 必需工具 | 除上述构建工具外，还要求 `cargo clippy`、`python3` 与 GNU `timeout` | `scripts/verify.sh` |
| 可选验证工具 | `script`（`bsdutils`，用于 `tests/e2e.sh` 中的 PTY 测试）、Lean 4（`elan`，用于 `prove`） | `scripts/verify.sh`、`.github/workflows/ci.yml` |

在 Linux 上，派生的子进程还会设置 `PR_SET_PDEATHSIG` 为 `SIGTERM`，避免宿主意外退出时残留孤儿进程。

## 文档导航

| 文档 | 内容范围 |
| --- | --- |
| [快速上手](quickstart.md) | 安装工具链，编译 `libhr_proc.a`、`libhr_worker.a` 与 `clever-hot-reload`，运行仓库自带的 `hello_cli` 和 `stateful_worker` 示例 |
| [运行模式与命令行](modes-and-cli.md) | Direct、Air 与 Worker 三种模式，完整命令行参数、默认值、取值范围、退出码、文件监听与忽略规则、防抖及信号处理 |
| [Worker 协议](worker-protocol.md) | 实现 `WorkerHandler`，使用 `runWorkerStdio` 或 `runWorkerStream`，二进制帧格式、`HELLO` 负载上限协商、`SAVE_STATE` 与 `LOAD_STATE` 状态重载、旧版 4 字节兼容、`libhr_worker.a` 链接以及嵌入 `WorkerHost` |
| [故障排查](troubleshooting.md) | 排查编译失败、负载超限与握手报错、缺少 `libhr_worker.a`、PTY 与标准 I/O 问题，以及运行仓库验证套件 |

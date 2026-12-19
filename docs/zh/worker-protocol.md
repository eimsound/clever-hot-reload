# Worker 协议

Worker 模式把 Clever 应用作为独立子进程运行，通过带长度前缀的二进制帧协议在热重载期间保留应用内存状态。

## 二进制帧格式

宿主与 Worker 之间的每条消息都由 5 字节小端帧头与随后的负载字节组成（`FRAME_HEADER_SIZE = 5`）：

```text
+--------+--------------------+------------------------+
| op: U8 | payload_len: U32LE | payload: payload_len B |
+--------+--------------------+------------------------+
```

协议版本常量为 `PROTOCOL_VERSION = 1u32`。

| 操作码 | 线上传输值 | 方向 | 含义 |
| --- | --- | --- | --- |
| `FrameOp.Hello` | `1` | 宿主到 Worker | 握手，携带协议版本与可选最大负载上限 |
| `FrameOp.Call` | `2` | 宿主到 Worker | 携带不透明负载字节调用应用处理器 |
| `FrameOp.SaveState` | `3` | 宿主到 Worker | 热重载前序列化 Worker 运行状态 |
| `FrameOp.LoadState` | `4` | 宿主到 Worker | 向新启动的 Worker 恢复已保存的状态字节 |
| `FrameOp.Shutdown` | `5` | 宿主到 Worker | 请求 Worker 干净退出（`dispatchFrame` 返回 `Ok` 与 `b"bye"`） |
| `FrameOp.Ok` | `128` | Worker 到宿主 | 成功响应，携带不透明结果字节 |
| `FrameOp.Err` | `129` | Worker 到宿主 | 应用层错误响应，携带 UTF-8 错误信息 |

这 7 个操作码与帧头编解码性质（`u32LeRoundTrip`、`validOpDiscriminant`、`frameOpDiscriminantRoundTrip`、`requestResponsePartition`、`headerRoundTrip`、`helloVersionRoundTrip`、`helloMaxPayloadRoundTrip`）都在 `src/protocol/protocol.clvr` 中经过机器证明。

## `HELLO` 握手与 `maxPayload` 协商

`WorkerHost` 启动 Worker 后，首先发送由 `encodeHelloPayloadWithMax(PROTOCOL_VERSION, maximumPayload)` 编码的 8 字节 `FrameOp.Hello` 负载：

```text
+--------------------------+---------------------------+
| protocol_version: U32 LE | maximum_payload: U32 LE   |
+--------------------------+---------------------------+
```

合法的协商负载上限范围为 `64..=1073741824` 字节（`MIN_FRAME_PAYLOAD = 64u32`，`MAX_NEGOTIATED_PAYLOAD = 1_073_741_824u32`），默认值为 `MAX_FRAME_PAYLOAD = 16_777_216u32`（16 MiB）。

在 Worker 侧，`runWorkerStdio` 与 `runWorkerStream` 调用 `WorkerHandler.onHello` 后会自动执行 `applyHelloNegotiation`：

1. 当 `onHello` 返回 `ResponseOp.Ok`，且宿主请求携带完整的 8 字节扩展 `HELLO` 负载（4 字节 `version: U32 LE` + 4 字节 `maximumPayload: U32 LE`）并包含合法的 `maximumPayload` 时：若调用 `runWorkerStdio` 或 `runWorkerStream` 未显式传入上限，Worker 直接采纳宿主请求的上限；若 Worker 显式传入了上限，则裁剪为 `min(workerCap, requested)`。
2. Worker 会将 `HELLO` 的 `Ok` 响应规范化为权威的 8 字节负载（4 字节 `version: U32 LE` + 4 字节 `negotiatedMaximumPayload: U32 LE`），保留 `onHello` 返回的前 4 字节版本号（不足 4 字节时默认使用 `PROTOCOL_VERSION`）。因此已有只写入 4 字节 `encodeHelloPayload(PROTOCOL_VERSION)` 的 `onHello` 实现无需改动。
3. 在宿主侧，`validateHelloHandshakeResponse` 仅在响应负载长度不少于 4 字节时校验协议版本是否等于 `PROTOCOL_VERSION`（`1`）。空的 `Ok` 握手响应（或长度不足 4 字节的响应）会跳过版本检查，并在 `--max-payload <= 16777216`（默认上限）时按宿主配置的上限接受。若响应包含第 `4..8` 字节，宿主会检查 `negotiatedMaximumPayload` 是否落在 `64..=configuredMaximumPayload` 内，并将协商结果写入 `sessionMaximumPayload` 供后续全部帧使用。

如果 Worker 处理器生成的响应负载超过当前协商上限，`encodeReplyOrErr` 会将其转换为 `FrameOp.Err` 帧（`response payload too large (<actual> > <limit>)`），不会中断连接。如果宿主尝试发送超过 `sessionMaximumPayload` 的请求，`WorkerHost.request` 会返回 `HostCallResult.WorkerErr`，不会终止 Worker。

### 旧版 4 字节 Worker 兼容

只要宿主的 `--max-payload` 不超过 `16777216`（16 MiB），只返回 4 字节 `[protocol_version: U32 LE]` 的旧版 Worker 依然可以正常工作：

- 当 `--max-payload > 16777216` 时，`WorkerHost` 会在启动阶段拒绝 4 字节 `HELLO` 响应，因为旧版 Worker 无法将内部 16 MiB 上限调高。
- 当 `--max-payload < 16777216` 时，`WorkerHost` 接受 4 字节 `HELLO` 响应并单方面强制执行更低的上限；旧版 Worker 若返回超过 `--max-payload` 的帧，宿主在解码帧头时会将其视为协议错误与崩溃。

## 状态保留生命周期（`SAVE_STATE` 与 `LOAD_STATE`）

```mermaid
sequenceDiagram
  participant H as WorkerHost
  participant W1 as 第 1 代 Worker
  participant C as clever c 构建器
  participant W2 as 第 2 代 Worker

  H->>W1: SAVE_STATE (空负载)
  W1-->>H: OK (序列化状态字节)
  H->>C: 重新编译 Worker 二进制
  C-->>H: 编译成功
  H->>W1: SHUTDOWN (500 ms 超时) 随后 SIGTERM 或 SIGKILL
  H->>W2: 通过管道启动新二进制
  H->>W2: HELLO [version=1, max_payload]
  W2-->>H: OK [version=1, negotiated_max_payload]
  H->>W2: LOAD_STATE (序列化状态字节)
  W2-->>H: OK (空负载)
```

在 `--worker` CLI 模式下，`SAVE_STATE` 在启动编译之前执行。这样即便编译失败、存活的旧 Worker 随后又触发运行时 trap，宿主仍保留编译前的状态快照用于后续恢复。如果在编译进行期间有 `call` 修改了存活 Worker 的状态（且未执行 `reset-state`），CLI 会在调用 `reloadBinary` 切换进程前再次执行 `SAVE_STATE` 捕获增量变化。

先停止旧 Worker 再启动新 Worker，可确保旧一代进程占用的全部内存先被回收，再由新一代分配状态内存。

### 处理不兼容的状态格式

代码改动导致状态序列化格式不再兼容时，可在 `onLoadState` 中返回 `ResponseOp.Err` 并附带错误信息：

- 在默认 `--on-load-error=fail` 策略下，宿主会停止刚启动的新 Worker 并返回错误（`RELOAD_ERR` 或 `BUILD_ERR`）。可以在 `stdin` 发送 `reset-state` 再执行 `reload`，以空状态重新启动。
- 在 `--on-load-error=fresh` 策略下，宿主会清除缓存快照、向 `stderr` 打印警告，并让刚启动的 Worker 进程继续运行（`state_bytes=0`）。宿主不会重启该 Worker，也不会回滚 `onLoadState` 在返回 `ResponseOp.Err` 之前已经写入的状态修改，因此处理器应在修改应用状态前先校验输入字节。

## 实现有状态 Worker

在项目的 `clever.toml` 中添加 `hot_reload` 依赖：

```toml
[package]
name = "my_worker"

[deps]
hot_reload = { path = "../clever-hot-reload" }
```

在状态类型上实现 `WorkerHandler` trait（定义于 `src/worker/worker.clvr`）：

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

### Stdout 与 stderr 约定

`stdout`（文件描述符 1）专用于二进制协议帧。向 `stdout` 写入普通日志或调试文本会破坏帧头，导致宿主报告协议崩溃。

所有应用日志必须写入 `stderr`（`io.err`，文件描述符 2）。空闲期间，宿主持续读取并实时转发 Worker 的 `stderr`，同时丢弃临时缓冲区，避免管道阻塞。每次发起请求时，宿主都会新建一个崩溃尾部缓冲区，实时转发并最多保留该次请求期间收集到的最后 64 KiB（`65536` 字节）`stderr`，用于 `CRASH` 与 `TIMEOUT` 报告（包含 Clever 的 `clv_install_trap_report()` 信息）。更早的空闲期日志不会出现在后续崩溃报告中。

### 选择 `runWorkerStdio` 还是 `runWorkerStream`

`hot_reload` 提供两套 Worker 事件循环：

- **`runWorkerStdio(handler, standardIo, maximumPayload = null)`**（位于 `hot_reload.worker`）：通过仅含 2 个符号的 `HrWorkerStdio` 能力（`hr_stdio_read` 与 `hr_stdio_write`）直接读写无缓冲 POSIX `stdin`/`stdout`。导入 `hot_reload.worker.*` 不会把 `self.proc`、`std.io` 或 `std.time` 引入 Worker 编译图。
- **`runWorkerStream(handler, reader, readHandle, writer, writeHandle, maximumPayload = null)`**（位于 `hot_reload.worker_stream`）：纯 Clever 实现，运行在任意 `std.io.Read` 与 `std.io.Write` 流上（例如单元测试中的 `MemStream` 或网络流），支持相同的 `HELLO` 协商规则与 `WorkerExit` 退出结果（`Shutdown`、`Eof`、`ProtocolError`、`IoError`）。

## 链接 `libhr_worker.a`

使用 `HrWorkerStdio` 的 stdio Worker 编译时必须开启 `--caps=host`，并链接 `libhr_worker.a`（或同样导出 `hr_stdio_read` 与 `hr_stdio_write` 的 `libhr_proc.a`）。

在 `clever-hot-reload` 仓库中构建静态库：

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
```

运行 `clever-hot-reload --worker` 时，若未设置 `--build-cmd` 且命令行 `--link` 未包含 `libhr_worker.a` 或 `libhr_proc.a`，宿主按以下顺序自动查找：

1. 环境变量 `$HR_WORKER_LIB`（若设置且非空，必须指向存在的常规文件，否则直接以退出码 `2` 报错）。
2. 相对于当前运行中的 `clever-hot-reload` 可执行文件的路径：`<exe_dir>/libhr_worker.a`、`<exe_dir>/../native/target/release/libhr_worker.a`、`<exe_dir>/../native/target/debug/libhr_worker.a`。
3. 目标项目 `clever.toml` 中名为 `hot_reload` 或 `clever_hot_reload` 的 `path` 依赖目录（`[override]` 优先于 `[deps]`）下的 `native/target/release/libhr_worker.a` 与 `native/target/debug/libhr_worker.a`。

手动编译 Worker 或编写 `--build-cmd` 时，需要先创建输出目录并显式传入编译与链接参数（`clever-hot-reload` 会在 `src/runner/build.clvr` 中自动创建 `.hot-reload` 目录，单独执行 `clever c` 不会自动创建）：

```bash
mkdir -p .hot-reload
clever c src/main.clvr --exe --split-units --caps=host \
  --link /path/to/clever-hot-reload/native/target/release/libhr_worker.a \
  -o .hot-reload/app
```

## 在自有宿主中嵌入 `WorkerHost`

常驻 Clever 程序（例如 GUI 宿主或服务端）可以直接托管可热重载的 Worker，无需套壳调用 `clever-hot-reload` CLI：

1. 导入 `hot_reload.runner.*` 与 `hot_reload.watcher.*`，使用 `--caps=host --link native/target/release/libhr_proc.a` 编译宿主程序。
2. 创建 `var host = workerHost(callTimeoutMilliseconds, graceMilliseconds, maximumPayload, freshOnLoadError)` 与 `var watcher = watchSession(hostFs, projectDir, extraWatch, debounceMs)`。
3. 使用 `compileTarget(hostProc, hostFs, buildConfig, clock, net, poller)` 或自定义构建流程编译 Worker，编译失败时调用 `host.recordBuildFailure(output)`。
4. 使用 `host.spawnAndHydrate(...)` 和 `host.reloadBinary(...)` 启动或切换 Worker，使用 `host.saveStateNow(...)` 抓取快照，使用 `host.call(...)` 转发业务请求，使用 `host.status(hostProc)` 查询状态，并在空闲循环中调用 `host.drainStderr(hostProc, hostStdio)` 转发日志。

非 Clever 宿主也可以直接通过子进程 `stdin`/`stdout` 管道实现相同的 5 字节头二进制帧协议、实时读取 `stderr`，并在源码变更时执行 `clever c <entry> --exe --split-units --caps=host --link <path/to/libhr_worker.a> -o <bin>`。

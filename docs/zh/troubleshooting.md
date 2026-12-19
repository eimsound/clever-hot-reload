# 故障排查

本页整理 `clever-hot-reload` 在构建与运行时的常见故障原因、处理方法，以及仓库验证脚本的用法。

## 热重载期间编译失败

在 Air 模式与 Worker 模式下，编译失败都不会导致 `clever-hot-reload` 退出。

- **Air 模式。** 宿主将编译器输出（`stdout` 与 `stderr` 每条流上限 256 KiB）打印到 `stderr` 并提示 `keeping watcher alive`，随后继续等待下一次文件保存。旧子进程在新编译成功前不会被终止。
- **Worker 模式。** 若监听触发重编时已有 Worker 正在运行，宿主会在 `stdout` 输出 `BUILD_ERR <转义后的输出>`，旧 Worker 继续响应 `call` 与 `status`。由于 `SAVE_STATE` 在编译开始前已经完成，即便旧 Worker 随后触发运行时 trap，修复编译错误后仍能从编译前的快照恢复状态。
- **首次构建失败。** 若首次启动时编译就失败，后续 `call` 或 `save` 会返回 `NOT_RUNNING worker unavailable (last build failed)`，直到源码修复并成功编译。

## 找不到 `libhr_worker.a` 或 `HR_WORKER_LIB` 报错

如果 `clever-hot-reload --worker` 以退出码 `2` 退出并提示 `could not locate libhr_worker.a`，请先编译 Rust 工作区：

```bash
cargo build --release --workspace --manifest-path native/Cargo.toml
```

如果问题仍然存在，按以下情况排查：

- **`HR_WORKER_LIB` 指向不存在的路径。** 在 `--worker` 自动链接期间，若 `HR_WORKER_LIB` 已设置且非空，宿主会校验它是否为存在的常规文件，校验失败直接以退出码 `2` 退出而不会回退。指定了 `--build-cmd`，或 `--link` 已显式传入 `libhr_worker.a` / `libhr_proc.a` 时会忽略 `HR_WORKER_LIB`。请修正路径或执行 `unset HR_WORKER_LIB`。
- **二进制已复制到仓库外部且项目未声明 `hot_reload` 路径依赖。** 将 `libhr_worker.a` 放到 `clever-hot-reload` 同级目录，或显式传入 `--link /path/to/libhr_worker.a`，或设置 `HR_WORKER_LIB=/path/to/libhr_worker.a`。
- **使用了 `--build-cmd`。** 指定 `--build-cmd` 时会跳过自动链接与 `HR_WORKER_LIB` 查找，需要在自定义构建命令中自行加上 `--caps=host --link <path/to/libhr_worker.a>`。

## 负载上限与 `HELLO` 握手报错

单帧默认负载上限为 `16777216` 字节（16 MiB），可通过 `--max-payload` 在 `64..=1073741824` 范围内调整。

- **`request payload too large` 或 `response payload too large`。** 调大宿主的 `--max-payload`。若 Worker 在调用 `runWorkerStdio` 或 `runWorkerStream` 时显式传入了 `maximumPayload` 上限，也需要同步调大，因为 Worker 在 `HELLO` 协商时会取 `min(workerCap, requested)`。
- **`legacy 4-byte worker does not support HELLO max-payload negotiation`。** 对仅实现旧版 4 字节 `HELLO` 响应的 Worker 传入了大于 `16777216` 的 `--max-payload`。请使用当前版本的 `hot_reload` 重新编译 Worker，或将 `--max-payload` 降至 `16777216` 及以下。
- **`stdin line exceeded ... bytes, discarding oversized line`。** `--worker` CLI 模式下，`stdin` 单行上限为 `--max-payload + 6` 字节。请调大 `--max-payload` 或减小单次 `call` 的输入大小。
- **`worker rejected LOAD_STATE`。** 新版 Worker 拒绝加载旧一代保存的状态字节（例如修改了状态数据结构布局）。可在 `stdin` 依次发送 `reset-state` 和 `reload`，或在调整数据结构期间加上 `--on-load-error=fresh` 启动。

## PTY、标准 I/O 与管道问题

- **Worker 启动或调用后立即报 `invalid worker response header`。** 检查 Worker 代码中是否向 `stdout`（`io.out`）打印了普通文本。文件描述符 1 只能传输二进制协议帧，所有日志都必须写到 `stderr`（`io.err`）。
- **交互式终端程序挂起或无法读取输入。** Direct 模式（`--no-hot-reload`）始终将子进程留在宿主前台进程组；Air 模式在检测到 `isatty(0) != 0` 时会自动跳过 `setpgid(0, 0)`，避免后台进程组读终端触发 `SIGTTIN`。如果外层脚本通过非 TTY 管道重定向了 `stdin`，可改用 `--no-hot-reload` 或借助 PTY（如 `script -qec ... /dev/null`）运行。
- **Worker 大量输出日志。** 空闲期间，宿主持续读取并实时转发 Worker 的 `stderr`，同时丢弃临时缓冲区，因此向 `stderr` 输出大量日志不会导致 64 KiB 管道缓冲区死锁。每次请求都会新建崩溃尾部缓冲区，最多保留该次请求期间收集到的最后 64 KiB `stderr` 用于 `CRASH` 和 `TIMEOUT` 报告，更早的空闲期日志不会出现在后续崩溃报告中。
- **监听警告 `scan failed or exceeded 16 MiB`。** 某个监听目录的文件条目超过 16 MiB 扫描缓冲上限，或目录不可读。请把大型生成物目录移入默认忽略目录名（`target`、`out`、`build`、`node_modules` 或 `.` 开头的隐藏目录）中。

## 验证命令

`scripts/verify.sh` 在本地执行与 `.github/workflows/ci.yml` 相同的检查步骤：

```bash
# 查看所有验证步骤
scripts/verify.sh --list

# 执行全部核心步骤：prereqs、fmt、check、clippy、native、tests、e2e
scripts/verify.sh

# 按需执行部分步骤并限制并发度
HOT_RELOAD_VERIFY_JOBS=2 scripts/verify.sh prereqs fmt check clippy native
```

### 验证步骤与环境变量

| 步骤 | 检查内容 |
| --- | --- |
| `prereqs` | 检查 `clever`（匹配 `clever-toolchain` 中的 `0.3.0`）、`cargo`、`rustc`、`clippy`、`cc`、`python3` 与 GNU `timeout` |
| `fmt` | 对所有受版本控制的 `.clvr` 文件运行 `clever fmt --check` |
| `check` | 对 `src/` 与 `examples/` 下的所有 `.clvr` 文件运行 `clever check` |
| `clippy` | 运行 `cargo clippy --workspace --all-targets --manifest-path native/Cargo.toml -- -D warnings` |
| `native` | 运行 `cargo test --workspace --manifest-path native/Cargo.toml` |
| `tests` | 对 `src/` 下每一条 `test "..."` 与 `law` 运行定向 `clever test --law --json --all` |
| `e2e` | 运行 `./tests/e2e.sh`，覆盖 Direct、PTY、Air、符号链接监听、Worker 状态重载、`stderr` 洪峰、trap 尾部、超时、管道化重载及 `libhr_worker.a` 自动发现 |
| `prove`（可选） | 运行 `clever prove src/protocol/protocol.clvr`（需要 Lean 4 与 `elan`） |

`scripts/verify.sh` 支持的主要环境变量：

- `HOT_RELOAD_VERIFY_JOBS`：`check` 与 `tests` 阶段的并发工作进程数（`1..=64`，默认 `min(nproc, 4)`）。
- `HOT_RELOAD_LAW_SAMPLES`：每条 `law` 或参数化 `test` 的属性测试采样次数（`1..=100000`，默认 `50`）。
- `HOT_RELOAD_TIMEOUT_<STEP>`：单条命令超时秒数（`1..=86400`），例如 `HOT_RELOAD_TIMEOUT_E2E=900`。
- `HOT_RELOAD_VERIFY_LOG_DIR`：保存运行日志的目录（默认使用临时目录，成功时自动清理）。
- `CLEVER`：显式指定 `clever` 二进制路径。

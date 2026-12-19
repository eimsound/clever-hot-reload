# 运行模式与命令行

`clever-hot-reload` 的调用格式如下，可传入选项、可选入口文件或项目目录，以及位于 `--` 之后的应用参数：

```bash
clever-hot-reload [options] [entry.clvr | project-dir] [-- <app-args...>]
```

未提供目标路径时默认使用 `.`。当目标是目录时，依次查找 `src/main.clvr` 与 `main.clvr`；当目标是文件路径时，先规范化为绝对路径，再向上遍历最多 64 层父目录查找 `clever.toml` 以确定项目根目录。

## 运行模式

`clever-hot-reload` 支持三种运行模式。

### Direct 模式

传入 `--no-hot-reload` 或 `--hot-reload=false` 进入 Direct 模式。`clever-hot-reload` 编译一次目标程序，并在宿主的前台进程组中直接运行（`HR_SPAWN_INHERIT`）。交互式终端输入不会触发 `SIGTTIN` 挂起，也不会启动文件监听。Direct 模式以子进程退出码（被信号终止时为 `128 + 信号编号`）、编译失败退出码或进程启动失败码 `127` 结束。

### Air 模式

未指定 `--no-hot-reload` 与 `--worker` 时，默认进入 Air 模式。`clever-hot-reload` 完成首次编译并启动目标二进制，随后轮询监听目录。源码变更超过防抖窗口后，会重新扫描 `[deps]` 依赖根、重新编译、停止旧进程并启动新进程。

首次编译或后续重编失败时，Air 模式会将编译器输出打印到 `stderr` 并保持监听。修正编译错误后，下一次保存文件会自动触发重编与重启。

### Worker 模式

传入 `--worker` 进入 Worker 模式。宿主通过 `stdin` 和 `stdout` 二进制管道管理有状态 Clever Worker，同时在宿主自身的 `stdin` 与 `stdout` 上提供按行分隔的文本控制协议。

`--worker` 会自动开启 `--caps=host`，并在未指定 `--build-cmd` 时自动查找并链接 `libhr_worker.a`。`--worker` 不能与 `--no-hot-reload` 或 `--hot-reload=false` 同时使用，同时指定会以退出码 `2` 报错退出。

当文件监听触发重编时，`clever-hot-reload` 会先执行 `SAVE_STATE` 保存快照，再以非阻塞方式运行编译；编译期间旧 Worker 仍可继续处理 `call` 与 `status` 命令。如果编译期间有 `call` 修改了旧 Worker 状态（且未执行 `reset-state`），宿主会在切换二进制前再次调用 `SAVE_STATE` 抓取最新状态。编译期间再次产生的文件编辑会合并为一次后续重编，在当前编译结束后执行。

在 `stdin` 显式发送 `reload` 命令时，宿主会暂停分发后续已缓冲的 `stdin` 命令，直到该次 `reload` 输出 `RELOADED` 或 `RELOAD_ERR`，从而保证 `call inc\nreload\ncall get\nquit\n` 这类管道化输入严格按顺序执行。

## 命令行选项

除 `--hot-reload` 外，所有带值的长选项均同时支持 `--option <value>` 与 `--option=<value>` 两种写法。`--hot-reload` 仅支持不带值或内联写法（`--hot-reload`、`--hot-reload=true`、`--hot-reload=false`）；空格分隔的 `--hot-reload false` 不会被解析为布尔选项值，而是会启用热重载并把 `false` 当作目标路径。纯布尔开关（`--help`、`--version`、`--worker`、`--no-hot-reload`、`--no-split-units`、`--dev`、`--release`、`--asan`）拒绝 `=...` 写法。无效、为空、未知或越界的参数会以退出码 `2` 退出。

| 选项 | 默认值 | 有效范围或取值 | 说明 |
| --- | --- | --- | --- |
| `--worker` | 关闭 | 布尔开关 | 启用有状态 Worker 宿主模式；自动开启 `--caps=host` 并自动链接 `libhr_worker.a` |
| `--no-hot-reload` | 关闭 | 布尔开关 | 仅编译一次并在前台直接运行，不监听文件变化 |
| `--hot-reload`、`--hot-reload=true`、`--hot-reload=false` | `true` | 不带值（`true`）或内联 `=true`、`=false` | 开启或关闭热重载（仅内联的 `=false` 形式会关闭热重载，不支持 `--hot-reload false`） |
| `-w, --watch <path>` | 无 | 非空路径（可重复） | 追加监听文件或目录 |
| `--link <file>` | 无 | 非空路径（可重复） | 向 `clever c --link` 传递静态库或目标文件 |
| `--caps <host>` | 关闭（`--worker` 下自动开启） | `host` | 向 `clever c` 传递 `--caps=host` |
| `--on-load-error <policy>` | `fail` | `fail`、`fresh` | 新 Worker 对 `LOAD_STATE` 返回 `FrameOp.Err` 时的处理策略 |
| `--max-payload <bytes>` | `16777216`（16 MiB） | `64..=1073741824`（64 B 至 1 GiB） | 协议单帧负载字节上限，在 `HELLO` 阶段与 Worker 协商 |
| `--debounce <ms>` | `150` | `0..=3600000` | 文件变更后的防抖等待时间（毫秒） |
| `--poll <ms>` | `50` | `10..=3600000` | 文件监听轮询间隔（毫秒） |
| `--timeout <ms>` | `5000` | `100..=86400000` | Worker RPC 单次请求的总帧超时时间（毫秒） |
| `--grace <ms>` | `1500` | `0..=3600000` | 发送 `SIGTERM` 后升级到 `SIGKILL` 前的宽限时间（毫秒） |
| `-o, --out <path>` | `<project>/.hot-reload/app` | 非空路径 | 输出可执行文件路径，会解析为规范化绝对路径 |
| `--build-cmd <cmd>` | 无 | 非空 Shell 命令 | 在项目目录通过 `/bin/sh -c <cmd>` 执行自定义构建，覆盖 `clever c ...` |
| `--clever <path>` | `$CLEVER` 或 `clever` | 非空路径 | `clever` 编译器可执行文件路径 |
| `--dev`、`--release`、`--asan` | 无 | 布尔开关 | 传递给 `clever c` 的构建配置（重复指定时以最后一个为准） |
| `-g` | 关闭 | 布尔开关 | 向 `clever c` 传递调试选项 `-g` |
| `--no-split-units` | 关闭（默认开启 `--split-units`） | 布尔开关 | 禁用 `--split-units` 增量 C 编译单元 |
| `--version` | 无 | 布尔开关 | 向 `stdout` 打印 `clever-hot-reload 0.1.0` 并以 `0` 退出 |
| `-h, --help` | 无 | 布尔开关 | 向 `stderr` 打印用法说明并以 `0` 退出 |
| `-- <app-args...>` | 无 | 任意字符串 | 将后续参数原样透传给目标可执行文件 |

### 环境变量

| 变量名 | 作用 |
| --- | --- |
| `CLEVER` | 未传 `--clever` 时默认使用的 `clever` 编译器路径 |
| `HR_WORKER_LIB` | `--worker` 模式自动链接 Worker 桥接库时使用的显式 `libhr_worker.a` 路径；自动链接期间若设置且非空，必须指向存在的常规文件，否则以退出码 `2` 退出。指定了 `--build-cmd`，或 `--link` 已传入 `libhr_worker.a` / `libhr_proc.a` 时会忽略该变量。 |

### 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 正常退出（`--help`、`--version`，Air 或 Worker 收到 `SIGINT`/`SIGTERM` 或 `quit` 后干净停机，或 Direct 模式子进程返回 `0`） |
| `2` | 命令行参数解析失败、`--worker` 与 `--no-hot-reload` 冲突、`--worker` 模式未找到 `libhr_worker.a`，或在 `--worker` 自动链接期间 `HR_WORKER_LIB` 无效 |
| `127` | Direct 模式下启动构建命令或目标二进制失败 |
| 子进程或构建退出码 | Direct 模式透传编译失败退出码（若为 `0` 则返回 `1`）或目标进程退出码（被信号终止时为 `128 + 信号编号`） |

## 文件监听与忽略规则

`clever-hot-reload` 自动从项目根目录、`-w`/`--watch` 指定的路径，以及 `clever.toml` 中 `[deps]`、`[deps.<name>]`、`[override]`、`[override.<name>]` 的本地 `path = "..."` 条目递归发现所有监听根。

如果某个候选根已经被已有父目录根在当前过滤规则下完全覆盖，会被自动去重裁剪以避免重复扫描。每次重编前都会重新读取 `clever.toml`，新增的路径依赖无需重启监听即可生效。

过滤规则只作用于相对于监听根的路径，不会检查监听根之上的祖先目录。因此项目即使位于 `.worktrees/project` 这类隐藏目录或名为 `build/` 的父目录下，依然可以正常触发热重载。

### 默认过滤规则

| 规则类别 | 默认条目 |
| --- | --- |
| 监听根下忽略的目录 | `target`、`out`、`build`、`node_modules`，以及所有以 `.` 开头的隐藏目录（如 `.git`、`.hot-reload`、`.cache`） |
| 目录根下忽略的文件 | 所有以 `.` 开头的隐藏文件，以及以 `~` 结尾的备份文件 |
| 监听的文件扩展名 | `.clvr`、`.clvs`、`.toml`、`.rs` |
| 监听的精确文件名 | `clever-toolchain` |
| 自动排除的路径 | 解析后的输出二进制路径（`-o` 或 `<project>/.hot-reload/app`） |

通过 `-w` 显式指定的单文件根（例如 `-w config.json`）不受扩展名白名单限制，只要不命中排除路径就会被监听。监听目录内的符号链接源文件在读取时间戳与文件大小时会自动跟随目标文件。

在无变动的稳态轮询中，扫描结果写入复用缓冲区并直接比对原始字节；内容未变化时跳过 `Map` 与 `String` 分配。单个监听根的扫描缓冲上限为 16 MiB；扫描失败或超过 16 MiB 时会打印警告并保留该根的上一次快照。

## 防抖与信号处理

轮询发现文件新增、修改或删除后，防抖器记录最新事件时间，并等待距离最后一次变更满 `--debounce` 毫秒（默认 `150`）才触发重编。存在待触发变更时，轮询休眠时间会自动裁剪到剩余防抖时长，避免多等一个完整 `--poll` 周期。

`clever-hot-reload` 通过 Clever 标准库的 `Net.trapSignals()` 与 `Net.stopped()` 捕获 `SIGINT` 和 `SIGTERM`。停止运行中的子进程（`procStop`）时，宿主会先关闭子进程 `stdin`，发送 `SIGTERM`，最多等待 `--grace` 毫秒（默认 `1500`）；若尚未退出则升级发送 `SIGKILL` 并最多等待 `5000` 毫秒。

在 Air 模式下，子进程默认运行在独立进程组（`setpgid(0, 0)`）中；当宿主 `stdin` 是交互式终端（`isatty(0) != 0`）时，会自动跳过独立进程组，避免子进程读取终端时触发 `SIGTTIN` 挂起。Worker 模式下，子进程始终以独立进程组和管道化 `stdin`/`stdout`/`stderr` 启动。在 Linux 上，所有子进程还会设置 `PR_SET_PDEATHSIG` 为 `SIGTERM`。

在 Worker 模式下，如果显式 `reload` 命令正在编译时收到 `SIGTERM` 或 `SIGINT`，宿主会取消编译任务、在 `stdout` 输出 `RELOAD_ERR cancelled`，然后优雅关闭 Worker。

## Worker CLI 控制命令与 stdout 记录

在 `--worker` 模式下，宿主诊断日志与 Worker 实时 `stderr` 都输出到宿主 `stderr`。宿主 `stdin` 接收换行分隔的命令，`stdout` 严格按每条记录一行输出，并对反斜杠、换行符与回车符做转义（`\` 转义为 `\\`，`\n` 转义为 `\n`，`\r` 转义为 `\r`）。

`stdin` 单行缓冲上限为 `--max-payload + 6` 字节（`5` 字节对应 `"call "` 前缀，`1` 字节对应可选行尾 `\r`）。超过该上限的行会被丢弃，并在 `stderr` 打印警告。`stdin` 到达 EOF 时，末尾未带换行符的最后一条命令也会被刷新并执行。

### Stdin 命令

| 命令 | 行为 |
| --- | --- |
| `call [payload]` | 发送 `FrameOp.Call`，负载为 `call ` 之后的文本（仅输入 `call` 时发送空负载）。未被其他命令识别的非空行也会作为 `CALL` 负载发送。 |
| `status` | 查询当前代数、运行状态、PID 与已保存快照元数据 |
| `save` | 立即发送 `FrameOp.SaveState` 并缓存返回的状态字节 |
| `reload` | 保存状态、重新编译、停止旧 Worker、启动新 Worker 并恢复状态 |
| `reset-state` | 清除宿主缓存的状态快照。当前没有运行中的 Worker 时（例如崩溃或 `LOAD_STATE` 失败后），下一次 `reload` 会以初始状态启动；如果 Worker 仍在运行，下一次 `reload` 会再次执行 `SAVE_STATE` 捕获其当前的内存状态。 |
| `quit` 或 `exit` | 取消进行中的编译、输出 `BYE`、优雅停止 Worker 并以 `0` 退出 |

### Stdout 记录

| 输出记录 | 触发时机 |
| --- | --- |
| `READY gen=<n>` | 初始 Worker 编译启动并完成 `HELLO` 握手 |
| `OK <payload>` | `CALL` 成功返回（UTF-8 有损解码并做单行转义） |
| `ERR <message>` | `call` 或 `save` 收到 Worker 返回的应用错误（`FrameOp.Err`） |
| <code>CRASH &lt;exit-status&gt; &#124; &lt;stderr-tail&gt;</code> | `call` 或 `save` 期间 Worker 崩溃或触发 trap（附带最后 64 KiB `stderr` 尾部） |
| `TIMEOUT <stderr-tail>` | `call` 或 `save` 超过 `--timeout`，宿主已终止 Worker |
| `NOT_RUNNING <reason>` | 当前没有运行中的 Worker 时执行 `call` 或 `save` |
| <code>STATUS gen=&lt;n&gt; state=&lt;running&#124;stopped&gt; pid=&lt;pid&gt; saved_bytes=&lt;n&gt; saved_gen=&lt;n&gt;</code> | `status` 命令的响应 |
| `SAVED bytes=<n> gen=<n>` | `save` 命令成功完成 `SAVE_STATE` 后的响应 |
| `STATE_RESET` | `reset-state` 清除宿主缓存快照后的响应 |
| `RELOADED gen=<n> state_bytes=<n>` | Worker 热重载成功（由手动 `reload` 或文件监听触发） |
| `RELOAD_ERR <error>` | 手动 `reload` 命令的同步失败响应（被信号中断时为 `RELOAD_ERR cancelled`） |
| `BUILD_ERR <error>` | 初始构建启动失败，或文件监听触发的重编重载失败（宿主保持存活） |
| `BYE` | 收到 `quit` 或 `exit` 后在停机前输出 |

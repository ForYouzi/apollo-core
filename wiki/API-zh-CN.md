# API

[English](API)

`schema/apc.openrpc.json` 是以 [OpenRPC](https://open-rpc.org) 文档形式描述的完整请求/响应 API：其中以 JSON Schema 定义了每个方法的参数、结果和错误。该文件由 Rust 类型生成（过期时测试会失败），且 `apc schema` 或 `rpc.discover` 方法会从运行中的 core 返回同一份文档。

本页涵盖 OpenRPC 未描述的内容：两种连接模式、附着流以及事件通知。

状态：预览版（协议代际 2，版本 0.x）。

请在 `hello` 中给出 `generation: 2`。其他代际的 core 会以 `unsupported_generation` 拒绝。如果某台机器的 core 属于其他代际，该机器的状态为 `needs_update`，对它的调用也以此失败：请用 `machine.update` 更新它，你的网络中的设备则在该设备上运行 `apc update`。在同一代际内，如果那里的 core 较旧而没有所调用的方法，调用同样以 `needs_update` 失败。

`hello` 和 `server.status` 会返回 core 的 `version`。

从 v0.1.0 起，API 只会增长。`schema/released.openrpc.json` 是上一发布版本的 API；任何可能破坏既有客户端的变更都会导致测试失败：移除方法、参数或结果字段，新增必填输入，收窄输入接受范围，或让响应能够携带新类型的值或丢失原有类型。每次发布时，将 `apc.openrpc.json` 复制覆盖该文件。真正的破坏性变更需要有意识地决定引入新的协议代际。

## 连接

在 Unix 上，core 监听 Unix 套接字；在 Windows 上，它使用命名管道。默认路径、回退路径和覆盖规则见[端点规则](Security-zh-CN#状态与端点)。`apc connect` 通过 stdin/stdout 使用相同协议，因此 `ssh box apc connect` 即为远端 core。对于本机 core 已添加的机器，`apc connect --on box` 效果相同，并使用已有的登录：它是那里的 core 的一个客户端，可使用所有方法，地址按那里的写法。链路结束时它也结束。请先发送 `hello`：连接机器时发送的就是这一行，其应答最先返回。如果无法连接该机器，或者在那里应答的不是当初添加的 core，命令会失败，并在 stderr 上说明原因。此时客户端在 `hello` 之后发送的内容都没有传到那里。

连接以**纯文本模式**启动：JSON-RPC 2.0，每行一条消息。任何语言或 `socat` 都可以使用。

```
→ {"jsonrpc":"2.0","id":1,"method":"terminal.list","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"terminals":[...],"hidden_finished":0,"machines":[]}}
```

错误为 JSON-RPC 错误，带有稳定的类型（kind）和提示：

```
{"code":-32000,"message":"no terminal t9","data":{"kind":"not_found","hint":"..."}}
```

`spawn_failed` 还会在 `data.cause` 中说明原因。core 根据系统错误以及对目录的检查得出原因。无论是终端、`machine.exec` 还是 `stream.open`，在本机或另一台机器上都会给出：

| `cause` | 何时出现 |
|---|---|
| `no_program` | 程序不存在，或它指定的解释器不存在 |
| `no_folder` | 启动目录不存在，或者是一个文件 |
| `denied` | 不允许运行该程序，或不允许进入该目录 |
| `unknown` | 其他任何情况 |

如果 holder 没有及时应答，或者已经结束，core 无法判断程序是否已启动：此时 `data.started` 为 `"unknown"`。程序确定没有启动时不会给出该字段。带 `keep` 的终端此时可能会保留，`data.terminal` 是你可以直接使用的地址（`box/t7`）：可以用 `terminal.get` 查看它，或终止它。没有 `keep` 时什么都不会保留：如果程序之后仍然启动，core 会结束它。

`hello` 传入 `{"framed": true}` 会在其回复后将连接切换为**帧模式**。请对 `terminal.attach` 以及四个上传方法 `terminal.put_begin`、`terminal.put_chunk`、`terminal.put_finish` 和 `terminal.put_abort` 使用帧模式。`stream.check` 和 `stream.open` 需要一个只发送过 `hello` 的本地普通连接。其他方法在两种模式下均可使用。

## 帧模式

每个帧的格式为：`[channel u32 LE][kind u8][len u32 LE][payload]`，载荷最大 16 MiB。

| kind | name | payload |
|---|---|---|
| 0 | DATA | 通道 0：一条 JSON-RPC 消息；其他通道：流字节 |
| 1 | CREDIT | u32 LE：接收方已消费的字节数 |
| 2 | CLOSE | 通道结束；由 core 发来时携带一个 JSON 原因 |
| 3 | RESIZE | 查看端 → core：u16 LE cols、u16 LE rows |
| 4 | FOCUS | 查看端 → core：1 获得焦点，0 失去焦点。只有在没有其他查看端拥有焦点时，程序才会得知失去焦点。重新附着后需再次发送 |
| 5 | FACTS | 查看端 → core：JSON 显示信息（schema 中的 `Display`） |
| 6 | AUTOMATIC_INPUT | 查看端 → core：终端生成的回复字节，不属于人工操作 |
| 7 | SIZE_CONTROL | core → 查看端：u16 LE cols、u16 LE rows、u8 flags（bit 0 表示该查看端为主控） |
| 8 | SNAPSHOT | core → 查看端：终端快照的下一段；所有分段连接起来，就是其长度（u32 LE）加上快照字节 |
| 9 | REATTACHED | 双向，u32 LE 编号与 u64 LE 程序已收到的字节数：见[跨重启的键入](#跨重启的键入) |

通道 0 双向承载 JSON-RPC。其上的调用并发执行。

### 附着流

`terminal.attach` 返回一个 `channel`。core 会在其上发送首次重绘内容（当前屏幕、可选历史、最新状态报告与标题，以及 `CSI ?9001h` 或 `l`：表示程序是否请求了 win32-input-mode，正如 Windows 的 ConPTY 启动时所做的那样），随后发送程序的原始输出，但不包含 core 已经应答的终端查询。core 从不编码按键：遵循 9001 的查看端需自行以该格式发送按键事件。查看端在同一通道上以 DATA 发送按键，并在状态变化时发送 RESIZE、FOCUS 和 FACTS。主动附着、输入、调整尺寸或获得焦点都会取得网格和显示信息的控制权。分离会保持已应用的网格和显示信息不变。`display.cell` 还决定终端的像素尺寸：程序通过 `TIOCGWINSZ` 读到单元格尺寸 × 网格，仅单元格尺寸变化时也会收到 `SIGWINCH`。在查看端或 `terminal.run` 给出单元格尺寸之前，该值为 0。Windows 没有这种尺寸。若主控端离开，控制权保持空缺，直到另一个查看端取得它。观察者从不输入或调整尺寸。自动查询应答（包括 mode 2048 报告、kitty 图形和 XTGETTCAP 回复）使用 AUTOMATIC_INPUT，而非 DATA。这些回复不会取得尺寸/显示所有权，也不会重置人工静默期。它们与 DATA 遵循相同的输入序列化顺序。应在来源处标记回复，绝不要通过检查字节来判断；任意拆分都是合法的。中继会保留该标记。

### 显示信息

attach 中的 `display` 以及之后的 FACTS 说明查看端自己的终端是什么样子。core 用主控查看端的信息应答程序的查询。只需发送变化的部分：省略的字段保持原值。

| 字段 | 值 | 应答 |
|---|---|---|
| `fg`、`bg`、`cursor` | `#rrggbb` | OSC 10、11 和 12 |
| `palette` | 索引 `"0"` 到 `"255"` → `#rrggbb` 的对象 | OSC 4 |
| `appearance` | `"light"` 或 `"dark"` | `CSI ? 996 n` |
| `cell` | 以像素为单位的 `[width, height]` | `CSI 14 t`、`CSI 16 t`、`TIOCGWINSZ` |
| `graphics` | `true`：该查看端显示 kitty 图像；`false`：它无法显示 | 由谁应答图形命令 |

新的 `palette` 会替换之前的调色板。其中未列出的索引，以及没有给出调色板的主控端，使用 core 的默认颜色。没有 `appearance` 时由背景色决定。主控端没有给出 `fg`、`bg`、`cursor` 或 `cell` 时，沿用上一个主控端给出的值。任何颜色或明暗外观变化时，设置了 mode 2031 的程序会收到 `CSI ? 997 ; 1 n`（深色）或 `CSI ? 997 ; 2 n`（浅色）。

### 图像

Kitty 图形命令会传给每个查看端。程序对每条命令最多得到一个应答，并按命令的顺序到达：

- 声明了 `graphics: true` 的查看端负责应答。请以 AUTOMATIC_INPUT 发送其应答。第一个应答有效，之后的会被丢弃。其他查看端的应答也会被丢弃。
- 没有这样的查看端能够应答时，由 core 自己的终端应答：没有这样的查看端附着、它已离开、它落后太多而从未收到该命令，或它在 100 ms 内没有应答。因此，在无人附着时启动的程序也能得知图像可用。
- 主控查看端或 `terminal.run` 给出 `graphics: false` 后，core 不作应答，程序就不会绘制没人能看到的图像。该查看端离开后仍然如此，直到某个主控查看端给出 `true`。
- 该应答先于对 `CSI c` 或 `CSI 5 n` 的回复（程序会在查询之后发送后两者），也先于对之后命令的应答。
- 查看端按顺序应答。如果它先应答了后面的命令，说明它对前面的命令没有应答。core 会立即应答前面的命令，除非另一个查看端仍能应答。
- core 应答之后，查看端才给出的应答会被丢弃。重新回来的查看端（`resumed: true`）对之前问题的应答也会被丢弃。它最先发送的 AUTOMATIC_INPUT 可能是这种应答的剩余部分：第一个 ESC 之前最多 4 KB 会被丢弃，因为每个回复都以 ESC 开头。
- 在一个应答的各部分之间输入的内容会立即交给程序，绝不会混入应答。

core 无法知道查看端具备哪些功能，因此把功能探测（带有 `U=` 或 `e=` 的 `a=q`）留给显示图像的查看端。其后 `CSI c` 的回复最多等待它们的应答 100 ms。没有应答时，程序只得到该回复，之后到达的应答会被丢弃。没有这样的查看端时，程序会立即得到该回复。

应答中没有标明对应哪个问题，只有 ID 和放置 ID。应答属于 ID 完全相同的问题，否则属于使用同一图像的问题。应答开始时 core 尚未发送给该查看端的问题不可能是它的问题。如果仍有多个，应答属于其中最早的、core 尚未应答的问题。如果两个应答一起到达，第一个可能属于 core 已经应答的问题。为确保无误，请为每个问题使用不同的 ID。超过 4 KB 的应答会原样通过。

以文件或共享内存方式给出的图像（`t=f`、`t=t`、`t=s`）位于程序所在的机器，而不是查看端的机器。无论在哪台机器上，查看端都不会收到这样的命令，core 会应答 `EINVAL: unsupported medium`。先询问的程序随后会改为发送数据本身。`apc attach` 会询问它所在的终端是否显示图像。它以 AUTOMATIC_INPUT 发送该终端的应答，只有按键和粘贴以 DATA 发送。括号粘贴中的文本会原样通过。如果应答在中途停顿超过一秒，就无法再与按键区分。

core 会保留屏幕上及其历史中的图像，并在每次重绘时发送给声明了 `graphics: true` 的查看端。它们是带有 `q=2` 的普通 kitty 命令，因此不会产生应答：每个图像只发送一次（`a=t`，解码后的像素），然后按其放置 ID、尺寸、裁剪、偏移和 z-index 放置（`a=p`），或作为 Unicode 占位符放置。之后在 FACTS 中声明 `graphics: true` 的查看端会得到包含图像的新重绘。它们消耗信用额度，但不算作落后。在上传中途附着的查看端会在上传结束的位置得到一次新重绘，随后是其后的全部输出。

- core 为每个终端保留 64 MiB 解码后的像素。只计算已完成的图像。没有放置的图像最先移除，其次是最先上传的。
- 程序删除图像，或图像所在的行离开历史时，该图像随之消失。
- 计划内重启会保留图像及其 ID 和编号，以及它们相对于哪个图像放置。当时尚未完成的、分多条命令的上传会丢失，程序必须重新发送。
- 当前隐藏的备用屏幕上的图像也会发送，因为 `CSI ? 47 h` 会再次显示该屏幕。
- 没有放置的图像只发送而不放置，这样程序之后仍能放置它。计划内重启也会保留它。
- 使用 `paint: "ansi"` 时，不发送位于 `history` 行之上的图像，除非有可见的图像相对于它们放置。这种重绘会先删除查看端屏幕上的图像（`a=d`）。
- 历史中的图像相对于屏幕左上角一个不可见的单像素图像放置（`P=`、`Q=`、`H=`、`V=`），因为没有其他方式能把图像放到那里。当程序删除屏幕上的所有图像时，该查看端历史中的图像也会消失。
- 图像保留其 ID，但不保留编号（`I=`），因为一条 kitty 命令只能使用其中之一。动画为其当前帧。
- 相对于另一图像放置的图像，在之后附着的查看端上也会跟随它。如果无法指明另一个放置，即它没有 ID 且其图像有多个放置，则得到当前的位置。如果八级链条的首个图像位于历史中，则其最后一个图像也是如此，因为 kitty 最多允许八级。
- 转义序列带来的文本不含链接。[快照](#快照重绘)包含链接。

### 快照重绘

自带 `libghostty-vt` 的客户端可以获得整个终端，而不是转义序列：文本及全部历史、链接目标、模式、两个屏幕和键盘模式栈。附着时传入 `paint: "snapshot"` 和 `codec`，后者说明客户端能解码哪种快照。

`codec` 由 Ghostty 的快照版本、`-` 和客户端构建所用的完整 Ghostty 提交组成。`hello` 以 `codec` 公布 core 的值。两者必须相同，因为版本号本身不保证不同提交之间兼容。对于 `box/t7`，由 `box` 上的 core 比较。attach 回复说明查看端会得到什么：`paint: "snapshot"`，或表示转义序列的 `paint: "ansi"`。`codec` 不同或缺失绝不会导致附着失败。

快照通过 SNAPSHOT 帧到达，每帧最多 16 KiB：

1. 连接各帧的载荷。前四个字节是其后快照的长度（u32 LE）。这四个字节可能被拆到不同帧中。
2. 收到相应数量的字节后，将其解码为一个新终端，替换旧终端。一帧绝不会包含两个快照的内容。
3. 如果在结束之前，该通道上到达了 DATA、SIZE_CONTROL 或 CLOSE，说明快照被中断。CREDIT 和 REATTACHED 不会中断它。丢弃已收到的部分。这会发生在与另一台机器的连接丢失时。该帧可能是不含任何字节的 DATA。

随后是 DATA：win32-input-mode、状态报告、程序尚未写完的序列的开头，然后是从该位置开始的实时字节。快照本身绝不会停在序列中间。使用 `size_control` 时，尺寸通知先于快照到达。

SNAPSHOT 字节与 DATA 一样消耗信用额度：请针对整个载荷发送 CREDIT。无论快照多大，都不算作落后。`history` 会被忽略。其中的颜色是 core 用来应答查询的颜色，因此解码后请设置自己的默认颜色。图像随后以 DATA 到达（见[图像](#图像)）。

落后或重新连接的查看端会收到新的快照。如果终端正处于一个过长而无法重放的序列中（超过 64 KiB，例如图像），快照会等到该序列结束。重新连接到 core 已变化的机器后，重绘内容可能改为转义序列；它们以 DATA 到达。新的重绘会替换重新连接之前仍在排队的内容。

计划内重启会保留终端，即使正处于序列中间。如果该序列超过 64 KiB，core 会根据最后 1 MiB 输出重建终端。此时更早的文本和图像会丢失。

### 有序尺寸控制

能够输入的查看端始终会收到 SIZE_CONTROL。观察者在 `terminal.attach` 中传入 `size_control: true` 时才会收到；否则，观察者在自己尺寸的窗口中显示这些字节，`apc attach --observe` 即是如此。回复中的 `size_control` 表明属于哪种情况。

在字节流中按 SIZE_CONTROL 所处的位置应用它，早于随后的 DATA。首条通知会在附着重绘内容之前给出实际的网格和控制状态。每次已应用的尺寸变更都会发送通知，即使程序没有任何输出。相同尺寸下的控制权交接会向原主控端和新主控端各发送一条通知。普通尺寸变更没有替换重绘内容。重连或输出丢失时，core 会先发送最新通知，随后发送恢复重绘内容。这些重绘内容会保留软换行，使查看端与 core 能按同一网格重排。通知不消耗 DATA 信用额度。

查看端可以将 `"size":{"cols":80,"rows":24}` 与 FACTS 的显示字段一并附上。这会更新其偏好网格，而不会取得控制权。在该查看端为主控时，core 会应用该偏好。RESIZE、获得焦点以及人工 DATA 会取得控制权。附着时传入 `resumed: true` 可被动加入。被动查看端仅在当前没有主控端且满足以下任一条件时取得控制权：终端尚未有显式指定或先前声明过的尺寸；终端已与该查看端的网格一致；主控端已关闭其流或已结束，且除观察者外没有其他查看端附着。core 崩溃或链路中断后，主控端可能还会回来。

当存在主控端时，core 会在程序订阅时以及网格或单元格像素变化时发送 mode 2048 几何信息。当控制权空缺且至少有一个非观察者跟随端时，core 会以当前几何信息应答新的订阅。如果程序订阅时无人能够应答，core 会推迟报告，直到某个查看端取得控制权为止，即使几何尺寸相同也是如此。查看端应抑制本地生成的 mode 2048 回复。

### 流量控制与关闭

流初始拥有 256 KiB 信用额度。查看端针对已写出的字节发送 CREDIT。落后超过 4 MiB 的查看端会收到一次全新重绘，而非积压数据。只计算实时字节：重绘内容无论多大都会完整到达，已发送一部分的重绘内容会先发完，再发送新的重绘。其大小受回滚设置限制。阻塞的流绝不会阻塞通道 0 或其他流。

查看端通过发送 CLOSE 分离。core 会丢弃排队中的输出并回复一个空的 CLOSE，在中继流上同样如此。程序结束时，core 会发送 CLOSE，载荷为 `{"reason":"exited","exit_code":0,"signal":null}`（`reason` 同终端记录中的取值：exited、killed、server_stop 等）。当其所在机器被暂停时，载荷为 `{"reason":"disconnected"}`；程序会继续运行。

### 跨重启的键入

不能丢失按键的查看端在 `terminal.attach` 中给出 `input_id`：它自己的随机名称，1 到 64 个字符，每次返回时都相同。回答中的 `input_received` 是程序到目前为止收到的该查看端 DATA 的字节数。查看端保留两样东西：已发送但未确认的字节，以及 `count`，即程序已收到的在这些字节之前的数量。`count` 的初始值是 `input_received`。

- 对于已转交给程序的 DATA，core 会在该流上发送 CREDIT。丢弃相应数量的字节，并把它加到 `count`。
- 连接结束后，用相同的 `input_id` 重新 attach。R 是新的 `input_received`。
- 对于其他机器上的终端，可能只有通往那里的链路中断。链路恢复后，core 会发送 REATTACHED：一个 u32 LE 编号，以及 u64 LE 的 R。请用相同的帧回复。core 会丢弃该回复之前到达的内容。
- 两种情况下，如果终端的 `pid` 未变，则丢弃前 R - `count` 个字节（为负时不丢弃），把 `count` 设为 R，并把其余内容发送一次。如果是另一个程序，则全部丢弃，并把 `count` 设为 R。
- 使用相同 `input_id` 的 attach 会关闭较旧的流，因此不会再有内容从那里到达。
- AUTOMATIC_INPUT 不计数。切勿再次发送。

因此不会丢失或重复，即使中间隔着几台机器、链路反复中断，或 core 被强制终止。holder 会统计每个查看端输入的字节数，并在下一个 core 询问之前读完被终止的 core 留下的内容。core 在送入智能体消息期间暂存的内容，会在随后送入时得到确认。

如果链路恢复时该终端中运行的是另一个程序，core 会关闭该流，而不是发送 REATTACHED。

## 运行选项

不给出 `cwd` 时，程序在 core 的目录中启动。使用 `on` 时，程序在那台机器的主目录中启动，相对的 `cwd` 也从那里开始。主目录是 `HOME`，在 Windows 上是 `USERPROFILE`，否则是该账户的主目录。如果没有主目录，调用会以 `unavailable` 失败。

除程序外，`terminal.run` 还接受以下参数。它们与 `on` 一起使用时同样有效。

| 参数 | 作用 |
|---|---|
| `literal: true` | `argv[0]` 是程序，即使有同名模板也是如此 |
| `unset_env: ["TMUX", "STY"]` | 在应用 `env` 之前去掉 core 的这些变量：两处都有的名称会被设置 |
| `history_mb: 10` | 该终端的回滚历史大小，单位 MB，范围 0 到 1024，代替配置中的 `history_mb` |

`APC_*`、`TERM`、`PWD` 和 `OSC7577_TOKEN` 不能去掉：返回 `invalid_params`。去掉的 `COLORTERM` 或 `TERM_PROGRAM` 不会再出现：既不取自 core 的默认值，也不取自启动它的终端。core 会把 `unset_env` 和 `history_mb` 随终端一同保存。恢复的程序、重启后的 core 以及保存的屏幕都使用相同的值。

标签属于客户端自己：core 只保存并转发它们。它会读取说明终端位置和人给出名称的那些标签，用来算出终端的[名称](#名称)。其中三个，即 `apollo.name`、`apollo.given-pane` 和 `apollo.given-space`，还用来[在日志中指明终端](Usage-zh-CN#日志)。请用 `terminal.run` 或 `terminal.label` 设置它们，并在名称改变时重新设置。

## 名称

终端的每条记录都有 `names`：其中的智能体、它的标签页和工作区叫什么。规则见[使用](Usage-zh-CN#名称)。

```json
{"names":{"agent":"Shop · api #2","short":"api #2","given":false,"tab":"api #2","workspace":"Shop","folder":"api","cwd":"/src/api/lib"}}
```

- `agent` 是完整名称。`short` 是不带工作区的名称，用于已经显示工作区的地方。
- 名称由人给出时，`given` 为 true。
- `tab` 和 `workspace` 只在窗格中的终端上出现，这样的终端有标签 `apollo.order`。
- `folder` 是检出目录的名称，`cwd` 是它当前所在的文件夹。记录自身的 `cwd` 仍是启动时的文件夹。
- 其中一项改变时，`names` 事件会跟在引起改变的事件之后。没有打开客户端时 core 也会计算它们；另一台机器上的名称来自那里的 core。
- 名称是给人看的。名称可以改变，两个终端也可以同名：调用时请使用地址。标题可能是私密的，因此不要写入日志。
- `terminal.send` 的结果带有 `terminal` 和 `name`。`terminal.wait` 的结果中每个终端都有 `name`，`from` 旁边有 `from_name`。
- 关于终端的错误以它的名称和地址开头：`Fix login (t7) has finished`。

## 原样输入、清屏与带样式读取

`terminal.write {terminal, data}` 把这些字节原样交给程序：base64 编码，最多 1 MiB。不作为粘贴，不加回车，也不做转换。它与 `terminal.send`、`terminal.keys` 以及查看端的输入保持先后顺序。它会等待另一次投递结束，但不等待人的草稿，也不等待静默。它不是查看端：尺寸、颜色和主控权都不变。core 把字节转交出去后，回复 `{written, turn}`。

如果输入必须作为一个整体送入，例如粘贴、停顿再加回车，请用 `steps` 代替 `data`：

```
{"terminal":"t7","steps":[{"data":"aGVsbG8="},{"pause_ms":200},{"data":"DQ=="}],"if_front":4242,"if_not_blocked":true}
```

- 每一步是非空的 `data` 或 `pause_ms`。共 1 到 16 步，数据合计最多 1 MiB，停顿合计最多 2 秒。core 会先检查所有步骤，再输入第一步。
- 步骤之间不会插入任何其他输入。智能体会等待；人在查看端中输入的内容会被暂存，在最后一步之后送入。一旦开始，即使调用方离开，步骤也会继续。
- 与 `terminal.send` 期间一样，焦点变化以及 core 自己对程序的应答仍可能出现在步骤之间。
- `if_front: <pid>`：仅当该进程在前台时才输入：终端 `foreground` 中的 `pid`，或其进程组中的其他进程。`if_not_blocked: true`：状态为 `blocked` 时不输入。两者也可与 `data` 一起使用。`terminal.send` 也接受 `if_front`，不符合时拒绝且不输入任何内容。
- `cat` 或 `read` 之类的程序按整行读取，由系统收集：macOS 上每行最多 1023 字节，Linux 上最多 4095 字节。对于这样的程序，`terminal.write` 和 `terminal.send` 会拒绝更长的行（`refused`），并且不输入任何内容，否则行尾会丢失。shell 和智能体自己读取每个按键，没有这个限制。
- core 会在每一步之前（包括停顿之前）检查条件。如果条件不满足，或 core 无法得知前台是什么，调用会以 `refused` 失败，其余步骤不会送入。如果保留的终端在此期间换了新程序，即使没有条件也是如此。
- 错误中的 `data.steps` 是已送入的步数，停顿也计算在内。程序或其 holder 消失时，`finished` 和 `unavailable` 也带有它。如果机器的链路中断，返回的 `unavailable` 不带它，表示无人知道送入了多少。
- `turn` 是第一个字节送入之前终端的回合计数。`terminal.wait {terminal, after_turn: <turn>}` 会在更晚的回合结束时返回，即使它在等待开始之前就已结束；程序退出时也会返回。其他状态变化不会结束等待：如果程序在开始工作之前就处于 `blocked`，等待会继续。

`terminal.clear {terminal}` 清除回滚历史和主屏幕，只保留光标所在的行。该行连同它折行占用的所有行一起移到顶部。程序不会收到通知。每个查看端都会收到一次重绘，同时清空它自己的回滚历史（`CSI 3J`）。在备用屏幕上或在原点模式（`CSI ?6h`）下不做任何更改，回复 `{"cleared": false}`。该行中已进入回滚历史的部分会随之清除。core 绝不会把程序的序列切成两半：如果某个序列一秒后仍未结束，调用会以 `unavailable` 失败。无论是计划内的重启、断电还是 core 崩溃，已清除的文本都不会重新出现。崩溃后，屏幕会根据程序在清除之后的输出重建，因此光标所在的行会缺失，直到程序重新绘制它。在 Windows 上，以及在无法立即写入目录的文件系统上，如果清除后马上断电，文本仍可能重新出现。

`terminal.read` 带上 `"format": "ansi"` 时，返回相同的行，并带有样式（SGR）和链接（OSC 8），不含其他序列。每一行都会结束自己的样式和链接，因此可以单独截取一行。行尾带颜色的空白会保留。全屏程序的历史是通过滚动读取的，无法保留样式：此时 `how` 为 `stitched_text`，文本为纯文本。

被终端折行的一行仍算一行，`lines` 也按这样的行计数。传入 `rows: true` 时，返回屏幕上实际的各行，`lines` 按屏幕行计数。大多数全屏程序会自行折行。core 无法判断它们的哪些屏幕行属于同一行，因此绝不会合并。

`scroll` 决定 core 何时可以在全屏程序中转动鼠标滚轮来读取历史：

| `scroll` | core 何时滚动 |
| --- | --- |
| `auto` | 程序未报告 `working`、`blocked` 或 `error` 时（默认） |
| `never` | 从不滚动：返回屏幕内容，并带有 `complete: false` |
| `idle` | 仅在程序报告 `idle` 或 `done` 期间 |

使用 `idle` 时，一旦状态改变，core 就会停止滚动并恢复原来的视图。此时返回屏幕内容，带有 `complete: false`，`why` 为新的状态。如果程序此时已恢复空闲，`why` 为 `changed`；如果程序没有报告状态，则为 `no_status`。

## 写入文件

`file.write {path, data, on?, cwd?}` 会放入整个文件，无论原来有什么。
如果别人也可能写入同一个文件（例如智能体的设置），请说明你预期的内容：

- `create: true` 仅在该处还没有任何内容时写入。
- `replaces` 是 base64 形式的完整旧内容，仅在文件仍与它完全相同时写入。

否则调用会以 `conflict` 失败，并且不会写入任何内容：请重新读取文件，在现有内容上进行更改。
如果两个调用方同时请求同一个 core，只有一个会成功。如果某个程序恰好在 core 查看与替换之间的瞬间自行写入该文件，则无法发现。

`file.edit` 不需要这些：它会在写入时的文件中查找每个 `old`。

## 目录与路径

`file.list {path, on?, cwd?, limit?}` 给出目录中的内容，`file.stat {path, on?, cwd?}` 说明一个路径是什么。两者都只查看，不做更改。相对路径从 `cwd` 开始，与其他 `file` 调用相同。在这两个调用中，`~` 和 `~/...` 是被询问的那台机器的主目录。`~name` 不会被替换。

```
{"path":"/srv/app","entries":[{"name":"src","kind":"folder","size":4096,"modified_ms":1767000000000},{"name":"now","kind":"link","size":3,"modified_ms":1767000000000,"to":"src","to_kind":"folder"}],"truncated":false}
{"path":"/srv/app/nope","exists":false}
```

- `kind` 为 `file`、`folder`、`link` 或 `other`。`size` 和 `modified_ms` 属于路径本身，链接也是如此。core 无法得知的内容会省略。
- 链接带有 `to`（按链接中所写的原样）和 `to_kind`：`file`、`folder`、`other`、`missing`，或在 core 无权查看、链接成环时为 `unknown`。如果 `to` 不是有效文本，则会省略。
- 目录在前，然后按名称的 Unicode 码位排序。指向目录的链接算作链接。
- `limit` 为 1 到 10,000，默认 1000。列表也会在达到 8 MB 的 JSON 时结束。`truncated` 表示还有更多。你得到的始终是排在最前面的条目。
- `unreadable: true` 标记不是有效文本的名称。无法显示的部分以 U+FFFD 代替，因此不要把该名称当作路径使用。
- 系统会按你给出的原样查询路径：如果 `b.txt` 是文件，`b.txt/.` 就不存在。应答中的 `path` 不含 `.`，末尾也没有 `/`。
- 在 Windows 上，`C:work`（盘符后没有 `\`）会返回 `invalid_params`，其他 `file` 调用以及来自另一台机器的运行的 `cwd` 也是如此。
- 不存在的路径返回 `exists: false`。对于 `file.list`，不存在时为 `not_found`，如果是文件则为 `invalid_params`。无权查看时为 `denied`。
- 调用在 10 秒后以 `unavailable` 失败，例如网络驱动器已经断开时。这些调用同时最多运行四个。卡住的调用会一直占用位置，直到系统放开它；其他调用在自己的 10 秒内等待位置。
- `on` 接受本 core 添加的机器，不接受其后面的机器（`box/vps`）。

## 分段发送文件

`terminal.put` 接受最大 16 MiB 的文件，以 base64 编码。在帧模式下，一条消息最多 16 MiB，因此约能容纳 12 MiB 的文件。更长的消息会得到 `invalid_params` 回复（如果 id 位于参数之前，则回复到该 id），连接继续可用。这样的文件请在帧模式下分段发送：

1. `terminal.put_begin {terminal, name, bytes, transfer}`：完整大小，以及由你选定的句柄，16 到 64 个十六进制数字。
2. `terminal.put_chunk {transfer, offset, data}`：每段最多 1 MiB，从上一段结束处开始。请等待每次回复。
3. `terminal.put_finish {transfer}`：文件此时才完整出现，回复中包含其路径。

`terminal.put_abort {transfer}` 会放弃发送。关闭连接也一样：本机和另一台机器上都不会留下任何内容。对于 `box/t7`，本地 core 会收集各段，并在完成时把文件发送到 `box`。该终端的错误也在此时返回。一个 core 同时最多接受 16 个分段发送。位于另一台机器之后的机器（`box/vps/t7`）最多接受 11 MiB。

## 事件

`events.subscribe` 返回一份快照（`seq`、匹配的终端，以及 `docs`：订阅时指定的[文档](#文档)的版本号），并在帧模式下返回一个通道；在纯文本模式下，该连接随后仅承载通知。通知是不带 id 的 JSON-RPC 消息：

```
{"jsonrpc":"2.0","method":"event","params":{"seq":42,"type":"status","terminal":"t7","data":{...}}}
{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}
{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[...],"docs":[{"name":"app","version":4}]}}
```

每种事件的 `data` 以及如何将其应用到快照：

| type | data | 应用方式 |
|---|---|---|
| `created` | 完整的 `Terminal` 记录 | 添加该记录 |
| `lost` | `{reason, exit_code, signal, finished_ms: null, waiting}` | 保留终端仍为 `live`；设置这些字段，清除 `pid`、`progress` 和 `agent`，并移除 `foreground` |
| `waiting` | `{waiting, missing_folder?}`：`terminal.recover` 开始时为 false，它失败时或终端从此刻起等待时为 true | 设置这两项 |
| `restarted` | 完整的 `Terminal` 记录 | 替换该记录；重新附着到新的 shell |
| `keep` | `{keep, recovery, waiting, die_with_parent}` | 设置全部四个字段 |
| `finished` | `{reason, exit_code, signal, finished_ms, waiting: false}` | 设置 `state: "finished"` 和这些字段，清除 `progress` 和 `agent`，并移除 `foreground`；状态会在此前刚被清除（一条 `status` 事件） |
| `removed` | `{}` | 移除该记录 |
| `status` | `{status, records, reported, status_ms, status_by}`：根状态（清除时为 null）、按键索引的全部记录、是否曾报告过状态、有效状态最后一次变更的时间（epoch 毫秒，或为 null），以及根状态由谁报告（`terminal`、某个来源，或为 null） | 替换全部五个字段 |
| `suspended` | `{suspended}`：该状态所属的程序是否[停在 shell 后面](#状态) | 设置 `suspended` |
| `progress` | `{state, percent?, raw}`：程序所说的进度，见[进度](#进度) | 设置 `progress`；`raw` 为空时设为 null |
| `turn` | `{turn, state}`：回合结束后的回合计数，以及结束时的状态词 | 设置 `turn` |
| `title` | `{title}` | 设置 `title` |
| `names` | `{agent, short, given, tab?, workspace?, folder, cwd}`：它现在叫什么，参见[名称](#名称) | 替换 `names` |
| `labels` | `{labels}`：当前的全部标签；当终端新匹配你的过滤条件时，还会附带 `record`（完整的 `Terminal`） | 替换 `labels`；带有 `record` 时添加该记录；使用标签过滤器时，不再匹配的终端会离开你的视图（你仍会收到此事件） |
| `size` | `{cols, rows}` | 同时设置两者 |
| `machine` | 仅在指定 `machines: true` 时：机器的完整记录，或 `{name, id, removed: true}` | 按 `id` 替换或添加该记录，或将其移除 |
| `foreground` | `{pid, name, argv, cwd}`，或为 null：当前在其中运行的进程（前台进程组组长）及其目录；大约每秒读取两次 | 设置 `foreground` |
| `agent` | `{kind, pid, started_ms, group, conversation}`，或为 null：占用该终端的智能体，是[智能体](Agents-zh-CN)中列出的一种。Windows 上没有 `group`；在钩子报告之前，`conversation` 为 null。前台换成其他程序时立即变为 null，并先于 `foreground` 发送 | 设置 `agent` |
| `effect` | 程序对用户机器所做的事情，仅在 `effects: true` 时发送，参见[效果](#效果) | 无需操作：没有记录发生变化 |

在 Linux 上，如果 core 能识别进程但无权访问其工作目录，只要终端最近的 OSC 7 目录报告指向本机的一个绝对路径，core 就会采用该路径。这只是终端提供的提示；只要能读取到操作系统目录，后者始终优先。

本 core 添加的其他机器上的终端也在同一事件流中，按本地视角寻址（`rohan/t7`），并沿用相同的顺序和过滤条件（`terminal`、`children_of`、标签）。当某台机器的连接恢复时，期间发生变化的终端会再次以 `created` 到达（替换原记录），消失的终端则以 `removed` 到达；忘记或暂停该机器会移除其终端。

`run --keep` 或 `terminal.keep {terminal, keep: true}` 会让丢失的终端在没有程序的情况下保持存活，直到它能在最后观测到的目录中恢复（随后依次回退到启动目录、主目录）：优先使用其继续命令（由程序通过 OSC 7577 报告，或通过 `terminal.resume` 设置），否则使用本机的 shell。原始命令绝不会被重新运行。丢失会以对应的原因关闭现有的附着流；等待 `restarted` 后再重新附着。带退出码的退出与显式终止仍为终态。唯一的例外：系统结束所有程序时，像 zsh 这样会捕获挂断信号的 shell 会在 core 得到通知之前以错误码退出。只要 core 知道系统正在关机，这样的终端即为丢失（`host_shutdown`），并在下次启动时恢复，无论 core 自身还会运行多久。在 Linux 上，当保留终端以错误码退出或被信号终止时，core 会询问 systemd：系统是否正在关机，或 core 所属的用户管理器是否正在结束？因此 `finished` 或 `lost` 事件会稍晚到达，最多晚一秒。在 Linux 上，退出码 0 仍为终态。Windows 和 macOS 会自行告知 core。如果 core 不知道有关机，则由时间决定：保留终端以错误码退出后 5 秒内 core 收到 SIGTERM，该终端同样为丢失。对于保留终端，无退出码的信号终止属于丢失（`signaled`）；非保留终端的行为不变。Windows 不报告信号，因此 `signaled` 在该平台从不触发：原生终止通常会报告退出码。若替代程序被关机信号终止，它会再次进入丢失状态，而不会关闭其记录。连续失败会按 1.5、3、6、12、30 秒退避，之后永久保持 60 秒；存活至少 10 秒的程序会重置该延迟。恢复会在每个操作系统上经过一段宽限延迟后执行，但在 core 停止/重启期间，或已知系统正在关机时不会执行。恢复期间，send/keys/interrupt/attach 会返回 `unavailable`："lost, waiting for its new shell"；请在 `restarted` 后重试。服务器停止会暂存保留终端；下次 core 启动时会以同样的方式恢复它们。客户端也可以自己决定这一切：参阅[手动恢复](#手动恢复)。等待操作在 `lost` 时会像在 `finished` 时一样结束：它们跟踪的是程序，而不是保留记录。

`terminal.resume {terminal, argv, cwd?, how?, pid?, key?}` 从外部设置继续命令，适用于由钩子或客户端得知应重新启动什么的智能体。它返回终端记录，其中不显示该命令。此时不会启动任何程序。

- `argv` 是程序及其参数，按原样运行。`null` 会忘记该命令，包括程序自己报告的命令。带有 `pid` 时，只有该进程仍在该终端中运行才会忘记，否则返回 `invalid_params`：那时下一个智能体可能已经设置了自己的命令。
- `how: "shell"`（默认）启动一个 shell 并在其中运行该命令，命令结束后 shell 仍在。`"direct"` 直接启动程序本身：程序结束，终端也随之结束。
- 指定 `pid`（该终端中的一个进程）时，该进程结束 2 秒后命令即被忘记；如果此时前台已是另一个程序，则立即忘记。因此已关闭的智能体不会再次启动，下一个智能体也不会带着它的选项启动。
- 指定 `key`（1 到 256 字节，由客户端自行定义，例如 `claude/<conversation>`）时，它是带有该键的唯一命令：原先带有该键的终端会在同一步中失去它。因此一个对话只会恢复一次。
- 未指定 `cwd` 时，在 `pid` 所在的目录启动，否则在终端最后所在的目录启动。如果恢复时该目录已不存在，则不会用其他程序代替：终端保留屏幕和命令并等待，其记录带有 `waiting: true` 和 `missing_folder`。目录恢复后，core 会立即启动该命令。带有 `cwd` 或 `argv` 的 `terminal.recover` 可以提前启动它。
- 以最后一次为准：之后的 OSC 7577 报告会替换它，它也会替换之前的报告。清除报告不会移除为另一个 `pid` 设置的命令。
- `argv` 和 `cwd` 遵循 OSC 7577 的规则：1 到 64 个参数，合计不超过 8192 字节；程序用名称或绝对路径表示；目录为绝对路径；不含控制字符。其他情况返回 `invalid_params`。
- 仅在恢复保留终端时使用。在 core 重启后仍存活的程序不会再次启动。恢复后 10 秒内又丢失的命令会被忘记，除非终端随后等待 `terminal.recover`。终止和退出也会忘记它。
- 以 root 运行的 core，或状态目录可被他人访问的 core，不保存命令，并返回 `unavailable`。`hello` 和 `server.status` 中的 `resume_commands` 会事先说明：此时为 false，Windows 上提升权限的 core 也为 false。

初始启动超时时，该终端仍保持被占位状态，原因为 `reason: "spawn_pending"`；在 holder 应答之前，输入与附着均不可用。它可能已经在运行，因此 core 不会凭猜测清除占位或启动另一个程序。显式终止会取消该占位；重启 core 会与 holder 重新对账。延迟到达的启动失败会清除占位：若启用了保留则重试，若已关闭保留则结束终端。

已结束终端上的 `reason`：`exited`、`killed`、`server_stop`、`host_shutdown`、`holder_lost`、`stopped_by_restart`。存活的保留记录在等待新 shell 期间也可能带有 `reason: "signaled"`，或 `"parked"`。`seq` 按顺序每条事件递增一。`heartbeat` 每 15 s 到达一次，携带当前 `seq`（当队列中没有发给你的事件时）。落后的订阅者会收到 `missed` 及一份新快照：丢弃 `seq` 不大于该快照的所有事件。`seq` 会随每个 core 进程重新计数；重连后需获取新的快照。

### 效果

响铃、通知和剪贴板写入都在原始数据流中，因此只有该终端的查看者会注意到它们，而两个查看者会注意到两次。使用 `effects: true` 时，`events.subscribe` 还会以事件的形式告知它们，无论是否有人附着：

```
{"jsonrpc":"2.0","method":"event","params":{"seq":45,"type":"effect","terminal":"t7","data":{"kind":"bell"}}}
```

| `data` | 程序输出了什么 |
|---|---|
| `{kind: "bell"}` | BEL |
| `{kind: "notify", title?, body}` | 带文本的 OSC 9，或 OSC 777 |
| `{kind: "clipboard", data}` | 写入剪贴板的 OSC 52；`data` 为 base64，最多 1 MiB |
| `{kind: "clipboard", too_big: true}` | 同上，但内容超过该上限 |

- 一个效果就是一个事件，带有一个 `seq`，对所有订阅者都相同。它在该终端的其他事件中处于正确的位置：排在程序此前输出的内容之后。对于 core 一次读到的输出，`title` 和 `progress` 排在所有 `status` 之后，在它们之后输出的效果也是如此。如果响铃前后各有一个标题，响铃会排在两者之后。
- 由哪个客户端采取行动，由客户端决定。core 不显示任何内容，也没有自己的剪贴板。
- 效果只在发生时告知。它们绝不会出现在快照中，不会在 `missed` 之后补发，也不会因 core 在计划重启或崩溃后重新读取输出而再次告知。
- core 对每个终端每秒最多告知 10 个效果，其余的会被丢弃。
- `effects` 只会增加你收到的内容，不会缩小范围。终端过滤器对它同样有效；仅指定文档或主题不会关闭它。
- [其他机器](Machines-zh-CN)的效果也会到达。只有当本机有客户端请求时，机器才会发送它们；如果客户端指定了终端，则只发送这些终端的效果。上述上限对它们同样有效，core 会丢弃不属于这些种类和大小的内容。
- 查看者收到的内容不变：原始数据流中仍包含全部内容。
- 不会告知的内容：进度（OSC 9;4）、Kitty 通知（OSC 99，Ghostty 的终端库不报告它）、读取剪贴板的请求、对 X 选区的写入，以及清空剪贴板的写入。`terminal.read` 滚动全屏程序期间的响铃也不会告知。

剪贴板中可能有机密。每个以 `effects: true` 订阅的客户端都能看到被复制的内容。

在 shell 中：`apc events --effects`。

## 手动恢复

按自己的规则恢复终端的客户端可以从 core 手中接管：

- 使用带 `keep: true, recovery: "manual"` 的 `terminal.run`，或对正在运行的终端使用 `terminal.keep {terminal, recovery: "manual"}`。默认值为 `"auto"`：core 自行重新启动终端，如[上文](#事件)所述。
- 凡是 `auto` 会重新启动的丢失，`manual` 终端都会等待。其记录带有 `waiting: true`，没有 `pid`，但名称、标签、屏幕和继续命令都还在。没有任何进程属于它。core 重启后它继续等待。只有 `terminal.recover` 会启动它。
- 等待期间，`terminal.read` 显示它最后的屏幕。如果该屏幕是在程序运行期间保存的（例如断电之后），`complete` 为 false：最后的输出可能缺失。send、keys、attach 等调用返回 `unavailable`："waits for terminal.recover"。等待操作会立即结束。终止和 `terminal.rm` 会结束这种等待。
- 对正在等待的终端设置 `recovery: "auto"`，core 会立即启动它，但 `terminal.park` 之后除外。

`terminal.recover {terminal, argv?, line?, cwd?, env?, screen?}` 启动一个正在等待的终端，并在程序运行后返回其记录。

| 参数 | 省略时 |
|---|---|
| `argv`，或由该机器的 shell 运行的 `line` | 继续命令，否则为 shell |
| `cwd`：绝对路径，按给定值使用 | 最后所在的目录，然后是启动目录，然后是主目录 |
| `env`：添加到运行时设置的变量之上，之后的恢复也会使用 | 运行时设置的变量 |
| `screen`：true 将旧屏幕放在上方，false 不显示 | 配置中的 `restore_screen` |

- `cwd` 不存在时，或者未指定 `cwd` 和 `argv` 而恢复命令的目录不存在时，以 `spawn_failed` 和 `data.cause: "no_folder"` 失败。在此之后，以及在其他任何 `spawn_failed` 之后，终端保持不变并继续等待。
- 一次只能有一个：如果终端已有程序、正在启动，或由 core 启动，调用会得到 `refused`。如果在调用期间另一个调用启动了它，即使那个程序已经再次结束，也同样如此。两次调用绝不会启动两个程序。如果中途崩溃，终端要么拥有该程序，要么重新等待。
- holder 未及时应答时，错误带有 `data.started: "unknown"`。在 holder 说明结果之前，终端不处于等待状态。
- 使用 `argv` 或 `line` 时，由 `terminal.resume` 设置的命令会留待下次使用。程序自己报告的命令则不会保留。

`terminal.park {terminals: [...]}` 结束这些保留终端的程序，方式与 `server.stop` 对全部终端的方式相同：先请求，一秒后强制。它返回这些终端的记录。无论程序的退出码是什么，它们都会等待，并带有 `reason: "parked"`。`manual` 终端等待 `terminal.recover`；`auto` 终端在 core 下次启动时也会恢复。如果其中一个未被保留或正在启动，调用会得到 `refused`，并且不会触及任何终端。已经失去程序的终端也会被暂存。一次调用中的终端必须位于同一台机器上。如果 core 在此期间崩溃，下一个 core 会完成这项工作。在 Windows 上不会先请求程序：与 `server.stop` 一样，程序会立即结束。

`terminal.keep {terminal, outlive_parent: true}` 让正在运行的终端在其父终端的程序结束后继续运行，父终端位于另一台机器上时也是如此。`false` 会再次将它与父终端绑定。这与 `keep` 和 `recovery` 无关，反之亦然：调用中省略的内容保持不变。记录中的 `die_with_parent` 会显示它。已经结束的父终端不会再结束任何终端。已经在随父终端结束的终端无法挽救：返回 `refused`。

`manual` 终端在暂存和 `server.stop` 之后仍保留其继续命令，即使程序因被要求结束而清除了它。

以上全部适用于 `box/t7`。

## 机器

`machine.list` 为每台机器给出一条记录：`machine.add` 保存的内容、链路的状况（`state`、`since_ms`、`why`），以及你的网络中的设备的访问权限。

`facts` 说明客户端从别处使用该机器时必须知道的内容：`os`、`arch`、`user`、`home`、`shell`（未指定程序的终端所启动的程序）和 `config_home`。它们是最近一次连接时的值。`hello` 和 `server.status` 会给出你所连接的 core 的同样内容。

`events.subscribe {machines: true}` 可跟踪这些记录。快照以及 `missed` 中的快照会带有 `machines`，即与 `machine.list` 相同的记录。之后，每当有机器被添加、任一字段变更或被移除，就会到达一条 `machine` 事件。该事件没有 `terminal`。此选项是对其他订阅内容的补充，不会缩小范围。

`machine.disconnect {machine}` 会暂停一台机器：core 关闭到它的链路，并且不再拨号，重启后也是如此。`machine.connect` 结束暂停并拨号。

- 记录会保留，状态为 `disconnected`。仍可将其重命名或移除。
- 它的终端以 `removed` 事件离开。查看端收到带有 `{"reason":"disconnected"}` 的 CLOSE。正在等待它的调用以及之后的调用都会以 `unavailable` 失败。远端的程序会继续运行。
- 网络设备仍是成员，密钥和访问权限不变。它向本 core 打开的链路属于它自己，会保留。
- 无法保存的暂停会返回错误，并且不做任何更改。

`machine.update {machine}` 将本 core 的 apc 复制到一台 SSH 机器，在那里重启 core，并在该 core 以此版本应答 hello 之后返回 `{machine, version}`。远端的程序会继续运行。

- 期间，记录中会有 `updating`：`checking`、`downloading`（仅当操作系统或 CPU 不同时）、带有 `percent` 的 `copying`，然后是 `restarting`。调用结束后它就会消失，出错时也一样。
- 调用方离开后它会继续。对同一目标的第二次更新会以 `busy` 失败。
- 它不会向任何人提问：`needs_login` 表示需要有人先登录。
- 链路中断时，复制会从中断处继续。一次尝试在 60 秒内没有传送任何字节就会结束。连续 5 次尝试没有进展，或超过一小时，就会放弃。向 Windows 复制时一次传完。
- 副本在使用前会在那里校验：使用 SHA-256；没有工具能计算它时，使用 `cksum`。
- `refused`：那里名为 apc 的是另一个程序，或期间被另一个程序取代、那里的版本更新、机器已暂停，或本机的 apc 在 core 启动后已被替换（请先运行 `apc server restart`）。
- `unavailable`：那里的 apc 已被替换，但其 core 没有恢复。消息会说明原因。

只有本 core 自己的客户端才能更新、暂停或取消暂停机器，以及跟踪机器。拨入的 core 或你的网络中的设备会收到 `denied`。

无论是否已加入网络，`network.status` 都带有 `login_configured`：本 core 的配置中是否设置了 `cloud_url`，即 `network.login.start` 能否在不提供地址的情况下使用。它不会给出该地址，也不会向其发出请求。无法读取配置时同样为 false。

## 进程

`terminal.processes {terminal}` 列出一个存活终端的全部进程。它只在调用时读取，没有对应的事件。终端记录中的 `foreground` 只是前台程序的组长。

```
{"processes":[{"pid":812,"parent":640,"group":812,"foreground":false,"name":"zsh","argv0":"-zsh","argv":["-zsh"],"cwd":"/srv/app","started_ms":1767000000000}],"complete":true}
```

- 在 Unix 上，列出的是该终端会话中的进程，以及已离开会话但环境中仍带有其标记的进程和它们启动的进程。在 Windows 上，列出的是其作业中的进程，以及已离开作业但带有标记的进程。其他终端的进程绝不会列出。
- macOS 会隐藏系统自带程序（`/bin/sh`、`/bin/sleep`）的环境。这类程序离开会话后，只有当启动它的带标记进程仍在运行时才会列出。
- 拥有终端的进程组中，每个进程的 `foreground` 都为 true。Windows 没有进程组：`group` 会省略，只有位于前台的那一个程序的 `foreground` 为 true：即 shell 最近启动的程序，仅用来启动它的其他 shell 和 `cmd /c` 不算。
- `argv` 包含全部参数，包括第一个参数和空参数。非 UTF-8 的字节会变为 U+FFFD。只有当第一个参数不只是可执行文件名时，才会有 `argv0`。
- `command_line` 是 Windows 上的原始文本。Unix 没有此字段。
- `started_ms` 与 `pid` 一起使用，可以区分某个进程和后来使用同一编号的进程。
- 操作系统拒绝提供的内容会省略，例如其他账户的程序所在的目录。
- 列表按 `pid` 排序，最多 512 个进程。如果还有更多进程，或者无法读取某个已列出进程的信息或前台信息，`complete` 为 false。

已结束的终端会返回 `finished` 错误。对于另一台机器上的终端，由那台机器应答。core 不判断哪个进程是智能体。

## SSH 代理

`ssh_agent.register {path}` 将 `path` 处的 SSH 代理借给本会话的程序使用，直到发送该调用的连接结束。`apc connect` 在带有 `SSH_AUTH_SOCK` 的 SSH 登录中运行时会自动发送它，因此使用 `ssh box apc connect` 的客户端无需做任何事。

- `path` 是一个绝对路径，指向属于 core 所在用户的套接字，途中不能经过其他用户的目录。否则返回 `invalid_params`。
- 只有本地客户端可以调用。拨入的 core 和网络设备会得到 `denied`。
- 它返回 `{path, used}`。`path` 是程序得到的 `SSH_AUTH_SOCK`。代理不接受连接时 `used` 为 false：core 会在下次选择时再试。
- 使用最新且仍然存在的代理。它的连接结束后，使用次新的，然后是 core 启动时自带的代理。一个都不剩时，`path` 会消失。
- core 在注册代理时、正在使用的代理结束时以及启动程序时选择。程序和应答都不会等待后续检查：紧接着以及每 30 秒，core 会查看代理是否在一秒内挂断；转发的代理背后已经没有东西时就会这样。此时 core 会使用下一个不会挂断的代理。如果全都挂断，则继续使用最新的那个：它可能会恢复。
- 在 Windows 上，或者其他用户可以进入 core 套接字所在的目录时，返回 `unavailable`。

参阅[机器](Machines-zh-CN#在远端使用你的-ssh-密钥)和[安全](Security-zh-CN#转发的-ssh-代理)。

## 文档

`doc.get {name, on?}` 读取不透明的 JSON 及其版本号。未写入过的名称会返回 `{value: null, version: 0}`。`doc.set {name, value, version, on?}` 仅在版本号匹配时写入，并返回新版本号。过期的写入会以 `conflict` 类型失败，并在消息中附带当前版本号；重试前请重新读取。写入 null 会删除值但保留版本号，使旧的写入方无法在无人察觉的情况下重新创建它。两种回答以及 `hello` 都带有 `now_ms`，即保存该文档的 core 的时钟：文档中的时间请使用它，因为两台机器的时钟并不一致。

`doc.list {prefix?, on?}` 返回 `{docs: [{name, version}]}`：名称以 `prefix` 开头的文档，按名称排序，不含已删除的文档。

名称为 1 到 128 个 `a-z 0-9 - _ .` 字符，以字母或数字开头。每个值的序列化 JSON 上限为 1 MiB。文档会以原子方式持久化在 core 状态中的 `docs.json` 里，在重启与交接后保留，并在清空该状态时消失。core 从不解释其内容。这些方法仅通过 API 提供，没有 CLI 子命令。

每次保存都会先把更改之前的文档写入 `docs.json.bak`。如果写入失败，保存也会失败。首次保存之前以及丢失之后，没有可保留的内容。core 启动时会读回文档，`server.status` 中的 `documents` 说明结果如何。不是 `ok` 时，`documents_why` 会给出供人阅读的原因。

| `documents` | 发生了什么 | 你会看到什么 |
|---|---|---|
| `ok` | 文件完好，或从未保存过任何内容 | 保存时的文档 |
| `recovered` | 文件损坏或丢失，但备份完好 | 最后一次更改之前的文档 |
| `lost` | 文件损坏，备份也损坏或不存在 | 没有文档 |
| `unreadable` | 文件存在但读取失败，例如没有访问权限 | 在能够读取之前什么都没有 |

- 损坏的文件绝不会被删除。它会被另存为 `docs.json.bad`，损坏的备份会被另存为 `docs.json.bak.bad`，`documents_why` 会列出它们。之后再出现的损坏文件会取代它们。
- 使用的备份会立即重新成为 `docs.json`。
- `recovered` 和 `lost` 会一直保留，直到保存过文档后 core 再次启动。
- 它们只说明本 core 自己的文档。其他机器的文档状态只在那台机器自己的 `server.status` 中。
- 处于 `unreadable` 时，`doc.get`、`doc.list` 和 `doc.set`（包括临时文档）会以 `unavailable` 失败，core 不会更改任何文件。每次执行这些调用或 `server.status` 时，它都会重新检查。一旦能够读取，文档订阅者会收到 `missed`。
- 如果 core 运行期间 `docs.json` 变得无法读取，保存同样会以 `unavailable` 失败。
- 对于不存在的名称，`doc.get` 会返回版本 0，文档丢失之后也是如此。因此在把它当作首次启动之前，请先查看 `documents`。

`doc.set` 带 `ephemeral: true` 时，文档只保存在 core 的内存中，用于不得写入磁盘的内容，例如访问令牌。

- 它绝不会出现在 `docs.json` 中。core 停止或重启后它就会消失，版本号重新从 0 开始。
- 只有本 core 自己的客户端可以使用它。其他机器读取或写入时会得到 `denied`，在 `doc.list` 中看不到它，也收不到关于它的事件。
- `doc.list` 和快照中的 `docs` 会将其标记为 `ephemeral: true`。
- 一个名称要么是已保存的，要么是临时的，即使其值已被删除也是如此。以另一种方式写入会返回 `conflict`。

未过滤的事件订阅者会收到如下形式的变更：

```
{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"apollo-app","version":2}}}
```

doc 事件上没有 `terminal` 字段。来自已添加机器的变更会在同一事件流中到达，并带有 `machine: "rohan"`（本 core 对该机器的命名）。终端、父级与标签过滤器会排除 doc 事件。订阅也可以指定所需的文档——`docs: ["name", "prefix*"]`，其中以 `*` 结尾的名称表示前缀——并接收对应变更；与其他维度一样，指定名称会缩小范围。仅指定文档时，初始快照和每次 `missed` 快照中的终端列表均为空。同时指定文档与终端过滤器时，会同时接收两类事件。该事件不携带值；请调用 `doc.get` 读取，读取其他机器上的文档时需使用 `on`。

先订阅，再读取。订阅、重连、收到 `missed` 通知或远端机器重连后，都应读取文档：断连期间的变更不会重放。`events.subscribe` 的回复和每个 `missed` 都带有 `docs: [{name, version}]`，列出订阅者指定的本机文档，因此只需读取有变更的文档。指定了但不在列表中的文档已被删除或从未写入。其他机器上的文档不在其中。远端流的 `missed`，以及每次成功建立其事件订阅（包括首次连接），都会使用本地序号在本地以 `missed` 的形式上报给未过滤的订阅者和文档订阅者。收到后请重新获取所有关注机器上的文档。

## 主题

主题是一个客户端此刻告诉其他客户端的事情，例如“此窗格获得了焦点”。`events.emit {topic, data?}` 发送主题并返回 `{seq}`，即它在所有事件中的位置：

```
{"jsonrpc":"2.0","method":"event","params":{"seq":44,"type":"topic","data":{"topic":"tui.focus","data":{"pane":3}}}}
```

- 只有指定了它的订阅者才会收到：在 `events.subscribe` 中使用 `topics: ["tui.focus", "tui.*"]`，`*` 的规则与 `docs` 相同。接收其他所有事件的订阅者不会收到主题。
- 指定主题会缩小范围，与指定文档相同：仅指定主题时，不会收到终端和文档。
- 主题名称遵循文档名称的规则。`data` 为任意 JSON，最大 64 KiB。
- 不会保存任何内容。落后的订阅者会收到 `missed`，丢失的主题不会补发。不能丢失的内容应放在文档中。
- 主题只在本 core 自己的客户端之间传递，不会传给其他机器。其他机器发送或订阅主题时会得到 `denied`。

`doc.set` 接受 `emit: [{topic, data}]`。这些主题紧跟在文档自身的事件之后，且仅在写入成功时发送。因此不会有人在新布局之前看到“标签页已移动”。

在 shell 中：`apc emit tui.focus '{"pane":3}'` 和 `apc events --topic 'tui.*'`。

## 状态

终端的状态就是其程序通过 OSC 7501，即程序状态协议（`idle`、`working`、`done`、`blocked`、`error` 等），或其钩子通过 `terminal.report` 所报告的内容，原样存储。如果[智能体](Agents-zh-CN#正在运行哪个智能体)两者都不使用，core 会读取屏幕，并自己添加一个弱报告；此时 `status_by` 为 `apollo.core-screen`，`reported` 仍为 false。其他两者都不使用的程序没有状态。

shell 回到前台时，其中的程序已经结束，状态随之消失。如果程序已不存在，而另一个程序紧接着启动（`agent; make`），状态同样会消失。但仅被挂起（Ctrl+Z）的程序会保留其状态、记录和继续命令，终端记录中会有 `suspended: true`。以下情况会结束挂起：

- 它回到前台（`fg`）：状态与之前相同；
- 它结束，或转到后台继续运行：状态消失；
- 前台的另一个程序报告了状态：后者取而代之。core 只记住一个程序：新程序结束后，即使前一个仍处于停止状态，也没有状态。

挂起的程序的状态只是一份记忆：此时读取输入的是 shell。因此，在该程序重新运行之前：

- `terminal.send` 和 `terminal.interrupt` 返回 `refused`，不输入任何内容。core 会在输入前再确认一次。
- 如果它在文本与其 Enter 之间被挂起或结束，则不会按下 Enter：`refused` 会说明这一点。文本可能未发送地留在它的输入框或 shell 提示符处。如果在此期间丢失了 holder，则返回 `unavailable`。
- 无法排除用户恰好在 core 输入的同一瞬间所做的操作。
- `force` 仍会发送，由 shell 接收：不带标签，返回 `status: null` 和 `started: false`，并且不算作发给智能体的消息。
- 关于其子终端的通知会等待，在它重新运行时送达，计划内的 core 重启之后也是如此。
- 对其回合的等待会继续。
- `terminal.keys`、`terminal.write` 以及用户在查看端中输入的内容会交给 shell。

向有状态的终端发送的内容，是给调用到达时位于前台的程序的。发送可能需要等待，例如等待用户的草稿。如果到那时或在按下 Enter 之前，前台已是另一个程序或 shell，则返回 `refused`，不再输入任何内容。

状态完全未知、连[猜测](Agents-zh-CN#正在运行哪个智能体)都没有的程序不是智能体：发送的内容照常到达其 shell。Windows 没有挂起的程序。

`terminal.report {terminal, state, id?, app?, title?, message?, kind?, progress?, source?, seq?, weak?}` 等同于在终端中输出该报告：回合、等待、给父终端的通知和事件都由此产生。它返回 `{applied, terminal}`：是否有变更，以及终端记录。

- `state` 为 `working`、`idle`、`done`、`blocked`、`error` 或 `clear`。
- 不带 `id` 时，报告针对程序本身。带 `id`（`build/test`）时，针对多项工作中的一项。`clear` 移除该记录及其下级记录；不带 `id` 时移除全部记录。
- `kind`（`permission`、`question`、`auth`）仅在 blocked 时有效。`progress`（0 到 100）仅在 working 或 blocked 时有效。
- 限制与 OSC 7501 相同：`app` 32 字节，`title` 192 字节，`message` 2048 字节，均为单行。超出限制的报告会以 `invalid_params` 拒绝。
- 每次报告都会替换整条记录，未给出的字段会消失。
- 已附着的查看端不会收到其字节，而是在事件和下一次重绘中看到它。

多个报告方可以共用一个终端。以下字段均为可选。不使用它们时，报告的效果与程序自己输出的完全相同。

- `source` 说明由谁报告：1 到 64 个 `a-z 0-9 - _ .` 字符，但不能是 `terminal`。终端的 `status_by` 是其根状态的来源；程序自己的报告以及不带来源的报告为 `terminal`。没有状态时为 null。
- `seq` 为同一来源的报告排序。`seq` 不大于该来源上一次报告的，不会改变任何内容。被拒绝的弱报告也计入其中。
- `weak: true` 用于猜测，例如从屏幕读出的状态。对于什么也不报告的[智能体](Agents-zh-CN#正在运行哪个智能体)，core 自己会以 `apollo.core-screen` 报告这种猜测。只要它要替换的记录来自程序或非弱报告，它就不会改变任何内容。
- 带 `source` 的 `clear` 只移除最后由该来源报告的记录。

没有变更时，返回 `applied: false`。程序结束或 shell 回到前台时，来源和 `seq` 会随状态一起被忘记。

### 进度

程序可以用 OSC 9;4 说明自己的进度，即终端标签页或任务栏中的进度条。终端的 `progress` 是它最后一次发送的内容：`{state, percent?, raw}`。

- `state` 为 `normal`、`error`、`indeterminate`、`paused`，或在程序撤回进度（`OSC 9;4;0`）时为 `none`。
- 对于 `normal`、`error` 和 `paused`，程序发送了 0 到 100 的数字时才有 `percent`。
- `raw` 是它在 `9;` 之后发送的内容，例如 `4;1;40` 或 `4;1;-1`：最多 32 个普通字符。
- 以下情况 `progress` 为 null：程序什么都没发送或重置了终端；程序已结束；shell 或另一个程序位于前台，包括程序被挂起时。
- 它不是状态。读取[智能体](Agents-zh-CN#正在运行哪个智能体)屏幕的规则可以参考它；除此之外，core 不会由此得出任何结论。状态报告中的 `progress` 与它无关。
- 记录始终是最新的。每个终端每秒最多发送五次事件，最后的值一定会发送，除非程序先结束。表示 null 的事件带有 `state: "none"` 和空的 `raw`。
- 计划内的 core 重启会保留它。崩溃之后，以该终端的 holder 所保留的输出为准，否则为 null。

# 架构

<p align="center">
  <a href="../architecture.md">English</a> ·
  <a href="architecture.md">简体中文</a>
</p>

purr 是一组基础件的库。它覆盖四件事：调用模型、描述并执行工具、限制工具能接触什么、
提供可复用的说明。

它没有循环、没有守护进程、没有存储、也没有会话。对话归应用所有，什么时候调模型、
什么时候跑工具，由应用决定。purr 提供类型与 seam，应用不必自己发明一套协议。

## 模块

```text
error        一种错误形状，带一个指向请求具体位置的坐标
message      Message · Content · Part · ToolCall · ToolResult · Arguments
             ToolName · ToolDefinition
inference    ModelRef · Capabilities · Limits · Mode · Output
             ModelRequest · GenerateResponse · StreamEvent
             EmbedRequest · EmbedResponse
             Question · Verdict · DecisionRequest · DecisionResponse
             ProviderOptions · Options
             Usage · Outcome · Money
             Generator · Embedder · Decider · Stream · Provider
sandbox      Confine · Enforcement · ExecOptions · SessionExit
             SessionSpec · Resources · Files · NetPolicy · EnvPolicy
             SessionManager · Session
             Backend · Sandbox
tool         Tool · ToolMeta · Registry · Binding · FileTree
             Capability · CapSet · CapView · Allow · Kind
skill        Skill · SkillName · SkillMeta · SkillIndex
```

依赖只有一个方向：

```text
error ← message ← inference ← tool
             ↖        sandbox ←┘
              ↖       skill  ←┘
```

除了应用自己的代码，没有东西依赖 `tool`，所以它下面的每一层都能脱离它使用。一个只嵌入
文本的程序不需要注册表。

## 类型放哪

### 声明式类型放 `message`，可执行代码放 `tool`

`ToolDefinition` 和 `ToolName` 放在 `message` 里。定义不是消息，但两者都是模型读的输入。
放在这里还避免了一个循环依赖：`inference` 需要 `ToolDefinition`，而工具可能会调模型，
如果从 `tool` 里指名它，两个模块就会互相依赖。

## 依赖只向下

`inference` 指名模型调用，但不知道谁在调。`sandbox` 指名边界，但不知道工具是什么。
`skill` 指名说明，但不知道自己从哪里挂载。

下层一旦调用上层，上层就无法再被替换。

## 不包含什么

**循环。** 允许几轮、工具调用是否并行、什么时候停，都是应用的策略。用 `ModelRequest`、
`GenerateResponse`、`ToolResult` 拼出循环只需要几十行。

**存储。** purr 什么都不留。对话放在哪里由调用方决定。

**会话与权限。** 这里没有 tenant、principal、envelope、budget。需要它们的应用自己搭。

**供应商客户端。** 驱动的变化速度比这个 crate 应该承受的快。`inference` 只定义 trait；
像 `purr-openai` 这样的驱动放在独立 crate 里，依赖这一个。

## 技能

一个技能是一个目录，入口固定为 `SKILL.md`，这是公开的 Agent Skills 规范定义的形状。purr 只带
目录条目——`name`、`description`、`directory`，以及可选的 `license`、`compatibility`、
`metadata`——并算出调用方需要的两个路径：`entry()`，以及取同目录资源的 `resource(relative)`。

它不解析、也不读取 `SKILL.md`。解析 frontmatter 会让这个 crate 依赖 YAML 去重读扫描方已经读过的
文件；读字节是文件树的事，走同一个边界。渐进披露的第一级，就是目录条目的全部。

## 依赖

`serde` 与 `serde_json`：凡是要传输的形状都得能编码，而 `ToolArguments` 要保留模型发来的字节。
`async-trait`：在固定的工具链上，trait 里的 `async fn` 不是对象安全的，而 `Provider` 必须持有
`dyn Generator`；替代方案是在每个驱动里手写 `Pin<Box<dyn Future>>`。`tokio` 只是开发依赖，用于
`#[tokio::test]`。其余的依赖都不存在，这是刻意的。

**`utils` 模块。** 不存在这个模块。没有判断什么该放进去的标准，也就什么都挡不住。小工具
跟着它服务的类型走。

## 错误

一个 `Error` 类型，四个字段：

- `kind`：程序分支判断的依据，封闭集合，看板可以按它分组
- `field`：指向请求中具体位置的点分路径，调用方据此定位
- `message`：给人读的
- `retry_after_millis`：失败自带延迟时，调用方应当等待的毫秒数。调用方读一个字段，而不
  是从 `message` 里解析数字。

模型必须读到的失败是带 `is_error` 的 `ToolResult`。那段文字就是恢复信息，模型读的是内容，
不是状态码。

## 沙箱

边界有四个互相独立的维度：文件、网络、环境、资源。一条有序的阶梯表达不了"写 `/srv`、
无网络、只有这几个变量"，而这才是部署真正需要的形状。

seam 是**进程会话**，不是一次性调用：后端实现"启动、按游标读、写、发信号、等待"，一次性执行
是调用方对一个会话做的事。

一个机制是工厂（`Backend`），为某一个边界打开一个**会话管理器**——因为后端实例带着它的边界被
构造，所以调用无法要求比它更宽。管理器持有一个边界以及其中的会话，并且放在 `Arc` 里，因为句柄
是共享的。`Session::collect` 是一次性执行的视角：读到结尾、等退出、关掉。它由 trait
提供，而不是每个后端各写一遍，因为那段循环只用到会话自己的方法，而写错的方式只有两种——句柄一直
不关、游标一直不前进——不提供的话，每个后端都要重犯一次。

一个 `Session` 拥有一个进程：它的输出游标、它的退出、以及结束它的句柄。`SessionManager` 是调用方
自己的句柄：调用方打开它、持有它，边界用完时由调用方关掉。目前还没有面向工具的视角——没有一
个只提供"启动"的收窄句柄——因为这种收窄属于能力设计的一部分，而那个设计还没定，所以工具现在根本
碰不到进程。

一个后端实例服务一个边界，并声明它实际能enforce什么。调用方在打开任何东西之前，先拿边界去比对
这个声明，所以机制守不住的边界会被当场拒绝，而不是在背后降级：一条被悄悄忽略的策略，看起来和
一条被执行的策略完全一样。

## 工具

工具声明它需要的能力，并且只拿到这些。机制是类型而不是检查：交给工具的绑定会被收窄到它
声明过的种类，所以没声明过的能力在它的视野里根本不存在——`None`，或者一个指出缺口的错误，
而不是一个碰巧被装配在旁边的值。

一共三种：文件树、技能索引、模型。进程能力目前是故意缺席的，因为能力的形状正在重新设计：它会在
干净的基础上回来，而不是留一个背后什么都没有的槽位，所以"工具跑命令"是被推迟，而不是被否定。
声明了某种能力而调用方没有提供时，工具会在运行之前被按名字拒绝，而不是拿到一个空槽然后表现得
像"这个能力本来就是空的"。

执行工具是应用的事。`Registry` 只是省掉一套重复的查找，并不意味着 purr 要跑什么东西。

## 稳定性

早期。模块名与形状仍可能变动，在单个 crate 里移动类型只是重新导出。最不容易变的是
seam：一次模型调用、一次工具调用、一个边界。

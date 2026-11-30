# 架构

<p align="center">
  <a href="../architecture.md">English</a> ·
  <a href="architecture.md">简体中文</a>
</p>

purr 是一个 SDK，给那些自己组装 agent 的应用用。它覆盖四件事：调用模型、描述并执行工具、
限制工具能接触什么、提供可复用的说明。

它没有循环、没有守护进程、没有存储、也没有会话。对话归应用所有，什么时候调模型、什么时候
跑工具，由应用决定。purr 提供类型、seam，以及在调用方启用的 feature 里的实现——那些实现让
seam 真的能用。

## 一个 crate，实现可选

这个 crate 刻意做成一个 crate，而不是 workspace。seam 和实现它的代码版本绑在一起，所以改
`Generator` 不会留下一个驱动停在同一个 trait 的旧版本上；在 1.0 之前，这比多一个 crate 换来的
独立性更值钱。

一个 crate 的代价是清单知道所有实现，而这份代价用 feature 而不是用依赖来付：

```toml
[features]
default = []
openai = ["dep:reqwest"]
```

`default = []` 是让上面那句话成立的关键：核心除了 `serde`、`serde_json`、`async-trait` 什么都
不需要，而每个实现都是调用方亲手写下的名字。它从第一个可选依赖起才开始证明什么；在那之前两遍
编译的是同一组 cfg，数量由 `tests/core_dependencies.rs` 守住。`dep:` 意味着没启用的实现根本不在依赖图里，
所以 `cargo tree` 回答"我引入了什么"时不需要加限定语。

实现在它服务的能力**内部**，每个能力一个子目录——因为读者就是去那里找，也因为一个驱动和一个
沙箱宿主彼此无话可说：

| 目录                | 绑定什么           | 例子                         |
| ------------------- | ------------------ | ---------------------------- |
| `inference/driver/` | 供应商，经过网络   | 某个模型供应商的 HTTP 客户端 |
| `sandbox/host/`     | 平台，经过操作系统 | 一种内核沙箱机制             |
| `skill/index/`      | 指令存放的地方     | 一个装着 `SKILL.md` 的目录   |

`tool/` 没有这样的目录。工具是应用自己的代码——工具**就是**这个——所以这个 crate 只提供执行一个
工具的机制，一个工具都不提供。

两条规则防止 feature 集合漂移：

- **只有这三个目录可以指名"藏在 feature 后面的 crate"。** 核心模块伸手去够 `reqwest` 是缺陷，
  不是临时捷径。目录名说明了那里的代码**为什么**被允许这么做：它在绑定 crate 之外的东西。
  `serde`、`serde_json`、`async-trait` 不是这条规则的例外——它们是核心永远带着的三个 crate，
  规则管的是其余那些。
- **测试跑两遍**：不开任何 feature 一遍，全开一遍。只跑全集的检查无法回答核心是否还能独立
  成立；前一遍才是回答上面那句声明的那一遍。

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
tool         Tool · ToolMeta · Registry · Binding
             Capability · CapSet · CapView · Allow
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

**核心里的供应商客户端。** `inference` 定义 trait，实现它的驱动放在 `inference/driver/`，
藏在一个 feature 后面。缺席的是那种"不管调用方要不要都会到来"的客户端，因为那样每个构建都要背着
某个供应商的接口，每次审计也要把它算进去。

## 技能

一个技能是一个目录，入口固定为 `SKILL.md`，这是公开的 Agent Skills 规范定义的形状。purr 只带
目录条目——`name`、`description`、`directory`，以及可选的 `license`、`compatibility`、
`metadata`——并算出调用方需要的两个路径：`entry()`，以及取同目录资源的 `resource(relative)`。

它不解析、也不读取 `SKILL.md`。解析 frontmatter 会让这个 crate 依赖 YAML 去重读扫描方已经读过的
文件；读字节是调用方的事。一个技能只给出正文与资源所在的两个路径，至于由谁去读——应用自己提供的
文件能力、沙箱的文件边界、还是对象存储——由那一方按自己的规则决定。这个 crate 贡献的是路径和
解析资源的入口，不是访问本身。

## 依赖

一直存在的，就这三个：

| crate         | 为什么                                                                                                                                              |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `serde`       | 凡是要传输的形状都得能编码。                                                                                                                        |
| `serde_json`  | `ToolArguments` 要保留模型发来的字节。                                                                                                              |
| `async-trait` | 在固定的工具链上，trait 里的 `async fn` 不是对象安全的，而 `Provider` 必须持有 `dyn Generator`；替代方案是在每个驱动里手写 `Pin<Box<dyn Future>>`。 |

`tokio` 只是开发依赖，用于 `#[tokio::test]`。其余的依赖都随实现而来，由一个 feature 指名，
只有开启那个 feature 时才编译。

缺少某个实现不是疏忽。一个什么都限制不了的进程宿主，不会以 `sandbox` 之名发布，因为读到这个名字
的调用方会相信边界存在；宿主只在它能做到自己声称的事情、并且是在它声称的平台上时出现。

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
个只提供"启动"的收窄句柄——因为收窄句柄就是一个能力，而 purr 在它发出的句柄能保证被关掉之前不会
发一个。所以工具现在根本碰不到进程。

一个后端实例服务一个边界，并声明它实际能enforce什么。调用方在打开任何东西之前，先拿边界去比对
这个声明，所以机制守不住的边界会被当场拒绝，而不是在背后降级：一条被悄悄忽略的策略，看起来和
一条被执行的策略完全一样。

## 工具

一个能力就是一个名字加一个值：名字是工具声明的，值是名字背后的那个对象。purr **一个都不自带**：
存在哪些能力由应用决定，因为一个能力是伸进应用自己世界的句柄，而一个列出它们的 crate，等于
凭空发明了一份它看不见的清单。应用要加一个能力，就为自己定义的 trait 实现 `Capability`，
仅此而已。

工具声明它需要的名字，并且只拿到这些。机制是类型而不是检查：交给工具的绑定会被收窄到它
声明过的名字，所以没声明过的能力在它的视野里根本不存在——一个指出缺口的错误，而不是一个碰巧被
装配在旁边的值。

集合拥有，绑定借用。`CapSet` 每个名字持有一个 `Arc`，交给工具的绑定持有那张表里的引用，所以能力
不可能活过授予它的那次调用；工具真的需要跨调用持有时，就在那个决定看得见的地方克隆 `Arc`。这
正是能力不会变成一个没人关得掉的句柄的原因：关掉它的是调用方丢弃集合，中间没有任何东西可以泄漏。

声明了某种能力而调用方没有提供时，工具会在运行之前被按名字拒绝，而不是拿到一个空绑定然后表现得
像"这个能力本来就是空的"。进程能力目前仍然缺席，因为沙箱还没有面向工具的句柄，所以"工具跑命令"
是被推迟，而不是被否定——而决定自己动手的应用可以自己写这个能力，现在它做得到。

执行工具是应用的事，而 `Registry` 就是应用拿来执行它的东西：单个调用用 `call`，模型一次返回的
多个调用用 `call_batch`。批次是串行、按给定顺序作答的，因为模型的 tool 消息与它的调用一一对应；
跑不起来的调用变成带 `is_error` 的结果，而不是让整批失败——整批失败会掩盖那些确实跑通了的调用。

## 稳定性

早期。模块名与形状仍可能变动，在单个 crate 里移动类型只是重新导出。最不容易变的是
seam：一次模型调用、一次工具调用、一个边界。

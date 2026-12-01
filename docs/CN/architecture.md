# 架构

<p align="center">
  <a href="../architecture.md">English</a> ·
  <a href="architecture.md">简体中文</a>
</p>

purr-kit 是一个 SDK，给那些自己组装 agent 的应用用。它覆盖四件事：调用模型、描述并执行工具、
限制工具能接触什么、提供可复用的说明。

它没有循环、没有守护进程、没有存储、也没有会话。对话归应用所有，什么时候调模型、什么时候
跑工具，由应用决定。purr-kit 提供类型、seam，以及在调用方启用的 feature 里的实现——那些实现让
seam 真的能用。

## 一个 crate，实现可选

这个 crate 刻意做成一个 crate，而不是 workspace。seam 和实现它的代码版本绑在一起，所以改
`Generator` 不会留下一个驱动停在同一个 trait 的旧版本上；在 1.0 之前，这比多一个 crate 换来的
独立性更值钱。

一个 crate 的代价是清单知道所有实现，而这份代价用 feature 而不是用依赖来付：

```toml
[features]
default = []
skill-directory = ["dep:yaml_serde"]
openai = ["dep:reqwest", "dep:eventsource-stream", "dep:futures-util", "dep:base64", "dep:tokio"]
# 第二个驱动指名的是同一批 crate：它们是任何走 HTTP 的驱动都需要的，不属于某一家供应商。
anthropic = ["dep:reqwest", "dep:eventsource-stream", "dep:futures-util", "dep:base64", "dep:tokio"]
```

`default = []` 是让上面那句话成立的关键：核心除了 `serde`、`serde_json`、`async-trait` 什么都
不需要，而每个实现都是调用方亲手写下的名字。`tests/core_dependencies.rs` 守住这个主张：必需依赖
恰好是那三个，且每个可选依赖都能通过 `dep:` 被打开，所以没有一个能躺在清单里没人能启用。`dep:`
还意味着没启用的实现根本不在依赖图里，所以 `cargo tree` 回答"我引入了什么"时不需要加限定语。

实现在它服务的能力**内部**，每个能力一个子目录——因为读者就是去那里找，也因为一个驱动和一个
沙箱宿主彼此无话可说：

| 目录                | 绑定什么           | 例子                                                            |
| ------------------- | ------------------ | --------------------------------------------------------------- |
| `inference/driver/` | 供应商，经过网络   | 某个模型供应商的 HTTP 客户端                                    |
| `sandbox/host/`     | 平台，经过操作系统 | `supervisor`：每个宿主共享的那一半；`local`：不做任何限制的宿主 |
| `skill/index/`      | 指令存放的地方     | 一个装着 `SKILL.md` 的目录                                      |

`supervisor` 是宿主中与限制无关的那一半：它启动进程、按游标保留输出、回收退出并管理生命周期；
一个宿主只提供自己能 enforce 什么，以及它的限制怎样包在 argv 前面，此外什么都没有——`local`
这两样都回答“没有”。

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
inference    ModelRef · Capabilities · Limits · Output
             ModelRequest · GenerateResponse · StreamEvent
             EmbedRequest · EmbedResponse
             Question · Candidate · Verdict · DecisionRequest · DecisionResponse
             ProviderOptions · Options
             Usage · Outcome · Money
             Generator · Embedder · Decider · Stream · Provider
sandbox      Confine · Enforcement · ExecOptions · SessionExit
             SessionSpec · Resources · Files · NetPolicy · EnvPolicy
             SessionManager · Session
             Backend · Sandbox
             host/    Local              本机的一个进程，不限制任何东西
tool         Tool · ToolMeta · Registry · Binding
             Capability · CapSet · CapView · Allow
skill        Skill · SkillName · SkillMeta · Query · SkillIndex · Sources · Warning
             index/   Directory          从 SKILL.md 目录读出的目录册，BM25 排序
                      Live · Refresh     同一份目录册，在读取过程中重建并整体替换
inference/driver/
             Auth       凭据的形状：一个 bearer token，或一个指名的 header
             config     所有供应商共用的配置形状，供应商独有字段放在 `extra`
             frames     所有供应商共用的一套帧来源与流循环
             model      所有供应商共用的模型引用与供应商检查规则
             transport  一套 URL 拼接、HTTP 客户端、截止期限、响应 header 与失败规则
             openai     Driver · Config · Endpoint
                      ResponsesOptions   一个文本回合，走 POST /responses
                      EmbeddingsOptions  一批文档，走 POST /embeddings
                      DecisionsOptions   一批带类型的问题，走 POST /decisions
             anthropic
                      Config · Endpoint
                      MessagesOptions    一次对话，走 POST /messages：散文、工具调用、思考
```

`Auth`、`config`、`frames`、`model` 与 `transport` 都在供应商那一行之上：header 的名字属于凭据，不属于收下它的
host，而配置形状、流循环、模型引用规则、URL 拼接和 HTTP 规则不随供应商改变。`config` 用供应商自己的
`extra` 类型做泛型，而不是并集所有供应商的字段，所以任何驱动都不会背上它的 host 用不到的旋钮。
模型 id 可以包含斜杠，所以 `model` 分别用供应商标签和模型名构造引用，而不是从格式化后的字符串里
重新解析出这两半。`transport` 收下 URL 拼接、客户端、每次调用的截止期限、响应 header 的读法与传输失败的归类，
让第二个驱动不会悄悄偏离第一个。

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

**存储。** purr-kit 什么都不留。对话放在哪里由调用方决定。

**会话与权限。** 这里没有 tenant、principal、envelope、budget。需要它们的应用自己搭。

**核心里的供应商客户端。** `inference` 定义 trait，实现它的驱动放在 `inference/driver/`，
藏在一个 feature 后面。缺席的是那种"不管调用方要不要都会到来"的客户端，因为那样每个构建都要背着
某个供应商的接口，每次审计也要把它算进去。今天有两个：`openai`，答一个文本回合（走
`POST /responses`，一次性或流式）、生成或修改一张图（`/images/generations` 与 `/images/edits`）、
合成语音、转写一段录音（`/audio/speech` 与 `/audio/transcriptions`）、把一批文档变成向量
（`POST /embeddings`），以及把一批带类型的问题变成判定（`POST /decisions`）；以及 `anthropic`，
走 `POST /v1/messages` 答一次对话（一次性或流式），带工具调用，也带回放所需的思考——只有一个路由，
因为这条线上只有它是「一次对话」。

## 一套词汇，以及替代一个类型的那道检查

`Output` 同时命名"请求要什么"和"模型声明自己能做什么"。四个形状——文本、图像、音频、视频——
是前者。三个操作——工具调用、向量、判定——是后者：工具调用骑在一个形状上而不替代它，另外两个
有自己的请求类型。

用一个枚举而不是两个，是因为两个之间需要一张手写的对照表，而没人检查的表就是会漂移的表。代价是
`ModelRequest::output` 现在可以写一个操作，而生成调用兑现不了，所以 `Provider` 在派发前拒绝它。
检查放在 `Provider` 而不是每个驱动里，理由和它放在 `sandbox` 而不是每个后端里一样：一个忘了问的
驱动，和一个问了并通过的驱动，从外面看不出区别。

`Details` 用消息那套 `PartKind` 来拆分一次调用的账目。它曾经有一个更窄的 `Modality` 枚举——同样
五个变体，两者之间没有任何联系——往一边加一个类型，另一边会静默地少统计一项。

## 技能

一个技能是一个目录，入口固定为 `SKILL.md`，这是公开的 Agent Skills 规范定义的形状。purr-kit 只带
目录条目——`name`、`description`、`directory`，以及可选的 `license`、`compatibility`、
`metadata`——并算出调用方需要的两个路径：`entry()`，以及取同目录资源的 `resource(relative)`。

读取一个 root 是一次扫描里贵的部分——每个技能约十八微秒的系统调用，而内容只有几百字节——且这些读取彼此
独立，所以在六十四个技能以上时会分摊到四个线程。低于这个数，线程的开销大于省下的时间；两条路径的结果完全
相同，包括先报告哪一个错误。

核心不读取、也不解析 `SKILL.md`：解析 frontmatter 会让上面那三个依赖里多出一个 YAML 解析器，而
文件调用方本来就有。解析住在 `skill/index/` 里、藏在 `skill-directory` 后面（依赖表里有那一行）。一个技能只给出正文与资源所在的两个路径，至于由谁去读——应用自己提供的文件能
力、沙箱的文件边界、还是对象存储——由那一方按自己的规则决定。这个 crate 贡献的是路径和解析资源的
入口，不是访问本身。

目录册是一个你可以提问的东西：`SkillIndex::search` 接受一个 `Query`——要匹配的文本，以及最多返回几条——
还要跳过几条、最多返回几条——而 `list` 是同一个问题，这三项都不带。分页是问题的一部分，而不是拿到结果后
再截断：一个按相似度排序的存储，如果只有在算完所有分数之后才知道要几条，就没法提前停下。

文本**是什么**仍然是存储的事：一个存储按子串匹配，另一个用 BM25 排序，第三个把文本变成向量比相似度。
所以"多个关键词"在这里不需要参数——查询就是一段文本，怎么处理它是这个 seam 指向的东西。

目录索引会排序：Okapi BM25，两个字段，名字权重是描述的三倍——技能是靠名字被找到的，描述是第二眼才读的
东西。词的前缀以半权重命中，且每个字段只取一次最佳命中，所以精确命中压过前缀，一个文档也无法靠同时前缀
命中多个索引词项往上爬。CJK 按单字加相邻双字索引：这些文字没有空格，双字是不依赖分词词典的最小有意义
单位。匹配不到的文档是缺席而不是排在最后，同分则保持目录册顺序，所以同一个问题问两次不会把一页结果重排。
这里没有可调参数；想要别的排序，就该是另一个索引。

一次部署会把指令放在不止一个地方——应用自带的一份、项目旁边的一份、用户自己维护的一份——所以
`Sources` 按给定顺序读多个来源，**先到先得**。顺序就是策略：覆盖掉自带的一条技能，是把某个目录排在
前面，而不是删掉一个文件；而胜出的那条仍带着自己的目录，所以"哪一份在生效"从目录册本身就能回答。

名字与目录不一致是**警告**，不是失败。规范要求两者一致，第三方技能违反得足够常见，拒绝它们等于拒绝能用
的技能，所以保留 frontmatter 里的名字——那是模型看见的名字——由 `Directory::warnings` 报告这处不一致。
把它变成失败的读取方会拒绝能用的技能，把它丢掉的读取方会让异常消失。

一个运行中的应用需要目录册跟着文件系统走，而**时机是调用方的**：`Live` 回答"怎么重载"，不回答"什么时候"。
`refresh()` 在锁外重建、整体换掉快照，所以正在进行的搜索不必等磁盘——下一次读取等的是移动一个 `Arc`。
它报告新增、改变、删除的名字，因为承载目录册的那段提示词就是缓存键，而"变了"并不说明提示词现在错了。
警告来自新快照而不是累积，所以关于一条已被修好的技能的警告不会跟着活过它。失败的重载让旧目录册继续服务：
技能重读失败的 agent 是降级，而因为文件写了一半就技能全没了的 agent 是坏了。

刻意缺席的是 watcher。inotify、FSEvents、信号、定时器、每轮之前检查一次，都是应用的策略；一个持有线程的
库，就是在持有一个运行时。
查询是**进到存储里**的——目录索引走它的文件，数据库跑自己的 `LIKE`，向量库比相似度——因为一个
"把切片交出来再过滤"的接口，会逼每个存储先交出全部内容，而那正是大目录册负担不起的事。至于用哪
条规则，是存储的决定；crate 不定义规则，否则两个存储可以各自回答同一个问题、却都声称实现了这个
trait。

由此有两件事。提示词每一轮都要渲染每个技能的名字和描述，所以调用方问一次、把答案留在手里：回合
路径用的是它已经持有的切片，而不是一次查询。以及，答不出来的查询是 `Err` 而不是空列表——挂载点
没挂上和一个空目录册是两个不同的答案，把它吞掉就等于把它伪装成另一个。

这个 seam 的实现会解析 frontmatter，因为只有它能从文件里填出 `name` 和 `description`。那份解析住在
`skill/index/` 里，藏在 feature 后面——crate 在那里可以指名 YAML 解析器，规则和驱动可以指名 HTTP
客户端是同一条。

## 依赖

一直存在的，就这三个：

| crate         | 为什么                                                                                                                                              |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `serde`       | 凡是要传输的形状都得能编码。                                                                                                                        |
| `serde_json`  | `ToolArguments` 要保留模型发来的字节。                                                                                                              |
| `async-trait` | 在固定的工具链上，trait 里的 `async fn` 不是对象安全的，而 `Provider` 必须持有 `dyn Generator`；替代方案是在每个驱动里手写 `Pin<Box<dyn Future>>`。 |

实现自己的依赖单独一行，藏在 feature 后面；`dep:` 让没启用的实现根本不在依赖图里。`local` 没有
这样的行，因为它没有任何 crate：`std::process` 是标准库，没有需要打开的东西。

| Feature               | Crate                | 为什么                                                                                                                                         |
| --------------------- | -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `skill-directory`     | `yaml_serde`         | `SKILL.md` 的 frontmatter 是 YAML，而目录索引是唯一必须解析它的东西。核心从不读文件，所以不启用这个 feature 的调用方不会背上一个 YAML 解析器。 |
| `openai`、`anthropic` | `reqwest`            | 一个供应商的 HTTP 面。默认 features 关掉：默认那组会选 native-tls，而一个二进制链接哪套 TLS 是这个二进制的决定。                               |
| `openai`、`anthropic` | `eventsource-stream` | server-sent events 是一个有边角情形的线格式（CRLF、多行 `data:`、跨读边界的分片），手写解析就是每个边角一个 bug。                              |
| `openai`、`anthropic` | `futures-util`       | 在 `eventsource-stream` 产出的流上取 `.next()`。                                                                                               |
| `openai`、`anthropic` | `base64`             | 内联媒体按 data URL 走，答案里的字节也是 base64 回来的。                                                                                       |
| `openai`、`anthropic` | `tokio`              | `time` 模块：一个不出声的流就是超时，而自己造这座钟是生态里已经有的轮子。                                                                      |

`tests/core_dependencies.rs` 同时守住这两半：必需依赖就是上面那三个，而每个可选依赖都必须被某个
feature 以 `dep:` 指名，这样就没有哪个能躺在 manifest 里无人可达。

`tokio` 只是开发依赖，用于 `#[tokio::test]`。其余的依赖都随实现而来，由一个 feature 指名，
只有开启那个 feature 时才编译——`sandbox/host/local/` 是唯一的例外，它不碰标准库之外的东西，
所以永远都在。

缺少某个实现不是疏忽，已经有的这一个的形状也不是。`local` 是进程宿主，不是沙箱：它守不住的
每一条边界都声明为 `false`，所以 `Sandbox::open` 会拒绝一个它只能假装enforce的边界。宿主只在它能
做到自己声称的事情、并且是在它声称的平台上时出现；`local` 这个名字既说明了是哪个平台，也说明了
它不做什么。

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
个只提供"启动"的收窄句柄——因为收窄句柄就是一个能力，而 purr-kit 在它发出的句柄能保证被关掉之前不会
发一个。所以工具现在根本碰不到进程。

一个后端实例服务一个边界，并声明它实际能enforce什么。调用方在打开任何东西之前，先拿边界去比对
这个声明，所以机制守不住的边界会被当场拒绝，而不是在背后降级：一条被悄悄忽略的策略，看起来和
一条被执行的策略完全一样。

目前带着一个宿主：`sandbox::host::local`，而它的价值恰恰在于它声明了什么。它启动一个真实进程，
设置工作目录和一份白名单环境变量，按游标读两条输出流，写它的输入，也能杀掉它。它把
`env_allow_list` 和 `signal` 报成 `true`，每一条限制维度报成 `false`，`tty` 也报成 `false`：
pseudo-terminal 是内核的一次分配，不是管道上的一个开关，所以要求 pty 的会话会被拒绝，而不是
拿一根管道冒充终端。文件边界、网络姿态以及内存、CPU、磁盘上限在声明边界的地方就被拒绝，
所以调用方可以跑一条命令，并且不会误以为它被关住了。

## 工具

一个能力就是一个名字加一个值：名字是工具声明的，值是名字背后的那个对象。purr-kit **一个都不自带**：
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

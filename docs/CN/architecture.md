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
             Backend · Sandbox · exec 工具
tool         Tool · Registry · Binding · CapSet
skill        Skill · SkillRootName · SkillIndex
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

### 依赖只向下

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

一个后端实例服务一个边界，并声明它实际能enforce什么。enforce 不了的边界在构造实例时就
失败，不会静默降级，因为一条被悄悄忽略的策略，看起来和一条被执行的策略完全一样。

## 工具

工具声明它需要的能力，并且只拿到这些。没声明过的能力读出来是缺省的，所以工具拿不到它没
要求过的权限。

执行工具是应用的事。`Registry` 只是省掉一套重复的查找，并不意味着 purr 要跑什么东西。

## 稳定性

早期。模块名与形状仍可能变动，在单个 crate 里移动类型只是重新导出。最不容易变的是
seam：一次模型调用、一次工具调用、一个边界。

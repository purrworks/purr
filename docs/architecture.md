# Architecture

<p align="center">
  <a href="architecture.md">English</a> ·
  <a href="CN/architecture.md">简体中文</a>
</p>

purr is a library of building blocks. It covers four things: calling a model,
describing and running a tool, confining what a tool may touch, and offering
reusable instructions.

There is no loop, no daemon, no storage and no session. The application owns the
conversation and decides when to call a model or run a tool. purr supplies the
types and the seams, so an application does not have to invent a protocol.

## Modules

```text
error        one error shape, with a coordinate in the request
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
             Backend · Sandbox · the exec tool
tool         Tool · Registry · Binding · CapSet
skill        Skill · SkillRootName · SkillIndex
```

Dependencies point one way:

```text
error ← message ← inference ← tool
             ↖        sandbox ←┘
              ↖       skill  ←┘
```

Nothing except application code depends on `tool`, so everything below it stays
usable without it. A program that only embeds text does not need a registry.

## Where a type goes

### Declarative types in `message`, executable code in `tool`

`ToolDefinition` and `ToolName` live in `message`. A definition is not a message,
but both are input the model reads. Keeping them here also avoids a cycle:
`inference` needs `ToolDefinition`, and a tool may call a model, so naming it from
`tool` would make the two modules depend on each other.

### Dependencies point downward

`inference` names model calls and does not know who makes them. `sandbox` names
boundaries and does not know what a tool is. `skill` names instructions and does
not know where they are mounted.

A lower module that calls a higher one makes the higher one impossible to replace.

## Not included

**Loop.** How many turns to allow, whether tool calls run in parallel, when to
stop: these are application policy. Building the loop from `ModelRequest`,
`GenerateResponse` and `ToolResult` takes a few dozen lines.

**Storage.** purr keeps nothing. Where the conversation lives is the caller's
decision.

**Sessions and permissions.** There is no tenant, principal, envelope or budget.
An application that needs them builds them.

**Provider clients.** Drivers change faster than this crate should. `inference`
defines the traits; a driver such as `purr-openai` lives in its own crate and
depends on this one.

## Dependencies

`serde` and `serde_json`, because every shape that travels has to be encodable and because
`ToolArguments` keeps the bytes a model sent. `async-trait`, because an `async fn` in a trait is not
object-safe on the pinned toolchain and `Provider` has to hold a `dyn Generator`; the alternative is
writing `Pin<Box<dyn Future>>` in every driver. `tokio` is a development dependency for
`#[tokio::test]`. Anything else is absent on purpose.

**A `utils` module.** No such module exists. There is no rule for what would
belong in it, so nothing could be kept out. Small helpers stay with the type they
serve.

## Errors

One `Error` type with four fields:

- `kind`: what a program branches on, as a closed set so a dashboard can group by it
- `field`: a dotted path into the request, so a caller can find the spot
- `message`: for a human
- `retry_after_millis`: how long to wait before a retry, when the failure names a
  delay. A caller reads a field instead of parsing a number out of `message`.

A failure the model must read is a `ToolResult` with `is_error` set. The text is
the recovery information, and the model reads content rather than status codes.

## Sandbox

A boundary has four independent dimensions: files, network, environment and
resources. A single ordered ladder cannot express the common case: writes under
`/srv`, no network, and four specific variables.

A backend serves one confinement at a time and reports what it can enforce. If it
cannot enforce a boundary, building the instance fails. It never downgrades
silently, because a policy that is quietly ignored looks exactly like one that is
enforced.

## Tools

A tool declares the capabilities it needs and receives exactly those. An
undeclared capability reads as absent, so a tool cannot be handed authority it did
not ask for.

Running tools is the application's job. `Registry` exists to remove a repeated
lookup, not to make purr run anything.

## Stability

Early. Module names and shapes may still move, and moving a type between modules
is a re-export. The seams are the parts least likely to change: a model call, a
tool call, a confinement.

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
             SessionSpec · Resources · Files · NetPolicy · EnvPolicy
             SessionManager · Session
             Backend · Sandbox
tool         Tool · ToolMeta · Registry · Binding · Capability
             Capability · CapSet · CapView · Allow
skill        Skill · SkillName · SkillMeta · SkillIndex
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

## Dependencies point downward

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

## Skills

A skill is a directory whose entry point is `SKILL.md`, as the published Agent Skills specification
defines it. `purr` carries the catalogue entry — `name`, `description`, `directory`, and the optional
`license`, `compatibility` and `metadata` — and computes the two paths a caller needs:
`entry()`, and `resource(relative)` for anything bundled beside the body.

It does not parse `SKILL.md` and does not read it. Parsing frontmatter would make this crate depend on
YAML to re-read a file the scanner already read; reading bytes is the caller's job. A skill names the
two paths a body and its resources live at, and whatever reads them — a file capability the
application provides, a sandbox's file boundary, an object store — reads them under its own rules.
This crate contributes the paths and the entry that resolves a resource, not the access.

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

The seam is a **process session**, not a one-shot call: a backend implements "start,
read by cursor, write, signal, wait", and one-shot execution is what a caller does
to a session.

A mechanism is a factory ([`Backend`]) that opens a **session manager** for one
confinement, because a backend instance is built with its boundary and a call can
therefore not ask for a wider one. A manager owns one boundary and the sessions
inside it, and it is held behind an `Arc` because a handle is shared.
`Session::collect` is the one-shot view: read to the end, wait for the exit, and
close. It is provided rather than written by each backend, because the loop only
uses the session's own methods and there are two ways to get it wrong — a handle
that is never closed, a cursor that is never advanced — which every backend would
otherwise repeat.

A `Session` owns one process: its output cursor, its exit, and the handle that ends
it. The `SessionManager` is the caller's own handle: the caller opens it, holds it,
and closes it when the boundary is done. There is no tool-facing view of a manager
yet — no narrowed handle that offers only "start" — because a narrowed handle is a
capability, and purr does not ship one until the handle it hands out is one that
stays closed. So a tool cannot reach a process at all for now.

A backend serves one confinement at a time and reports what it can enforce.
`Sandbox::open` checks the confinement against that report before it opens
anything, so a boundary the mechanism cannot keep is refused up front rather than
downgraded behind the caller's back: a policy that is quietly ignored looks exactly
like one that is enforced. The check lives in the sandbox rather than in each
backend, because a mechanism that forgot to ask would be indistinguishable from one
that asked and passed.

## Tools

A capability is a name and a value. The name is what a tool declares; the value is
the object behind it. purr ships **none**: which capabilities exist is the
application's decision, because a capability is a handle into the application's own
world, and a crate that listed them would be inventing an inventory it cannot see.
An application adds one by implementing `Capability` for the trait it defines, and
that is the whole of it.

A tool declares the names it needs and receives exactly those. The mechanism is the
type rather than a check: the binding handed to a tool is narrowed to the names
that tool declared, so an undeclared capability is absent from its view — an error
that names the gap — instead of a value that happened to be assembled nearby.

The set owns and the binding borrows. `CapSet` holds one `Arc` per name, and the
binding handed to a tool holds references into that map, so a capability cannot be
kept past the call that granted it; a tool that needs one across calls clones the
`Arc` where that decision is visible. This is what stops a capability from
becoming a handle nobody can close: the thing that closes it is the caller
dropping the set, and there is nothing to leak in between.

A tool that declared a capability the caller did not provide is refused by name
before it runs, rather than being handed an empty binding and answering as though
the capability were merely empty. A process capability is still missing, because
the sandbox has no tool-facing handle yet, so a tool running a command is deferred
rather than ruled out — and an application that decides otherwise writes that
capability itself, which is now a thing it can do.

Running tools is the application's job, and `Registry` is what it runs them with: `call` for one
call, `call_batch` for the calls a model returned together. The batch is sequential and answers in
the order it was given, because a model's tool messages correspond to its calls; a call that cannot
run becomes a result with `is_error` set rather than an error for the batch, because failing the
whole batch would hide the calls that worked.

## Stability

Early. Module names and shapes may still move, and moving a type between modules
is a re-export. The seams are the parts least likely to change: a model call, a
tool call, a confinement.

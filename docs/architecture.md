# Architecture

purr is a set of building blocks. It answers four questions — how do I talk to a
model, how do I describe and run a tool, how do I confine what a tool touches, and
how do I offer reusable instructions — and it answers no others.

It is a library, not a runtime: there is no loop, no daemon, no store, and no
session. Your application owns the conversation, decides when to call a model,
decides when to run a tool, and decides what to keep. purr gives it the nouns and
the seams to do that without inventing its own protocol.

## Modules

```text
error        one error shape, with a coordinate in the request
message      Message · Content · Part · ToolCall · ToolResult · Arguments
             ToolName · ToolDefinition
inference    ModelRef · Capabilities · Limits · Mode · Output
             ModelRequest · GenerateResponse · StreamEvent
             Usage · Outcome · Money · ExtensionSet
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

Nothing depends on `tool` except the application's own code. That is deliberate:
`tool` is the half that executes, and everything under it must be usable without
it — a program that only embeds text should not link a registry.

## Two rules that decide where a type goes

### Declarative in `message`, executable in `tool`

`ToolDefinition` and `ToolName` live in `message`, next to the messages. A
definition is not a message, but it is part of the same thing: the input a model
reads. Keeping it there is also what lets `inference` name a tool schema without
depending on `tool` — which would make the two modules mutually dependent, since a
tool may itself call a model.

The rule generalises:

- **Data the model reads or produces** → `message`
- **Code that does something with it** → `tool`

### A seam has one direction

`inference` names model calls. It does not know who calls them, why, or how often.
`sandbox` names boundaries. It does not know what a tool is. `skill` names
discoverable instructions. It does not know where they are mounted.

The moment a lower module asks a higher one a question, the higher one can no
longer be replaced. That is the whole reason the tree above is shaped this way.

## What is deliberately absent

**No loop.** A loop is a policy: how many turns, whether to run tool calls in
parallel, when to stop, what to do with a failure. Every application answers those
differently, and a library that guesses forces the guess on everyone. The
application writes its own loop from `ModelRequest`, `GenerateResponse`, and
`ToolResult` — four steps, forty lines.

**No store.** purr keeps nothing. The conversation is the caller's, and where it
lives — memory, a file, a database, nowhere — is the caller's decision.

**No session, no identity, no permissions ledger.** There is no tenant, no
principal, no envelope and no budget in purr. An application that needs those
builds them; an application that does not should not pay for them.

**No provider clients.** OpenAI, Gemini, a local runner — those change faster than
this crate should. `inference` defines the trait and the types; a driver lives in
its own crate (`purr-openai`) and depends only on this one.

**No `utils`.** A module named after "everything else" has no rule for what belongs
in it, so nothing can be refused from it. Small helpers live with the type they
help.

## Errors

One `Error` type, three fields:

- `kind` — what a program branches on, closed so a dashboard can group by it
- `field` — a dotted path into the request, so a caller can find the spot
- `message` — for a human

A failure that a model must read is not an error: it is a `ToolResult` with
`is_error` set, because the text is the recovery information and a model reads
content, not status codes.

## Sandbox

A boundary is described by four orthogonal dimensions — files, network,
environment, resources — rather than one ladder, because "writes under `/srv`, no
network, and only these four variables" is the shape real deployments ask for and
a ladder cannot express it.

A backend serves one confinement at a time, and says what it can actually enforce.
A boundary a backend cannot keep is an error where the instance is built, never a
silent downgrade: a policy nobody wrote is worse than a policy that was refused.

## Tools

A tool declares the capabilities it needs and receives exactly those. A tool that
did not declare a capability reads it as absent — which is how "a tool cannot be
given authority it did not ask for" is enforced without copying or nil-ing fields.

Executing is the application's job. `Registry` is provided because everyone writes
the same lookup, not because purr insists on running anything.

## Stability

Early. Module names and shapes may still move, and moving a type between modules
is cheap in a single crate: it is a re-export, not a migration. What is unlikely to
move is the shape of the seams — a model call, a tool call, a confinement — because
those were chosen to match the problem rather than the fashion.

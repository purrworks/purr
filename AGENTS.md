# AGENTS.md

Instructions for an agent working in this repository. Read this before writing code, not after a
gate fails.

## What this repository is

`purr` is a Rust library of building blocks for applications that build their own agents: messages,
model calls, tools, sandboxed execution and skills.

It is a kit, not a runtime. There is no loop, no storage, no session and no provider client. The
application owns the conversation and decides when to call a model or run a tool. `docs/architecture.md`
states the rules; read it before changing a module boundary.

## Commands

```bash
make ci          # everything a pull request must pass
make fmt         # write formatting (Rust, then documents)
```

`make ci` runs, in order: `fmt-check`, `lint`, `test`, `doc`, `deny`. It is the same set CI runs, so
a local failure and a red pull request are the same fact. `make setup` installs the two tools that do
not come with the toolchain: prettier (pinned in `package.json`) and `cargo-deny`.

`cargo build` succeeding is not evidence of anything here: the lints carry the rules, and they only
apply to the targets clippy actually visited.

## Definition of done

A change is done when:

1. `make ci` passes, with no output from the first two steps.
2. Every new public item has a doc comment. `missing_docs` is a deny, so this is checked rather than
   remembered.
3. Every new behaviour has a test. A test that only proves the code compiles is not one; assert the
   rule the code exists to keep.

## Invariants

**Dependencies point downward.**

```text
error ← message ← inference ← tool
             ↖        sandbox ←┘
              ↖       skill  ←┘
```

`message` must not name `inference` or `tool`. `inference` must not name `tool`: a tool may call a
model, so naming the definition from `tool` would make the two depend on each other. Only application
code depends on `tool`.

**Declarative types go in `message`, executable code in `tool`.** `ToolDefinition` and `ToolName`
live beside the messages because both are input a model reads.

**A tool receives the capabilities it declared, and nothing else.** An undeclared capability reads as
absent. Do not hand a tool a wider set because it is already assembled.

**Absence is not zero.** Optional counters stay `Option`. A missing measurement and a measured zero
are different facts, and code that folds them together produces totals nobody can defend.

**No silent downgrade.** A sandbox boundary a backend cannot enforce is an error where the instance
is built, never a weaker boundary that runs anyway.

## Lints and what they mean in practice

`unsafe_code = "forbid"`, `missing_docs = "deny"`, `clippy::unwrap_used = "deny"`,
`clippy::expect_used = "warn"`, and CI passes `-D warnings`, so the warning fails too.

- No `unwrap()` outside `#[cfg(test)]`.
- No `expect()` outside tests. If a value truly cannot fail, construct it without a fallible call or
  return a `Result`.
- Never silence a lint with `#[allow(...)]`. Use `#[expect(lint, reason = "...")]`, so the day the
  lint stops firing, the suppression does too.
- If a lint complains about dead code, delete the code. Do not annotate it.

## Errors

One `Error` type: `kind` for branching, `field` for locating the problem, `message` for a human, and
`retry_after_millis` for a delay a caller should honour.

- A failure the caller must handle is `Err`.
- A failure a _model_ must read is a `Content` with `is_error` on the `ToolResult`. The text is the
  recovery information, and the model reads content, not status codes.
- Do not add a second error type. Adding a `kind` variant is a vocabulary change, so change the
  vocabulary deliberately.

## Changing the shape

A new module, or a new top-level type that other modules import, is a change to `docs/architecture.md`
first, in both languages. A document that describes a tree nobody has is worse than no document.

## Tests

- Name the rule, not the function: `a_tool_receives_only_what_it_declared`, not `test_binding`.
- Prefer asserting the failure mode. A test that only checks the happy path documents nothing.
- A test that reads files (layering, schema snapshots) must also assert that it found something, so it
  cannot pass by reading nothing.

## Do not

- Do not add a loop, a store, a session, a daemon or a provider client. Their absence is the design;
  an application that needs one writes it.
- Do not create a `utils` module. Small helpers live with the type they serve.
- Do not make the crate async where it does not need to be. The seams are async; the data is not.
- Do not commit `.env`, keys, or anything under `docs/plans/`. `.gitignore` is a whitelist: a new file
  is invisible until a rule names it, so add the rule rather than `git add -f`.
- Do not force-push. `main` is protected and changes arrive by pull request.

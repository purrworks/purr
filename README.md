# purr

A little kit for agents with claws.

`purr` is a small Rust library for assembling agents from independent building
blocks. It gives an application the pieces it needs to talk to models, call
tools, run commands inside explicit boundaries, and offer reusable skills.

It is a kit, not an operating system or a hosted platform. Your application owns
the conversation, chooses the models, registers its own tools, and decides how
they run. No daemon, session service, or control plane is required.

## Building blocks

- **Messages** — structured conversations with text, media, reasoning, tool
  calls, and tool results.
- **Models** — model identity, declared capabilities and limits, native request
  and response shapes, streaming events, and the accounting attached to an
  answer.
- **Tools** — tool definitions and execution, with a registry for the
  application's own tools and a built-in `exec` tool for running commands.
- **Sandbox** — explicit boundaries for filesystem access, networking,
  environment variables, and execution resources.
- **Skills** — small, discoverable instructions with a name, a one-line
  description, and a path to the body.

Use one piece or assemble them all. Nothing requires you to adopt the rest.

## Principles

- **The application owns the conversation.** There is no second, server-side copy
  to reconcile.
- **Authority is explicit.** A tool receives the capabilities it declared, not
  everything the host happened to assemble around it.
- **Boundaries have one door.** Skill bodies are read through the file tree, so
  they follow the same file restrictions as everything else.
- **Small pieces, no platform.** Start with a useful local library. Add a runtime
  or a service only when a real problem asks for one.

## Design

The module layout, the two rules that decide where a type lives, and what is
deliberately absent are in [docs/architecture.md](docs/architecture.md).

## Status

Early development. The API is not stable yet, and the first building blocks are
still being assembled.

## Links

Built by [purrworks](https://github.com/purrworks).

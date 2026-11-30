# persona

The acceptance example for purr-kit: a working persona agent written entirely on the
application side.

Nothing in this directory will call a loop inside `purr-kit`, because there is no loop
in `purr-kit`. The example owns the conversation, builds each `ModelRequest`, calls a
provider, and dispatches whatever tool calls come back.

This is still a specification, not code: `0.1.0-rc.1` ships the seams it needs — `Provider`, `Registry`,
`Capability`, `Sandbox` — and the example itself is not written yet.

## What it has to show

1. **A persona is data.** A system message plus a list of skills. No code is
   generated for it.
2. **Tools are the application's.** One tool reads a file through its own file capability, one
   calls a model through the `models` capability. Neither is registered anywhere
   inside `purr-kit`.
3. **The loop is four steps.** Build a `ModelRequest`, call `Provider::generate`,
   turn each `ToolCall` into a `ToolResult`, append both and repeat. Written once,
   in this example.
4. **Confinement is explicit.** The command tool runs through `Sandbox` and fails
   with a clear error when the backend cannot enforce the requested boundary.
5. **No key required to run it.** The example ships a fake provider so the test
   suite can run it without network access; a real provider can be swapped in by
   changing one line.

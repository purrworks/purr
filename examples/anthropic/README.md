# anthropic

One example for the `anthropic` feature, run by hand against a live key.

```bash
cargo run --example anthropic --features anthropic
```

It is an example, not a test: it costs money, so nothing in `make ci` runs it. What the suite does
check is that it still compiles — `make lint` builds every example target in both feature sets, and
`make ci` packages it, so a change that breaks the example fails the gate without spending a cent.

## `main.rs`: one endpoint, three calls

A text turn; the tool round trip the crate exists for (take the call, build the result, send it
back); a streamed turn whose assembled answer is printed with its usage.

Three calls rather than seven, because this wire has one endpoint: what differs between the calls is
inside `POST /v1/messages` rather than between routes. Two of those differences are the reason to
read the file.

The tool result travels as a `tool_result` block inside a **user** message — this wire has no tool
role — and every result of one assistant turn belongs to that same message. The assistant's
`tool_use` block, and any thinking signature beside it, is replayed verbatim by sending the whole
assistant turn back.

The streamed answer is **assembled**: `message_stop` carries nothing, so the fragments printed as
they arrive are the answer's only source and `stream.result()` is where it exists whole. That is the
opposite of the OpenAI example, where the increments are a preview and a terminal event carries the
answer.

Set `ANTHROPIC_MODEL` to whatever your account or gateway serves — it defaults to `DEFAULT_MODEL`
at the top of the file — and read the error each call prints rather than assuming one is missing.

## `receipt.rs`: what came back, field by field

The same `main`, one module at the end. A call with a prompt-cache breakpoint, the same request
again so the cache read is visible, a streamed call, an answer that thought first, and a tool call.

For each answer it prints the model, both identifiers, the finish reason, the token totals, the
cache split, the reasoning tokens, and every part that came back.

Two numbers here exist only on this wire. `Details::cache_writes` is a per-TTL breakdown —
`ephemeral_5m` and `ephemeral_1h` — that no other driver in this crate can fill, and it is empty
when the host reported no breakdown rather than zero. And `input_tokens` is a **sum**: this wire's
own `input_tokens` excludes both cache buckets, so the total this crate promises is that number plus
the cached ones, and `uncached` is the wire's own count.

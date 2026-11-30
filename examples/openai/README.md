# openai

One example for the `openai` feature, run by hand against a live key.

```bash
cargo run --example openai --features openai
```

It is an example, not a test: it costs money, so nothing in `make ci` runs it. What the suite does
check is that it still compiles — `make lint` builds every example target in both feature sets, and
`make ci` packages it, so a change that breaks the example fails the gate without spending a cent.

## `main.rs`: every route, once

A text turn; the tool round trip the crate exists for (take the call, build the result, send it
back); a streamed turn whose answer is printed with its usage; an image; a synthesized clip; a
transcript of a WAV generated in memory, so there is no asset to ship; two embedded documents;
one choice question.

Each route is attempted even when an earlier one fails, because a deployment may not offer every
model named. The model names are constants at the top of the file: change them to whatever your
account serves, and read the error each route prints rather than assuming one is missing.

## `receipt.rs`: what came back, field by field

The same `main`, one module at the end. A text call with instructions, a streamed call, a tool
call and its second turn. For each answer it prints the model, both identifiers, the finish reason,
the token totals, the cache split, the reasoning tokens, and every part that came back.

That is the module to read when the question is not "does the driver work" but "what did the answer
actually say": a request id and a measured zero are both easier to see printed than to reason about
in the mapping code, and a reasoning part's summary and the encrypted content it is replayed by are
not the same fact.

One number is deliberately not the audio's own length: `AudioDurationMillis` is what the provider
_billed_. The example sends 0.3 seconds of sine and is charged one whole second, so the two numbers
disagree on purpose — a meter records what a call cost, and a caller that wants how long the clip
plays reads the media.

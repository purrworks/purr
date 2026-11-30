# Changelog

One section per release, newest first. What moved and why, not every commit: a change a
caller has to act on is named with the shape it changed.

## Unreleased

### Changed

- `Provider::generate` and `Provider::generate_stream` now refuse a conversation that is not well
  formed — an assistant turn asking for tools that nothing answers, a tool result under a role that
  cannot carry it. `message::validate_well_formed` existed, was documented as the check before a
  conversation is forwarded, and was called by nothing; an ill-formed conversation reached the
  provider and came back as a 400 naming neither the message nor the call. A request that used to be
  sent and rejected upstream is now refused before dispatch, so this is a behaviour change even
  though no signature moved. `embed` and `decide` are untouched: neither is a conversation.

- `inference::Verdict`'s `choice` and `score` carry the evidence now: `confidence: Option<Probability>`
  and `candidates: Vec<Candidate>`. A caller that routes on how close the runner-up came can read it;
  a driver that dropped it would be reporting a confidence nobody measured.
- `inference::Verdict::Refused.reason` is `Option<String>`. Some wires say only that the model
  declined, and a sentence we wrote would be quoted as the model's own.
- `inference::Question` carries `levels: Vec<String>` for `QuestionKind::Score`. The scale used to be
  entirely the caller's interpretation, which a provider that requires an ordered list of levels
  cannot honour.

`DecisionResponse::validate` now also refuses a verdict whose `candidates` name a label the question
never offered — for a choice against `choices`, for a score against `levels`. A question that declared
no levels constrains nothing, the same way an empty `Capabilities::inputs` filters nothing.

These are breaking changes for anyone building `Question` or `Verdict` with a struct literal or an
enum variant; every new field is `#[serde(default)]`, so stored JSON still decodes.

### Added

- `inference::Candidate`: one label a model weighed, and how likely it thought it was.
- `inference::driver::openai`, behind the `openai` feature: a driver that answers one text turn over
  `POST /responses`. `Config` takes an `Endpoint` (`OpenAi`, `Azure` on the v1 surface, or any base URL
  that speaks the same wire), an `Auth` (`Bearer`, or a named header such as Azure's `api-key`), the
  deadlines, and an optional default model. `ResponsesOptions` carries every knob that endpoint has,
  typed: reasoning effort and summary, text format and verbosity, tool choice, truncation, service
  tier, prompt-cache keys, hosted tools, and the `include` list.
- The driver refuses what it cannot honour instead of degrading it: a part the wire has no field for
  is `Unsupported` naming the message and the part, an output item it does not read is `Unusable`
  naming the item, and a `finish_reason` this vocabulary lacks is never invented. A reasoning part
  without both its id and its encrypted content is dropped with a warning, because replaying half of
  one is a request the provider rejects.

- `generate_stream` for the same route: `Start`, `Text`, `Reasoning`, `ToolCall` and `End` as they
  arrive, and an answer taken from the terminal event rather than assembled from the fragments — so
  what `result()` returns is the value the non-streaming call would have returned. An event this
  driver does not read is skipped, which is safe only because the terminal object is the answer. A
  stream that goes quiet for the idle window is `Timeout`; one that ends without a terminal event is
  `Truncated`; one that produced an error reports that error rather than the truncation behind it.

- Two image routes: `ImagesOptions` for `POST /images/generations` and `ImageEditOptions` for
  `POST /images/edits`, selected by the options a call carries. An edit takes its source images from
  the message and its mask from the options, because a matte is a knob of the call while
  `Part::Image` already means "an image to edit". Image answers are the one place a provider fills in
  this crate's per-content-kind breakdown, and `WorkKind::ImagesGenerated` counts what came back.
  A URL result is marked `expiring_url` rather than downloaded — fetching it here would be a second
  network door — and a revised prompt is reported, because what was drawn is then not what was asked.

- Two audio routes: `AudioSpeechOptions` for `POST /audio/speech` and `AudioTranscriptionOptions`
  for `POST /audio/transcriptions`, selected by the options a call carries. Speech answers the clip's
  own bytes as one `Part::Audio`, with the media type its `response_format` implies and
  `duration_millis: None` — a length this crate did not measure is not one it writes down — and the
  only account it can give is `WorkKind::InputCharacters`, counted from the text that was sent. A
  transcription uploads one inline recording, refusing a URL rather than fetching it for the same
  reason an image result is not downloaded; `verbose_json` timestamps arrive as one `application/json`
  `Part::Data` rather than being flattened into prose, and its usage is read as either tokens or a
  duration in milliseconds, so a transcript that reported none stays unreported instead of zero.
  Neither route streams: each has its own dialect to parse, so `generate_stream` says that rather
  than quietly returning the whole answer.

- One embedding route: `EmbeddingsOptions` for `POST /embeddings`, served through `Embedder` rather
  than the generator's door, because a batch of documents is not a conversation. A document is read
  as its text parts and anything else is refused at `input[i]` — this endpoint embeds text, and
  flattening an image into its caption would be a request the caller did not make — and an empty
  batch is refused before dispatch, because the door compares vectors with documents and zero of each
  agrees. The vectors are sorted by the wire's `index` before they are returned, because
  `EmbedResponse::vectors` promises input order and the wire does not; `usage.prompt_tokens` becomes
  `input_tokens`, with no completion tokens and no price, since this endpoint reports neither.
  `encoding_format` is fixed to `float`: asking for `base64` would only mean decoding the same
  floats on the way in.

- One decision route: `DecisionsOptions` for `POST /decisions`, served through `Decider`, with text
  input and predicate, choice and score questions answered in order. Choice and score verdicts keep
  their confidence and candidate distributions, while a refusal keeps `reason: None` because the
  wire states no reason. A short answer, an out-of-range probability or a boolean choice is refused
  rather than reattributed, clamped or coerced; unreported usage stays unreported.

- `examples/openai/`: one example that runs every route against a live key, with a module that
  prints what each answer carries back — both identifiers, the token totals, the cache split, the
  reasoning tokens and every part. The readings differ by route on purpose (only `/responses` names a
  response object; a clip reports characters rather than tokens), which is easier to see printed than
  to argue about in the mapping code.
- `benches/openai.rs`: the mapping measured at the shapes a conversation has. ~77µs to build a
  200-message body, ~14µs to parse a 256-item response, ~0.4µs per streamed frame against ~0.3µs for
  `serde_json::from_str` alone — linear in frames, not in the size of the conversation.

This driver has no video route and no chat-completions dialect: routes it does not serve are absent
from the public surface rather than stubs answering `Unsupported`.

## 0.1.0-rc.1

The first release candidate. Everything below is new; there is no earlier version to
differ from.

The crate is published as `purr-kit`, not `purr`: the shorter name belongs to a SMILES
parser on crates.io that has held it since 2020 and cannot be released. The module names
inside the crate are the ones the design documents use.

### Modules

- `error`: one `Error { kind, field, message, retry_after_millis }`, with `ErrorKind`
  closed so a caller can match on it.
- `message`: `Message`, `Content`, `Part`, `ToolCall`, `ToolResult`, `ToolName`,
  `ToolDefinition`, and the arguments a model sent, kept as the bytes it sent.
- `inference`: model identity and capabilities, `ModelRequest` and `GenerateResponse`,
  a `Stream` of events, embeddings, decisions, and the accounting a call returns —
  `Usage`, `Details`, `Money`, `Outcome`, `Receipt`. `Provider` is the door an
  application calls; `Generator`, `Embedder` and `Decider` are the doors a driver
  implements.
- `sandbox`: four independent boundary dimensions — files, network, environment,
  resources — and what a backend reports it can enforce. A boundary the mechanism cannot
  keep is `Err` where the instance is built, never a weaker boundary that runs.
- `tool`: `Tool`, `Registry`, `Binding`, and a capability as a trait with a name.
  A tool receives the capabilities it declared and nothing else.
- `skill`: `Skill`, `SkillName`, `Query`, `SkillIndex`, `Sources`, and a warning when a
  skill's name disagrees with its directory.

### Features

- `skill-directory`: `skill::index::Directory`, a catalogue read from a directory of
  `SKILL.md` files and ranked with BM25 over the name and the description, and `Live`, the
  same catalogue rebuilt outside the lock and swapped in whole.

  This is the only implementation that ships. `default = []`, and the core's dependency set
  is `serde`, `serde_json` and `async-trait`; `tests/core_dependencies.rs` holds both
  claims.

### Not here

No loop, no store, no session, no provider client, and no tool. A driver for a model
provider belongs in `inference/driver/` behind a feature, a sandbox host in
`sandbox/host/`, and neither exists yet. An application writes the ones it needs.

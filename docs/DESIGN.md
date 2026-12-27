# zot-speaks — design and internals for developers

Rationale and mechanics that a user installing the extension does not need. For what the
extension does and how to run it, see [../README.md](../README.md).

## How it works

* Zot Extension Protocol: JSON-lines over stdin/stdout — `hello` → `hello_ack` →
  `register_command` (`tts`, `tts-settings`) → `subscribe assistant_message, turn_end,
  user_prompt_submit` → `ready`.
  Panels use `open_panel` / `panel_render` / `panel_close` with `panel_key` events.
* Inference: `gradium/phonon-31m-en`, `Quant::F32`, `DeviceKind::Cpu`, loaded once on a
  background thread; `stream_with` yields mono float PCM chunks so time-to-first-audio is
  independent of utterance length.
* Text: what a voice cannot read is taken out before `stream_with` sees it. `tts::spoken_text` drops a
  ` ``` ` block whole, drops a line starting with `|`, takes the one-to-six `#` marker off a heading line
  and puts a full stop on it so the voice takes a breath after the heading, replaces the leading `>` of
  a blockquote line with the word Quote once for a run of consecutive quoted lines (the word names the
  quote and is the breath where the marker sat), and drops every inline code span wherever it sits, on
  its own or inside a pair of
  parentheses (ADR-0039, which supersedes the gloss rule ADR-0031 recorded and the flag-hyphen rule
  ADR-0036 added). Nothing that only appears in a span is pronounced, so whatever an agent wants
  heard has to be in the words it writes around the spans, and a pair of parentheses holding no
  words is dropped as well: it is what a deleted span leaves behind, not a beat the voice can
  breathe at. Backticks are paired, so a line with an odd number of them keeps its tail instead of
  eating the rest of the message. One span is the exception: a span holding nothing but a term the
  glossary below can pronounce.
  The glossary speaks for coding lingo (ADR-0053): the word `stderr` is handed over as "standard error",
  `stdout` as "standard output" and `stdin` as "standard input", which are words a voice can pronounce.
  Over prose it runs last, after the rules above. It is also the exception to the span rule, the owner's
  ruling of 2026-11-30 on ADR-0053: a span holding nothing but a term is spoken as its phrase, and a
  parenthesis pair holding such a span holds words and is kept. A span whose line already says the phrase
  is dropped as before, so the house shape of a gloss is never heard twice: "standard error (`stderr`)"
  is read as "standard error". There the alternative to the phrase is silence anyway; in prose the
  alternative is the lingo itself, so prose is always glossed. A term is matched only as a whole word of
  its own, whatever its capitals, so `stderr-only`, `stderrno`, `stderr's` and `ZOT_SPEAKS_STDERR` are
  read as written, and a span holding more than the term is code rather than a name, so it stays silent,
  as does a term inside a fenced block. What the agent wrote around the term goes back on the phrase, so
  a full stop that closed the term is still the breath after it. The list is a constant in `src/tts.rs`
  and the owner's to grow; it has no setting and no panel row, for the reason ADR-0031 decision 5 gives.
  It is called in `zot_speaks::queue`, where every utterance passes before the pipeline is asked to
  speak it — auto speak, `/tts`, `/tts <text>`, a panel audition — and an utterance with nothing
  speakable left in it is never handed to the pipeline at all (ADR-0047). The filter is small because
  `ptts`'s own `preprocess::normalize_text` does the rest: braces, square brackets, `*`, list bullets,
  arrows and emoji arrive as whitespace, and so do two or more hyphens in a row; `(` `)` `;` arrive as
  a comma mid-text and are dropped at the end, so the text ends on its last word; a `#` before a
  number reads as the word number, while a `>` and a single hyphen arrive verbatim.
  Both halves are printed by
  `cargo run --release --example spoken_text_probe`: the block ` ```rust let x = foo(bar); ``` ` reaches
  the tokenizer as `'''rust let x equals foo, bar, '''` unfiltered and as nothing after the filter, a
  markdown table arrives carrying its pipes, `## The gates` arrives as itself and as "The gates." after the
  filter, "Run the formatter over all targets with the provided command `cargo fmt --all -- --check`."
  arrives as 'cargo fmt all check' with the flag's double hyphens dropped, and arrives as "Run the
  formatter over all targets with the provided command." after the filter, the heading
  `## Run the formatter (`cargo fmt`)` arrives as `Run the formatter.` and the
  quoted line `> The owner wrote this` arrives with its `>` and arrives as "Quote. The owner wrote this",
  and `Today it goes to stderr in three sentences, and stdout carries the answer.` arrives carrying both
  names and arrives as "Today it goes to standard error in three sentences, and standard output carries the
  answer.", while the span `` `stderr` `` arrives as `Run 'stderr' now` and arrives as "Run standard error
  now": the backticks reach the model as a quote around a name it cannot read. The block `` `standard
  error (`stderr`) is one phrase, and stderr-only is one word.` `` arrives as "standard error is one phrase,
  and stderr-only is one word.": the exact form is taken out because the line already says the phrase, and
  the compound is the agent's own word.
* Audio: the volume dial is applied inside the synthesis chain — `Gain` in decibels, then a `Limiter`
  holding the utterance under −1 dBFS — before the first chunk leaves the model. Each chunk is
  converted to mono s16le and written to the stdin of `ffplay`, the one external program this
  extension needs:
  `ffplay -nodisp -autoexit -loglevel error -f s16le -ar 24000 -ch_layout mono -`, plus
  `-af atempo=<speed>` whenever the Speed row is off `1.0x`. ffmpeg is a prerequisite, not a
  preference (ADR-0019): `paplay` was dropped along with `ZOT_SPEAKS_SINK`, because a second player
  meant a capability ladder that could quietly discard the speed you had set.
  `afplay` is not a candidate: it reads files, not a pipe, so using it would mean synthesizing the
  whole utterance before hearing any of it.
* Writes are paced to real time with a 40 ms lead, which is what keeps time-to-first-sound low and
  the player's buffer small.
* Stop is cooperative: the `SpeechStream` is dropped and the player's stdin is closed (EOF). An
  utterance that ran to its end gets to drain whatever the player holds; one that was cut short gets
  a 150 ms grace and is then killed rather than left orphaned, because `ffplay` sits on an SDL audio
  buffer. A player that gives up on its own is reported with its
  own words as a notification; one killed on purpose is not. `ffplay`'s exit status is not trusted:
  measured with n9.0.2, an unopenable audio device, an unreadable input and an unknown filter each
  exit **0**, so its stderr is read whatever the status claims and only its fatal lines count as
  failure — the warnings a healthy PipeWire box writes to the same pipe stay silent.

## The settings panel

```
> Voice        Everly  (37 ready of 37 en voices)
  Volume       55%
  Speed        1.0x
  Temperature  0.30
  Auto speak   off
```

Keys: `↑`/`↓` move the cursor · `left`/`right` (or `-`/`+`) adjust the focused row — a
**Volume or Speed change then says the selected voice out loud at the new level or rate**, so a
level and a rate are something you hear rather than a number you read, and on **Temperature** they
start that row explaining itself out loud, repeating while it stays selected (see *The Temperature
row explains itself*) · on **Auto speak** they step that row around its three values (`off` →
`on · here` → `on · everywhere`) · `enter` on the
**Voice** row opens the picker · `s` speaks the last agent message in the selected voice · `esc`
closes the panel from either view — Esc is the host's own binding, applied before an extension is
asked — while **`b`** is how the voice picker returns to this view. A pinned
voice is marked on the Voice row (`Everly ★`).

The footer names what the panel cannot show by itself — `enter`, `s`, `f`, `b`, `esc`, and the
left/right that adjusts a dial — and says nothing about `↑`/`↓`: a cursor that moves under them needs no
legend (the owner's ruling, ADR-0021). The panel's last row belongs to the body and names what is
running:
`zot-speaks v<version>`, taken from the build itself and right-aligned, so it reads as a caption and
not as a sixth setting. Installing an update is the main way this extension changes under someone, and
the panel is where you find out whether it landed. Like the body, every footer row stays within 70
columns, so moving the cursor never changes the panel's height; the caption is padded to exactly that
width, so it never wraps either. Every body row is held to that cap by one check at the edge of the
panel rather than by each row builder clipping its own tail, and what overflows loses the end of its
value, marked with `…`. The cap is 70 columns, and since zot 0.4.91 it drops to the width the host
reports in its `panel_resize` frame, so a terminal narrower than 70 gets rows that fit it instead of
rows zot splits into extra screen rows. A footer is never clipped, because a clipped footer would drop
a key hint, so the longest of them can still take a second row on a narrow terminal.
In the main view the label column is what gives way first: it is sized to the
longest label there is (`Temperature`, 11 columns), because a long voice name is rarer than a long
label. It sits in the body rather than in the footer because a footer is one
string: zot prints a newline inside it while still counting it as a single row, so each repaint left a
row of the previous frame standing under the panel.

Voice picker — every **English** catalog voice in three blocks separated by a blank line (pinned
favorites, ready voices, not-yet-downloaded voices), in two columns:

```
Choose a voice (4 ready of 37 en voices)

  ★ 1 favorite
> Everly                     │ female · Middle-age · en-us

  3 ready
  Harper                     │ female · Adult · en-us
  Juniper                    │ female · Young Adult · en-us
  Miles                      │ male · Young Adult · en-us

  Alfie                      │ male · Young Adult · en-gb  (not downloaded)
  Captain Silas Blackwater   │ characters  (not downloaded)
  The Thing Under the Stairs │ characters  (not downloaded)
  ...

  not downloaded — fetch it once:
  ./ptts --voice "Alfie" "hi"
```

Picker keys: `↑`/`↓` move (and preview) · `enter` picks · `s` speaks the last message in the
highlighted voice · **`f` pins or unpins the highlighted voice as a favorite** · `b` returns to the
main view; `esc` closes the panel, because the host spends
Esc on closing before the extension ever sees it.
`f` moves only that one voice: it drops to the favorite block at the top (or back out of it), the
rest of the list keeps the catalog's order, and the cursor stays on the voice you pressed it on.

The name column widens to the longest name in the catalog (English names reach 26 characters),
so the `│` delimiter always lands in one column and metadata never collides with a name. The
block under the list is always exactly two rows — descriptions are wrapped and truncated to the
panel's own width by the panel itself — because a frame of a different height would make zot re-center
the panel and the whole list would jump every time the cursor moved.

`enter` selects a **ready** voice and returns to the main view. A `(not downloaded)`
voice is greyed and shows the exact `./ptts` command that would fetch it; selecting one
is a safe no-op (the panel stays open and your saved voice is unchanged). To make the
whole English catalog ready, run the bootstrap in *Local-only by design* below.

### Voice previews

The picker is chosen by ear: moving the cursor speaks the voice it lands on.

```
Hello, my name is Juniper. Warm, expressive voice with a bright, agile delivery…
```

* The line is always `Hello, my name is <name>. <description>`, and only whole sentences of the
  description are read — at most 160 characters of them, falling back to whole words when a
  description has no full stop. A preview is a sentence or two, not the whole catalog entry.
* Moving again cuts the previous preview off within a few tens of milliseconds, so the voice you
  just passed is gone before the new one starts.
* Holding a key and walking past five voices does not queue five auditions: only the voice the
  cursor finally stops on is spoken.
* A `(not downloaded)` voice has no embedding to synthesize, so landing on it goes quiet instead
  of leaving the previous voice talking — and it is never selected.
* `s` speaks the **last agent message** in the highlighted voice: a longer audition than an
  introduction, in a voice you have not committed. `b` back to the main view, or closing the
  panel, stops whatever is speaking.
* `f` re-auditions the voice it just pinned — hearing it is how you know the pin landed.
* On the main view a **Volume** or **Speed** change is followed by the selected voice saying its own
  name at the new level or rate: the same short line at 40% and at 90%, at 0.8x and at 1.4x, is a
  faster way to choose than reading a number. Temperature gets no such audition, because it is
  neither a level nor a rate — it changes *which* take you get, and a name-only line cannot show
  that. It is spoken about instead, out loud.

### The Temperature row explains itself

Temperature is the one setting a number on a row cannot explain, so while the **Temperature** row
holds the cursor the panel keeps saying what it does, in the voice you selected:

```
Temperature adds variety to how a sentence is pronounced.
```

* It starts when the cursor arrives on the row, and it goes on repeating. What bounds it is the row
  being selected, not a number of repetitions.
* An arrow on the value does not restart the sentence already running. The **next** repetition is
  synthesized at the value you just stepped — which is the point: the same sentence heard at `0.30`
  and then at `0.70` is the demonstration as well as the explanation.
* It ends when the cursor leaves the row, when the panel closes, when `/tts stop` is asked for, or
  when anything else speaks: `s`, another row's audition, an auto-spoken answer.
* Leaving the row and returning starts it again, so an interrupted row is not permanently silent.

The panel schedules no audio and owns no timer. It asks for the repeat and remembers that it asked
(`Preview::Explain`); the queue loop (`zot_speaks::queue::speak_queue`) is what repeats the line,
re-reading the live settings before each repetition, until a Stop, a newer request, or an unplayable
line ends it — so a broken player cannot turn an explanation into an endless retry.

## Settings

Settings persist to `<data_dir>/settings.json` (written on the first run with a sensible
default voice, then on every change), so voice / volume / speed / temperature / favorites /
auto-speak survive across sessions and are picked up by the next `/tts`.

`zot_speaks::settings::SettingsStore` is the only code that opens that file. It is handed the
directory at the handshake, names the file itself, and reports a fault instead of deciding where a
message goes. A file that is not there is the first run, and no fault. A file that is there and
cannot be read or parsed is shown as one red row at the bottom of the `/tts-settings` panel, in place
of the version caption — `Settings unreadable. Check error logs.` — with the reason on the
extension's own log line, where `zot ext logs zot-speaks` shows it. Such a file is left as its owner
wrote it: the session runs on defaults, and nothing is written over a file this extension could not
read. A write that fails says `Settings unsaveable. Check error logs.` until a write succeeds, and a
host that names no directory says `No settings dir. Check error logs.` for the whole run.

`data_dir` is the extension's own installed directory — `<project>/.zot/extensions/zot-speaks`,
or `$ZOT_HOME/extensions/zot-speaks` for a global install — so that file lives beside its
manifest and travels with the directory.

```json
{
  "voice": "Everly",
  "temperature": 0.3,
  "volume": 0.55,
  "speed": 1.2,
  "favorites": ["Everly", "Juniper"],
  "auto_speak": false,
  "auto_speak_projects": {"/work/repo": true},
  "settings_version": 2
}
```

* **Voice** — chosen from the local voice catalog (see *Which voices show up*); passed to the
  model as `SpeechOptions.voice(name)`.
* **Volume** — a dial from `0%` to `100%` in 5% steps, default `50%`, and the dial means what it
  always meant: `50%` is unity, the voice at its own level, `100%` is twice its level, `25%` half of
  it, `0%` silence. What changed is where that scaling happens: it is now a **gain stage and a
  limiter** inside the synthesis chain instead of a multiplier and a hard clamp in the writer. The
  dial's factor is handed to `Gain` as decibels (`100%` is +6.02 dB, `25%` is −6.02 dB), and a
  `Limiter` follows it with a 3 ms lookahead, a ceiling at −1 dBFS and a 100 ms release.

  The difference is measurable on one fixed take (voice Alfie, `ZOT_SPEAKS_SEED=42`, one 4.2 s sentence, whose
  raw peak is 0.796 FS). At `100%` the old scaling drove 349 samples onto full scale, 13 of them in a
  row, and left them flat there; the limiter leaves **0** samples at the ceiling and no flat run, with
  the peak at 0.891 FS (−1.00 dBFS) instead of pinned at 1.000 FS. Holding the peaks costs 1.7 dB of
  average level on that take (rms −14.70 → −16.37 dBFS) and leaves the crest factor a little more of
  itself (5.43× → 5.87×). On the rungs measured, `25%` and `50%`, the two paths agree sample for
  sample (peak 0.796 FS, rms −20.60 dBFS): the limiter is idle there, because the peak is already
  under its ceiling. It starts engaging on this take just above `55%`. The s16 writer still clamps,
  as a last resort rather than as the part that shapes the level.

  The limiter's release is deliberately far longer than its lookahead: the window that decides a
  sample's gain starts one sample *after* the sample it governs, so an isolated peak is caught by the
  attenuation still being held from the samples around it. A release shorter than the lookahead lets
  such a peak through at full gain, which is measured in a unit test rather than asserted.
* **Speed** — a ladder from `0.5x` to `2.0x` in `0.1` steps, default `1.0x`, stored as the plain
  number you would say (`1.2`). It is a **player** setting, not a model setting: Phonon always
  synthesizes at its own natural rate, and the player is asked for the tempo — `ffplay` through
  ffmpeg's `atempo` filter (`-af atempo=1.2`), which stretches time without shifting pitch. A value
  hand-edited off the ladder (`3.5`) is honoured as the nearest rung and announced, not discarded.
  The real-time pacing of the PCM writer follows the rate asked of the player, so a faster request
  drains faster instead of starving it.
* **Temperature** — how much random noise Phonon puts into generating the speech, `0.0`–`1.0`,
  passed per request (`SpeechOptions.temperature`). Phonon renders speech by **flow matching**:
  it speaks one short frame at a time, and for each frame the model starts from seeded noise and
  shapes it into the next bit of speech. Temperature sets how strong that noise is — exactly,
  the noise is Gaussian with standard deviation `sqrt(temperature)`. This is the upstream
  explanation from [xn-ptts issue #254](https://github.com/gradium-ai/xn-ptts/issues/254#issuecomment-6437586855);
  the ladder it describes, for the default model:
  * `0` removes the noise: one fixed reading per text and voice, and the seed has no effect.
  * Raising it lets timing, pitch and emphasis vary more, so two seeds give more different
    takes. The upstream default is `0.3`, which we keep; from roughly `0.6` up the variation
    becomes clearly audible.
  * Too high and words start to slip: that begins around `2` for the default model, and by `5`
    the speech is often garbled. Other models may differ. Negative values are rejected.

  Each utterance is synthesized from its own noise seed — one per request, counting up from a base
  drawn when the extension starts — so the same sentence spoken twice is two takes, and the line the
  Temperature row repeats while you hold the arrow really does change as you step it. Setting
  `ZOT_SPEAKS_SEED=<n>` pins that base, which replays a run's utterances in order; at temperature `0`
  there is no noise for the seed to vary, so repeats there are identical by design. A pinned base also
  decodes each frame on the generating thread (ptts's `inline_decode`), so a replay is bit-for-bit
  identical rather than merely close — at some speed, since decoding no longer overlaps sampling; an
  unpinned run leaves that overlap on.

  So temperature is neither loudness nor speed — it is the knob for "say that again
  differently", not for "say it louder". The panel clamps it to `0.0`–`1.0`, which keeps the
  settings inside the usable part of that ladder and the degradation regime out of reach.
  Further reading named in the same reply: [How to generate text](https://huggingface.co/blog/how-to-generate)
  (temperature on discrete next-token probabilities), [Continuous Audio Language Models](https://arxiv.org/abs/2509.06926)
  §4.5 (defines it exactly as `sqrt(temperature)` noise for continuous audio frames), and
  [Glow](https://arxiv.org/abs/1807.03039) §6 (an early noise-temperature flow model, but it
  multiplies the standard deviation by `T` itself, so its numbers are not comparable to these).
* **Favorites** — voices pinned with `f`, stored as names, listed in their own block at the top
  of the picker and marked with `★` on the Voice row.
* **Auto speak** — speak the last agent message when the agent finishes, for the project the
  session is in. The row is a ring of three values and the arrows are the only way to move it; the
  two fields below are how those three values are stored, nothing more (`auto_speak` is the default
  every project follows, `auto_speak_projects` holds the projects that answer for themselves).
  A project that agrees with the default stores nothing, so the file lists only exceptions.
* **`settings_version`** — how the numbers in the file are read. v1 files stored `volume` as the
  gain itself (`0.0`–`2.0`, `1.0` = unity); reading one halves it, which is the dial that produces
  the same loudness, so `1.1` becomes `0.55` and nothing sounds different after an upgrade.

### Auto speak

With auto-speak on, the extension subscribes to `turn_end` as well as `assistant_message` and
speaks the cached message when the agent finishes. The stop reason is what makes "finished" mean
something: `turn_end` fires for **every** model step, so a step that ends in `tool_use` is still
working and stays quiet, and the step that produced the answer is the one that gets read out.
The host's own vocabulary decides the name — zot reports the final step as `stop: "end"`, older
documentation still shows the provider's `end_turn` — so the gate lists the reasons that
mean *not finished* (`tool_use`, `error`, `aborted`, `cancelled`, `refusal`, and the empty reason
that arrives with a `turn_end` carrying no stop at all) and treats everything else as an answer.
Guessing the other way round would mean silently never speaking, which is the worse way to be
wrong about a host's names.

Which message is read out follows the **session** whose turn ended. One extension process serves
every session of a project and zot sessions are long-lived, so the cache keeps the latest message
per `session_id` (zot names it on both `assistant_message` and `turn_end`) and a `turn_end` may
only read out what *that* session last said. Otherwise a session you had moved on from would speak
its last answer over the one you are listening to, or a session that never said anything would
speak whatever the other one left in the cache. `/tts` and the picker's `s` are the deliberate
exception: they are you asking for what you last saw, so they read the newest message in the
process whichever session wrote it.

It is scoped per project, because the project you are listening to and the project you are typing
in are not always the same thing. The row cycles, in both directions:

```
  Auto speak   off              quiet here, and no project is on by default
  Auto speak   on · here        this project speaks; the default is still off
  Auto speak   on · everywhere  every project speaks unless it says otherwise
```

`off → here → everywhere → off` for the right arrow, the reverse for the left. Because the row is
the whole storage, a step can only land on one of those three: `here` turns the default off and
records this project as an override, `everywhere` turns the default on and drops this project's
override, `off` turns the default off and drops it too. Two consequences worth knowing: an override
written by one project's `here` is what makes that project speak while everything else stays quiet,
and stepping a project off also steps the default off, so a project that was speaking only because
it followed `everywhere` goes quiet with it. A project whose answer agrees with the default stores
nothing, so the settings file lists only genuine exceptions and a new project inherits the default.
The project is the `cwd` zot reports on `hello_ack` and on every event frame, canonicalized, so the
same directory reached two ways is one entry — and a panel left open follows the session when that
cwd moves, rather than going on editing the project it happened to open in.

## A new message outranks the talk it follows

The extension subscribes to `user_prompt_submit` next to `assistant_message` and `turn_end`, and on
it sends the same `Request::Stop` that `/tts stop` asks for. The host fires the event the moment it
accepts what was typed, before that input is appended or queued, which is the earliest moment
anyone can know the user has moved on. An utterance that answers the message they just replaced has
nothing left to say, and talking over them is the one thing a reader no longer needs.

Four properties of it are worth knowing, because they are what the harnesses guard:

* **Every kind of talk.** An auto-spoken answer, a `/tts`, a voice audition in the picker, the
  Temperature row's repetition: all of them share the playback queue, and a Stop ends what is in it.
  A request queued but not yet started is dropped rather than started, because `coalesce` ranks a
  Stop above everything already in the queue — so an answer that had not gotten its mouth open yet
  never opens it.
* **Silent.** No note is written. Typing the message is the reason, and a footer for every message
  would be noise; `/tts stop` reports because it was asked for by name.
* **No setting, on purpose.** There is no row for it and none is planned (ADR-0026). A row that can hold only
  one value documents a mode nobody asked for, and one process serves every project: a prompt typed here can cut
  an utterance being read there, so an honest *never interrupt* would have to be scoped per project the way
  auto-speak is, for a behaviour whose only cost is speech nobody asked to keep. Reopening it starts with a user
  asking for that mode.
* **Cooperative.** The `SpeechStream` is dropped at the next chunk boundary and the sink's stdin is
  closed, which is where `Sink::finish` grants its bounded grace before killing a player that will
  not take the hint. How long that takes to reach the pipe is chunk pacing plus the pacing sleep of
  the chunk already written: measured 94–1716 ms across five runs in `dev/test.sh`, which asserts 2000 ms as
  the ceiling. The audible tail is longer than that, because the player has already been handed
  audio it intends to play.

## Local-only by design

`zot-speaks` **reads** the Hugging Face cache; it **never downloads** models or voices at runtime.
This is a deliberate design choice, not an accident:

* `ptts` is built with its **`hf`** feature (cache resolution) and deliberately **not**
  its **`hub`** feature. `hub` pulls `ureq → rustls →` platform TLS / assembly crates (`ring`,
  `blake3` AVX2 asm), but runtime downloads are
  simply not wanted here.
* Consequence: a voice or model that is not already in the cache is simply unavailable;
  the extension reports it instead of fetching it.

### Cache location precedence

Model and voice snapshots are looked up under the first of:

1. `$HF_HUB_CACHE`
2. `$HUGGINGFACE_HUB_CACHE`
3. `$HF_HOME/hub`
4. `$XDG_CACHE_HOME/huggingface/hub`
5. `$HOME/.cache/huggingface/hub`

### Which model snapshot, when the cache holds several

One model can have two snapshots in one cache: a cache warm fetches the revision the `ptts` release
running it names as its default, and another release names another. The extension does not leave the
choice to a directory listing. It loads the revision named in `src/tts.rs` as `MODEL_REVISION`, today
`92741c5b…`, which is what `ptts` 0.10.1 and `just fetch-model` fetch. A cache holding some other
snapshot and not that one still speaks — it uses what it has, the same one on every run, and says once
on stderr what it loaded:

```text
zot-speaks: loading revision 8c64b55ec301728e2d1695bfea87a08a267d0c2d, not the revision this build names (92741c5b07d085ff840e26fea8ce43110b87852f); its levels and timings are unmeasured here
```

`just cache` reports the snapshot the extension will load, and names it as a fallback when it is one.

### One-time bootstrap

`just bootstrap` fills the cache the extension then reads (`just fetch-model` and `just fetch-voices`
are its two halves; `just cache` reports the result). Underneath they are the `ptts` CLI and
`dev/prefetch-en-voices.sh`. `just fetch-ptts` is what puts that CLI where both fetch recipes look
first — `./ptts` in the clone — at the version `Cargo.toml` names, checked against the upstream
release's `SHA256SUMS`; which model commit a cache warm resolves is decided by that library, so a
stale helper warms the cache with an older release's weights. The same thing by hand is:

```sh
ptts --voice Miles "warm up"                   # fetches model + one voice together
# or explicitly, with the huggingface CLI:
hf download gradium/phonon-31m-en
hf download gradium/phonon-voices voices.jsonl voices/<file>.safetensors
```

To make the **whole English catalog** ready in one go, the companion script reads
`voices.jsonl` straight out of the cache, skips what is already there, and synthesises once per
missing voice so `ptts` fetches that voice's embedding:

```sh
dev/prefetch-en-voices.sh                      # every en voice not yet cached
dev/prefetch-en-voices.sh Alfie "Captain Silas Blackwater"   # just these (by name or voice_id)
VOICE_LANG=fr dev/prefetch-en-voices.sh        # other languages, explicitly
```

Do this before starting zot, or restart zot afterwards: an extension that is already running has
already read its catalog, so it keeps the availability it saw at startup.

### Which voices show up

Two filters decide what is offered:

1. **Language.** The model is `gradium/phonon-31m-en`, an English model, so `zot-speaks`
   only offers catalog entries whose `language` is `en` (`tts::MODEL_LANGUAGE`). Foreign
   voices are ignored **even if already cached** — the picker stays readable and the model
   is not fed embeddings it cannot use.
2. **Local availability.** The snapshot carries a full `voices.jsonl` (name, voice_id, filename,
   language, locale, gender, age, description), but a voice only becomes *selectable* once its
   embedding `.safetensors` is present locally, because that is the only way to register it without
   a download. Not-yet-downloaded voices are still listed in the picker, marked `(not downloaded)`,
   with the `./ptts` command that would fetch them. That availability is decided when `zot-speaks`
   starts: the catalog is read once, at startup, so a voice you fetch while zot is already running
   joins the picker on the next zot start, not in the session that fetched it.

## Tuning the inference

**`ZOT_TTS_THREADS=<n>`** sets how many worker threads inference may use. It is asked of `xn`, the
crate `ptts` computes through: `xn::set_num_threads` stores the width, and `xn` builds its own worker
pool at that width the first time it is used. A run that never asked falls back to
`RAYON_NUM_THREADS`, or to the processor's logical count; ADR-0052 is the dated record of which
revision of `xn` that was read from, and of the file and line in it.
That fixing is why the pin is read once, on the thread that starts the load, and asked there before any
inference happens rather than per request.

The default is one worker per **physical** core: the distinct (`physical id`, `core id`) pairs in
`/proc/cpuinfo`, clamped to what `available_parallelism()` reports — 8 here, on a Ryzen 7 7800X3D with 16
logical CPUs. A kernel that names no core ids (some ARM ones do not) gets the logical count instead.
`ZOT_TTS_THREADS=<n>` overrides the rule with any positive number, larger than the core count if you know
your box better; `0` or a value that does not parse is not a pin, and the rule is used without saying so.
Until 2026-11-29 the same call also exported `OMP_NUM_THREADS` and two `ORT_*` variables into the
process. Neither has any reader in this dependency tree (there is no ONNX Runtime in `Cargo.lock`), and
`OMP_NUM_THREADS` was measured as a pin that moved nothing: identical timings at 8 and 16, which is what
ADR-0016 recorded.

Measured through the extension's own library path (`examples/stream_smoke.rs`, one 8.00 s utterance, 3
reps per point): time to first sound 29–32 ms at 8 workers, 33–39 ms at 4, 49–52 ms at 16, 83–102 ms at 2,
and 505–515 ms / 547–597 ms / 923–959 ms / 801–837 ms end to end for those counts. One worker per logical
CPU is the worst point on an SMT box — a hyperthread adds dispatch and no throughput to a vectorised
gemm. The same rule through the `ptts` CLI on the shipped `Quant::F32` weights (7.68 s sentence, voice
`Miles`, seed `42`, temperature `0.3`) reads 33–35 ms at 8 threads, 38–40 at 4, 44–57 at 16, 103–115 at 1.
Peak RSS stays in a 300–380 MB band at every count tried — 301–308 MB at 1 worker, 334–341 MB at 8 and
320–336 MB at 16 in the most recent three-run pass — so this knob is about latency rather than memory: a
single worker is the quietest setting measured here and two to three times slower to first sound.

Why there is no sibling `ZOT_SPEAKS_QUANT`, and what quantization would buy, is in
[Quantization.md](Quantization.md).

## Naming and installed state

The manifest `name` in `extension.json` must match the `name` the extension sends in its own
`hello` frame (`main::NAME`), and the state file lives inside the
installed directory. Moving the extension therefore means renaming the installed directory, which
carries `settings.json` along:

```sh
mv ~/.local/state/zot/extensions/zot-speaks ~/.local/state/zot/extensions/<new-name>
```

Installing two directories that both register `/tts` gives first-come-first-served shadowing: one
of the two commands is silently dead, and the newcomer starts from an empty state file.
`zot ext logs` keys on the manifest name, so a rename starts a fresh log. `zot ext remove` accepts
either the manifest name or the directory name.

What a note says never repeats that name: the host labels a note with the extension that wrote it,
so `/tts` reports `playback unavailable (model failed to load)` rather than naming the extension
inside its own sentence (ADR-0049). The prefix survives only on stderr, where nothing labels the
writer — the settings, voice-catalog and model-revision diagnostics.

## Build and test

```sh
just build      # -> target/release/zot-speaks, the binary extension.json execs
just test       # unit tests: settings, voice catalog filtering/ordering, panel state machine
just smoke      # real inference: synthesise a phrase, report time-to-first-sound
just lint       # cargo clippy
```

`just` wraps cargo, one recipe per command; run the cargo commands directly if you prefer.

Use the **release** build for live playback. The debug build generates audio slower than real time
and would stutter playback; the release build runs at about realtime. See `Cargo.toml`
`[profile.release]` (`opt-level=3`, `lto`, `panic="abort"`).

### Installing what you built

`just install-ext` stages `extension.json` plus the release binary in a scratch directory and
gives that to `zot ext install`, which copies it to `$ZOT_HOME/extensions/zot-speaks/`. Build
first, install second — zot does not build anything itself.

Do not overwrite `./zot-speaks` in place while zot has the extension loaded: the file is being
executed and the write fails with `ETXTBSY`. Write to a temporary name and rename into place, or
install a fresh copy.

`cargo` needs a writable `CARGO_HOME` and `CARGO_TARGET_DIR`. If `~/.cargo` is not writable, point
them somewhere you can write, run `cargo fetch` once with network, and build with `--offline`
afterwards. An offline build that reports `no matching package named \`ptts\` found` is missing its
crate cache, not a source problem.

## Known limits and open questions

* **Speed rides on ffmpeg's filter, not on the model.** Phonon exposes no native tempo control, so
  `atempo` (see the *Speed* setting) is what makes the dial mean anything, and it is a linear
  time-stretch: it cannot repair prosody, and the artifacts it does introduce are ffmpeg's. A
  player-independent stretch (WSOLA or a phase vocoder in our own write path) would free the setting
  from `ffplay`. Not scheduled.
* **Quantisation is measured, and declined.** The Rust API exposes `Quant` (`q8_0`, `q4k`, CPU-only)
  and `ptts` exposes `--quant`; this extension uses `Quant::F32`. On this box `q8_0` saves about 50 MB
  of peak memory and costs the first sound — roughly 4 ms at 8 threads, 15–17 ms at 16 — so it is
  neither shipped nor exposed. [Quantization.md](Quantization.md) holds the matrix, the controls, and
  the recipe for re-measuring on a box where memory binds instead of latency. Note that a quantised
  build needs the matching weights file locally: the extension reads the cache and never downloads
  one.
* **Auto speak needs a session that outlives its turn.** `turn_end` and `shutdown` arrive together
  when zot is run one-shot (`zot -p "…"`, or a prompt on a pipe), so there is no time left to
  synthesize and play before the host tears the extension down; auto speak is an interactive-session
  feature. `/tts` in a one-shot run is cut off the same way.
* Mono, 24 kHz output, piped to `ffplay`; ffmpeg is a prerequisite (ADR-0019); CPU inference only.
* **macOS playback has not been heard on a Mac by this project's CI.** The `ffplay` path is real and
  its contract is tested against a stand-in player, but first sound, stop tail and any SDL behaviour
  on macOS are a human check on real hardware.

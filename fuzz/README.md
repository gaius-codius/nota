# Fuzzing

`fuzz/` is a separate Cargo workspace (it is excluded from the root one), so
`cargo nextest` doesn't run it. It is for occasional long runs with AFL++
through `cargo-afl`. CI builds the targets with `cargo afl build --locked`,
so they keep compiling, and runs clippy on them, but doesn't fuzz on a PR.
The weekly fuzz workflow (`.github/workflows/fuzz.yml`) gives every target
five minutes of fuzzing on the seeds `make_seeds` writes. Its
`Cargo.toml` copies the root workspace's lint table, which a separate
workspace can't inherit; keep the two the same. The pre-push hook runs the
same clippy. CI sets
`RUSTFLAGS="-C target-cpu=x86-64"`, which cargo-afl appends after its own
`-C target-cpu=native`, and rustc uses the last one: the job's cached
`target/` can come from a runner with a different CPU, and build scripts and
proc macros built for a newer CPU crash with SIGILL on an older one. When a
change to the recorder's dependencies makes that fail on `fuzz/Cargo.lock`, run `cargo metadata` in
`fuzz/` (it adds the missing packages and keeps the rest) and commit the
lock file.

## journal_reader

Feeds arbitrary bytes to `nota_recorder::journal::read_journal` and asserts
the reader's contract on the result:

- `valid_len()` is at most the input length
- no header means no frames and `valid_len() == 0`
- a returned header matches the input's bytes, checked independently of the
  reader: magic, version 4 (or 3, the older layout with no drift, or 2,
  with no anchor), a matching CRC, and the id, track, epoch, rate and
  anchor, drift included, where its layout puts them; it re-encodes to
  those bytes (a version 3 header as version 4 with no drift)
- frame sequence numbers are 0, 1, 2, ... in order
- each frame has between 1 and `MAX_FRAME_SAMPLES` samples, and as many as
  its range says
- every frame is the header's track (one track per journal), and each
  frame starts where the previous one ended
- no frame starts before the epoch's first sample a timed header gives
- `valid_len()` equals the header plus the size of every frame
- each returned frame's bytes in the input carry a matching CRC, checked
  independently of the reader, and decode to the samples returned
- `ReadEnd::Complete` means `valid_len()` equals the input length
- a frame refused as another track's stops the read at `valid_len()`, and
  really does carry a track other than the header's
- re-reading `data[..valid_len()]` gives the same header, the same frames and
  `Complete`

A violated assertion panics, which AFL saves as a crash.

## Running it (Linux, no root)

```sh
cargo install cargo-afl
cd fuzz
cargo run --bin make_seeds        # journals to in/, frames to in-protocol/, replies to in-reply/
                                  # (or name one target: make_seeds journal_reader)
cargo afl build --release
AFL_SKIP_CPUFREQ=1 AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1 \
  cargo afl fuzz -i in -o out target/release/journal_reader
```

The first `cargo afl build` builds the AFL++ runtime if it is missing
(`cargo afl config --build`). A plain `cargo build` fails to link
`journal_reader`, because the AFL runtime is only linked by `cargo afl build`.
`make_seeds` builds with plain cargo.

`in/`, `out/` and `target/` are git-ignored.

## When it finds a crash

Turn the crashing input into a unit test beside the code it reached, then
fix that code: for `journal_reader`, in `crates/nota-recorder/src/journal/`,
passing the bytes to `read_journal`; for `engine_protocol`, in
`crates/nota-core/src/protocol/`; for `llm_reply`, in
`crates/nota-llm/src/reply/` or `crates/nota-llm/src/http/`. Seeds are
synthetic. Never commit an input that contains recorded audio; write the
minimal bytes into the test by hand instead.

## engine_protocol

Reads arbitrary bytes as a stream of engine-protocol frames, in each
direction, with `nota_core::protocol::FrameReader`, and asserts on every
frame it accepts:

- it re-encodes to exactly the bytes it was read from, so no two byte
  strings mean the same message
- a transcript covers some samples, and each of its words has text, lies
  inside the transcript's range, and starts no earlier than the word before
  ends
- a hotwords message holds at most `MAX_HOTWORDS`, each a hotword
  `Hotword::new` accepts as it stands: none holds a `/`, a control
  character or a word starting with `:`, which the engine's per-stream
  hotwords format would misread
- a word's log-probability, when it has one, is finite and at most zero,
  and never a negative zero (the one zero is positive). `LogProb`'s
  constructors already ensure that, so this guards against a change to
  them; what tests the field itself is the first point: each word's
  log-probability field reads as a value or the one unknown encoding,
  never another NaN, or the frame is refused

Seeds are any encoded frames. `make_seeds` writes four into
`in-protocol/` with `nota_core::protocol::encode`: `hello`, the handshake
at the current protocol version; `hotwords`, a hotwords message with two
hotwords (`amlodipine`, `varicose veins`); `context`, two samples of
context for a restarted engine; and `transcript`, a transcript
with two words, the first with the log-probability −0.5 and the second
unknown, so a run reaches the word fields from the start. It writes them
afresh on every run, so they never fall behind the protocol's version:

```sh
cargo run --bin make_seeds engine_protocol
cargo afl build --release
AFL_SKIP_CPUFREQ=1 AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1 \
  cargo afl fuzz -i in-protocol -o out-protocol target/release/engine_protocol
```

`in-protocol/` and `out-protocol/` are git-ignored too.

The property tests in
`crates/nota-core/src/protocol/props.rs` cover the same contract on every
`cargo nextest` run.

## llm_reply

Reads arbitrary bytes three ways: as llama-server's HTTP response
(`nota_llm::http::read_response`), then its body, as a reply to a question
about one to five candidates (`nota_llm::reply::parse`); the bytes alone as
such a reply; and the bytes as text, trimmed, as a CLI's bare answer
(`nota_llm::reply::parse_answer`, which reads what `codex exec` prints). It
asserts on what they accept:

- a response's status is from 100 to 599, and its body is within
  `MAX_REPLY_LEN`
- a reply or an answer gives exactly one decision per candidate
- every probability of a yes is from 0 to 1, and a bare answer gives none

Claude's JSON result is read by a reader private to nota-llm, so this
target doesn't reach it; `crates/nota-llm/src/cli/props.rs` covers it.

`make_seeds` writes four seeds into `in-reply/`, afresh on every run. Each
but `claude` is read back first by the reader its decider uses and must
give the answers written in it, so a seed the target would refuse fails
there:

- `llama`, the real reply in nota-llm's tests
  (`crates/nota-llm/src/reply/llama_reply.json`, about invented candidates),
  in a response that gives its length; its token probabilities lead the
  fuzzer into the code that reads them
- `endpoint`, an OpenAI-compatible endpoint's reply, in a chunked response
- `codex`, a CLI's bare answer
- `claude`, Claude's JSON result around its structured answer. No reader
  in the target takes it, as above; `make_seeds` checks it is JSON and that
  the answer in it reads, and it gives the fuzzer a CLI's result to mutate

```sh
cargo run --bin make_seeds llm_reply
cargo afl build --release
AFL_SKIP_CPUFREQ=1 AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES=1 \
  cargo afl fuzz -i in-reply -o out-reply target/release/llm_reply
```

The property tests in `crates/nota-llm/src/reply/props.rs` and
`crates/nota-llm/src/http/props.rs` cover the same contract on every
`cargo nextest` run.

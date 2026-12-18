# deduce

Private inference: a local model splits a query into innocuous fragments, pays for each
with blinded Cashu inference tokens at independent mints, and stitches the answers back
together on the phone. Design: `../Private inference design doc.md`.

## Layout

| Crate | What it is |
| --- | --- |
| `deduce-protocol` | Wire types shared by client and mint: model offers, per-model input/output units, redeem request/response, token accounting (units needed, change). |
| `deduce-core` | Client core for the phone: planner (split + stitch via a `LocalModel`), placeholder scrubber with leftover check, router (operator diversity, trusted mints for specific fragments, shuffled order, jitter), wallet and transport interfaces. `--features llama` adds a llama.cpp-backed local model. |
| `deduce-wallet` | Client wallet for one model at one mint: two CDK wallets (input and output units), buys units over Lightning, pays each request, unblinds change straight into the local store. Tor/relay via `reqwest` proxy. |
| `deduce-mint` | Provider node: a CDK mint (two keysets per model) plus `/v1/deduce/info` and `/v1/deduce/chat` on the same port. Holds tokens pending while it calls an OpenAI-compatible upstream, marks them spent, and signs change onto the client's blank outputs. |

## Token model

- Each model has two Cashu units, `<model>:in` and `<model>:out`, so two keysets per model
  (Cashu keysets carry exactly one unit).
- One unit = one model token (Cashu's power-of-two denominations cover any count exactly);
  each mint sets its own price per unit as `msat_per_mtok` (msat per million tokens).
- Client pays input for the counted prompt and output for `max_tokens`; unused output comes
  back as blinded change.

## Buying units

A node lists `accepted_mints` in its info: ordinary sat Cashu mints (e.g. ones Routstr providers
accept). A buyer sends ecash from one of them plus blank outputs to `POST /v1/deduce/buy`; the
node swaps the ecash into its own wallet at that mint (so it can't be spent twice), then signs
floor(msat * 10^6 / msat_per_mtok) units of `<model>:in` or `<model>:out` onto the outputs. Everything
checkable (mint listed, unit, outputs) is checked before the ecash is redeemed.

Lightning is a later option: `PricedPayment` wraps any msat Lightning backend for NUT-04 quotes
(N tokens -> invoice for N x `msat_per_mtok` / 10^6 msat, rounded up); only a fake backend is wired (`--dev-fake-lightning`).

## Status

Working and tested end to end (`crates/deduce-mint/tests/round_trip.rs`): buy units with
ecash from an accepted mint (and refuse ecash from unlisted mints), pay a request, proxy, settle, receive blinded change, spend the change, double-spend rejection,
tokens returned when upstream fails, answer withheld when input is underpaid.
Not yet: pre-call input counting with the model's tokenizer (the mint
checks against upstream usage), and wiring the wallet to the planner and router.
Known privacy gaps: `prepare_send` may swap right before a request (timing link on the same
circuit); input has no change, so clients must count input exactly.

## Build

Needs `protoc` (CDK's signatory builds gRPC stubs): `apt install protobuf-compiler`.

```sh
cargo test --workspace
cargo check -p deduce-core --features llama   # builds llama.cpp, needs cmake + clang
cp crates/deduce-mint/mint.example.toml mint.toml
UPSTREAM_API_KEY=... cargo run -p deduce-mint -- mint.toml
```

## Browser test wallet

`examples/browser-wallet` is a small Flask app for trying a mint by hand. The wallet runs in
the page (`static/cashu.js`, no dependencies): it blinds and unblinds in the browser and keeps
its tokens in `localStorage`. Flask only serves the page, relays requests to the mint, and
counts prompt tokens through a local `llama-server` so input is paid exactly. Input the mint bills
at its cached rate comes back as input change.

```sh
llama-server -m models/gemma-3-4b-it-Q4_K_M.gguf --alias gemma-3-4b-it -c 4096 --port 8080
UPSTREAM_API_KEY=unused cargo run -p deduce-mint -- mint.toml --dev-fake-lightning
pip install flask && python examples/browser-wallet/app.py   # http://127.0.0.1:5001
```

`mint.toml` needs `[upstream] base_url = "http://127.0.0.1:8080/v1"` and a model whose
`upstream_model` is the server's alias. Units are bought through NUT-04 quotes, which
`--dev-fake-lightning` pays automatically; buying with ecash (`/v1/deduce/buy`) is not in the
app. Test tool only: the curve math is not constant time and DLEQ proofs are not checked.

Models:

- Tested with Gemma 3 4B (`gemma-3-4b-it-Q4_K_M.gguf`) only.
- Any model the mint offers should work if the local `llama-server` serves that same model,
  since the app counts prompt tokens with its chat template and tokenizer. The other models in
  `scripts/fetch-models.sh` are untested.
- A mint whose upstream is a hosted model (as in `mint.example.toml`) will not work: the app
  cannot count its tokens, and the mint keeps the tokens and withholds the answer when input
  is underpaid.
- The wallet uses the first model in the mint's offer list; there is no model picker.

## Privacy tests

Fast and deterministic (part of `cargo test`, no model needed):

- `deduce-core` unit tests: scrubbing (one pass, longest match first, ASCII case folded,
  placeholders never rewritten), planner JSON parsing (prose, code fences, `<think>` blocks),
  fail-closed leftovers, stitching restores placeholders on the phone only, routing
  (distinct operators, trusted mints for specific fragments, shuffled send order).
- `crates/deduce-core/tests/pipeline.rs`: plan, route, send to fake mints, stitch, then audit
  what each mint saw against ground-truth secrets in `tests/fixtures/queries.json`.

Model-backed (the design doc's first test: can a stranger rebuild the query from the fragments?).
Behind `--features llama` and `#[ignore]`:

```sh
scripts/fetch-models.sh gemma3-1b        # or qwen3-1.7b, gemma3-4b, phi4-mini; needs huggingface.co
DEDUCE_MODEL=models/gemma-3-1b-it-Q4_K_M.gguf \
DEDUCE_STRANGER_MODEL=models/gemma-3-4b-it-Q4_K_M.gguf \
DEDUCE_REPORT=/tmp/stranger.json \
  cargo test -p deduce-core --features llama --release --test model -- --ignored --nocapture --test-threads=1
```

The planner runs on each fixture query; a test fails if a ground-truth secret reaches a fragment,
if the stranger (a model given only the fragments) names a secret, or if the planner's reply is
not a plan. Plans that fail closed are reported, not failed. The report also gives how much of
each query's vocabulary the fragments and the stranger's guess carry. Reasoning models such as
Qwen3 may spend their token budget inside `<think>`; that shows up as a failed plan.

## Android (Pixel 10)

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk
export ANDROID_NDK_HOME=/path/to/ndk   # r27+ recommended
cargo ndk -t arm64-v8a -p 35 build -p deduce-core --features llama --release
```

`deduce-core` has no TLS or HTTP dependency so the app shell owns networking (and Tor).
C dependencies (`secp256k1-sys` via `cashu`, llama.cpp) need the NDK's clang to cross-compile.

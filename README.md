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
- One unit = `tokens_per_unit` model tokens; each mint sets its own `price_msat` per unit.
- Client pays input for the counted prompt and output for `max_tokens`; unused output comes
  back as blinded change.

## Buying units

A node lists `accepted_mints` in its info: ordinary sat Cashu mints (e.g. ones Routstr providers
accept). A buyer sends ecash from one of them plus blank outputs to `POST /v1/deduce/buy`; the
node swaps the ecash into its own wallet at that mint (so it can't be spent twice), then signs
floor(msat / price_msat) units of `<model>:in` or `<model>:out` onto the outputs. Everything
checkable (mint listed, unit, outputs) is checked before the ecash is redeemed.

Lightning is a later option: `PricedPayment` wraps any msat Lightning backend for NUT-04 quotes
(N units -> invoice for N x `price_msat`); only a fake backend is wired (`--dev-fake-lightning`).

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

## Android (Pixel 10)

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk
export ANDROID_NDK_HOME=/path/to/ndk   # r27+ recommended
cargo ndk -t arm64-v8a -p 35 build -p deduce-core --features llama --release
```

`deduce-core` has no TLS or HTTP dependency so the app shell owns networking (and Tor).
C dependencies (`secp256k1-sys` via `cashu`, llama.cpp) need the NDK's clang to cross-compile.

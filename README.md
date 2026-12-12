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

`PricedPayment` wraps any msat Lightning backend: a quote for N units of `<model>:in` becomes an
invoice for N x `price_msat`. Units cannot be melted back to sats. Only the fake Lightning
backend is wired up so far (`--dev-fake-payments`); a real one (LND, CLN, NWC) plugs in as the
inner backend.

## Status

Working and tested end to end (`crates/deduce-mint/tests/round_trip.rs`): buy units, pay a
request, proxy, settle, receive blinded change, spend the change, double-spend rejection,
tokens returned when upstream fails, answer withheld when input is underpaid.
Not yet: a real Lightning backend, pre-call input counting with the model's tokenizer (the mint
checks against upstream usage), and wiring the wallet to the planner and router.
Known privacy gaps: `prepare_send` may swap right before a request (timing link on the same
circuit); input has no change, so clients must count input exactly.

## Build

Needs `protoc` (CDK's signatory builds gRPC stubs): `apt install protobuf-compiler`.

```sh
cargo test --workspace
cargo check -p deduce-core --features llama   # builds llama.cpp, needs cmake + clang
cp crates/deduce-mint/mint.example.toml mint.toml
UPSTREAM_API_KEY=... cargo run -p deduce-mint -- mint.toml --dev-fake-payments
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

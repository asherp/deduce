# deduce

Private inference: a local model splits a query into innocuous fragments, pays for each
with blinded Cashu inference tokens at independent mints, and stitches the answers back
together on the phone. Design: `../Private inference design doc.md`.

## Layout

| Crate | What it is |
| --- | --- |
| `deduce-protocol` | Wire types shared by client and mint: model offers, per-model input/output units, redeem request/response, token accounting (units needed, change). |
| `deduce-core` | Client core for the phone: planner (split + stitch via a `LocalModel`), placeholder scrubber with leftover check, router (operator diversity, trusted mints for specific fragments, shuffled order, jitter), wallet and transport interfaces. `--features llama` adds a llama.cpp-backed local model. |
| `deduce-mint` | Provider node: HTTP API (`/v1/deduce/info`, `/v1/deduce/chat`) that reserves tokens, proxies to an OpenAI-compatible upstream, settles, and returns unused output as change. |

## Token model

- Each model has two Cashu units, `<model>:in` and `<model>:out`, so two keysets per model
  (Cashu keysets carry exactly one unit).
- One unit = `tokens_per_unit` model tokens; each mint sets its own `price_msat` per unit.
- Client pays input for the counted prompt and output for `max_tokens`; unused output comes
  back as blinded change.

## Status

Working: protocol + accounting, scrubber, planner JSON parsing, router, mint proxy path.
Stubbed: the mint ledger (`UnverifiedDevLedger` does not verify or track spent proofs; the
real one wraps `cdk::mint::Mint`), the client wallet (`InferenceWallet` trait, to wrap a CDK
wallet), and the HTTP transport (Tor/relay config only).

## Build

```sh
cargo test --workspace
cargo check -p deduce-core --features llama   # builds llama.cpp, needs cmake + clang
cp crates/deduce-mint/mint.example.toml mint.toml
UPSTREAM_API_KEY=... cargo run -p deduce-mint -- mint.toml --dev-unverified-ledger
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

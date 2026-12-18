# Deduce wallet for Android

A small Jetpack Compose app over the Rust wallet core (`crates/deduce-client`,
bound to Kotlin with UniFFI in `crates/deduce-ffi`). Built for a Pixel 10
(arm64); the APK also carries x86_64 for the emulator.

What it does:

- **Mint**: set the mint URL, see its models, prices (sat per million tokens),
  tokenizer, cache rule, compaction advice (see `docs/compaction.md`) and the
  mints whose ecash it accepts. Move units out as a token, or
  receive a unit token.
- **Buy**: pick a model and `in`/`out`, paste sat ecash (`cashuA…`/`cashuB…`)
  from an accepted mint, get `<model>:in` or `<model>:out` units.
- **Chat**: pick a model, type a prompt (optional system prompt), set the output
  cap (default 512, capped at the mint's limit). The prompt is counted live
  with the model's own tokenizer and chat template; that many input units and
  the whole cap in output units are paid; unused output comes back as change.
  Each answer shows what was paid, what came back, and the cost in msat. Once a
  prompt passes the mint's compaction trigger, a line says so.
- **Privacy** (opt-in local inference): on first run the app asks whether to
  set up local inference. Only if you say yes does it download Gemma 3 4B
  (Q4_K_M, 2.5 GB, pinned revision, checked against its SHA-256); it is not in
  the APK. The download uses Android's DownloadManager: optionally Wi-Fi only,
  keeps going when the app is closed, resumes after the network drops. Once
  it is ready, Chat splits each question on the phone (`deduce-core` planner
  and scrubber over llama.cpp), pays for and sends each scrubbed fragment as
  its own request, and stitches the answers on the phone. Fragments the planner
  marks `local_only`, and `specific` ones unless you allow them, are answered on
  the phone. The Privacy tab shows progress, turns splitting on or off, and
  removes the model. Without it, chats go straight to the mint as before.

- **Share** (run a mint on this phone): once the model is on the phone, the
  phone can run its own deduce mint (`deduce_mint::phone`) that serves that
  model to wallets on the same network: nearby phones on the same Wi-Fi or on
  this phone's hotspot, with no internet anywhere. It listens on port 3338,
  announces itself over mDNS (`_deduce._tcp`) so other Deduce wallets list it
  under Mint → Nearby, and keeps running with the screen off behind a
  foreground-service notification. Payment works offline two ways:
  - **Vouchers**: single-use codes the owner makes (`deduce-voucher:…`), good
    only at this mint, pasted into Buy like a token. "Use it in this wallet"
    connects the owner's own wallet over loopback and funds it this way.
  - **Sat ecash from accepted mints**: redeemed at once when that mint can be
    reached. Offline, the phone takes it on trust if its DLEQ proofs check out
    against that mint's keys (saved while online), never the same proofs twice,
    and only up to a limit the owner sets (default 1,000 sat); it redeems them
    once back online (every minute, or "Redeem now") and reports any that were
    already spent elsewhere.

  The mint bills the model's own token counts (the wallet prepays a generous
  estimate and gets the rest back), keeps its keys in the app's storage so
  units sold stay good across restarts, and runs one question at a time on the
  same loaded model the wallet splits with.

Units live only in the app's private storage. Uninstalling deletes them, so send
them out as a token first if you want to keep them.

## Build

Needs: JDK 17+, Android SDK with platform 36 and an NDK (r28 tested), Rust with
`rustup target add aarch64-linux-android x86_64-linux-android`,
`cargo install cargo-ndk`, and `protoc` (`apt install protobuf-compiler`,
`brew install protobuf`).

```sh
cd android
echo "sdk.dir=$HOME/Android/Sdk" > local.properties   # or set ANDROID_HOME
./gradlew assembleRelease
adb install -r app/build/outputs/apk/release/app-release.apk
```

Gradle runs `scripts/build-android-rust.sh` first, which cross-compiles
`deduce-ffi` with cargo-ndk and generates the Kotlin bindings into
`app/build/rust/`. `-PrustProfile=debug` builds Rust faster but larger.
`DEDUCE_ABIS=arm64-v8a` skips the emulator ABI. Opening `android/` in Android
Studio works the same way.

The release APK is signed with the debug key so it installs as-is; use your own
key before giving it to anyone (set `DEDUCE_KEYSTORE`, `DEDUCE_KEYSTORE_PASSWORD`,
`DEDUCE_KEY_ALIAS`, `DEDUCE_KEY_PASSWORD`).

## CI builds

`.github/workflows/android-apk.yml` builds the APK on every PR that touches the
app or crates (download it from the run's artifacts) and, on every merge to main,
publishes a GitHub release `wallet-<n>` with the APK attached. To make those
releases install as updates over each other, add a signing key as repo secrets
`ANDROID_KEYSTORE_BASE64` (`base64 -w0 release.jks`), `ANDROID_KEYSTORE_PASSWORD`,
`ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD`. Without them each build gets a
fresh debug key, and Android will only install it after uninstalling the old one,
which deletes the wallet's units.

## Try it without real sats

Run a throwaway network on your laptop (sat mint with fake Lightning, a deduce
node that accepts it, and a faucet):

```sh
cargo run -p deduce-mint --example devnet -- --listen 0.0.0.0:3338
```

On the phone (same Wi-Fi), set the mint URL to `http://<laptop LAN IP>:3338`,
open `http://<laptop LAN IP>:3338/dev/faucet?sat=100` in the browser, copy the
token, and paste it into Buy. The devnet model only echoes the prompt; set
`DEDUCE_UPSTREAM_URL=http://127.0.0.1:8080/v1` to put a real OpenAI-compatible
server behind it (see `crates/deduce-mint/tests/local_model.rs`). The app allows
cleartext HTTP for this; real mints should use HTTPS.

The `deduce` CLI (`cargo run -p deduce-cli -- --help`) uses the same core and
the same commands, which is handy for checking a mint before trying the phone.

## Screenshots

`./gradlew recordRoborazziDebug` renders every screen on the JVM (Robolectric +
Roborazzi, Pixel 10 size) from fixed wallet data in
`app/src/test/.../ScreenshotTest.kt`, with no phone or mint needed. Copy
`app/build/outputs/roborazzi/*.png` to `docs/screenshots/android/` when the UI
changes, so PRs show the new screens.

![Chat](../docs/screenshots/android/1-chat.png)
![Buy](../docs/screenshots/android/2-buy.png)
![Mint](../docs/screenshots/android/3-mint.png)

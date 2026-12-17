#!/usr/bin/env bash
# Build crates/deduce-ffi for Android and generate its Kotlin bindings.
#
#   scripts/build-android-rust.sh [release|debug] [out_dir]
#
# Writes <out_dir>/jniLibs/<abi>/libdeduce_ffi.so and
# <out_dir>/kotlin/uniffi/deduce_ffi/deduce_ffi.kt. The Gradle build runs
# this before every build (android/app/build.gradle.kts).
#
# Needs: rustup targets aarch64-linux-android and x86_64-linux-android,
# cargo-ndk (cargo install cargo-ndk), protoc, and an NDK (ANDROID_NDK_HOME,
# or the newest one under $ANDROID_HOME/ndk).
set -euo pipefail
cd "$(dirname "$0")/.."

profile="${1:-release}"
out="${2:-android/app/build/rust}"
abis="${DEDUCE_ABIS:-arm64-v8a x86_64}"

if [ -z "${ANDROID_NDK_HOME:-}" ]; then
  sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
  if [ -f android/local.properties ]; then
    sdk_dir=$(sed -n 's/^sdk\.dir=//p' android/local.properties | tail -1)
    [ -n "$sdk_dir" ] && sdk="$sdk_dir"
  fi
  ndk=$(ls -d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -1 || true)
  [ -n "$ndk" ] || { echo "No NDK found under $sdk/ndk. Install one (sdkmanager 'ndk;28.2.13676358') or set ANDROID_NDK_HOME." >&2; exit 1; }
  export ANDROID_NDK_HOME="$ndk"
fi

flags=()
[ "$profile" = "release" ] && flags+=(--release)
targets=()
for a in $abis; do targets+=(-t "$a"); done

# `local` builds llama.cpp in (the on-phone model), which links the NDK's
# shared C++ runtime; --link-libcxx-shared copies libc++_shared.so next to
# libdeduce_ffi.so so it ships in the APK.
cargo ndk "${targets[@]}" --platform 26 --link-libcxx-shared -o "$out/jniLibs" build "${flags[@]}" -p deduce-ffi --features local

# Bindings come from the library's embedded metadata; any ABI's .so works.
first=$(echo "$abis" | awk '{print $1}')
cargo run -q -p deduce-ffi --features bindgen --bin uniffi-bindgen -- \
  generate --library "$out/jniLibs/$first/libdeduce_ffi.so" --language kotlin --out-dir "$out/kotlin" --no-format
# Strip after generating bindings (bindgen reads the symbol table).
if [ "$profile" = "release" ]; then
  strip_bin=$(ls "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-strip | head -1)
  for a in $abis; do "$strip_bin" --strip-unneeded "$out/jniLibs/$a/libdeduce_ffi.so" "$out/jniLibs/$a/libc++_shared.so"; done
fi
echo "Rust core built into $out"

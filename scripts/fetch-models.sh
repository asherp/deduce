#!/usr/bin/env bash
# Download small GGUF models for the model-backed tests in
# crates/deduce-core/tests/model.rs. Needs huggingface.co reachable.
# Usage: scripts/fetch-models.sh [gemma3-1b|qwen3-1.7b|gemma3-4b|phi4-mini|all]
set -euo pipefail
dir="${DEDUCE_MODELS_DIR:-models}"
mkdir -p "$dir"

fetch() { # repo file
  local out="$dir/$2"
  if [[ -s "$out" ]]; then echo "have $out"; return; fi
  echo "fetching $1/$2"
  curl -fL --retry 3 -o "$out.part" "https://huggingface.co/$1/resolve/main/$2"
  mv "$out.part" "$out"
}

case "${1:-gemma3-1b}" in
  gemma3-1b)  fetch ggml-org/gemma-3-1b-it-GGUF gemma-3-1b-it-Q4_K_M.gguf ;;
  qwen3-1.7b) fetch unsloth/Qwen3-1.7B-GGUF Qwen3-1.7B-Q4_K_M.gguf ;;
  gemma3-4b)  fetch ggml-org/gemma-3-4b-it-GGUF gemma-3-4b-it-Q4_K_M.gguf ;;
  phi4-mini)  fetch unsloth/Phi-4-mini-instruct-GGUF Phi-4-mini-instruct-Q4_K_M.gguf ;;
  all) for m in gemma3-1b qwen3-1.7b gemma3-4b phi4-mini; do "$0" "$m"; done ;;
  *) echo "unknown model $1" >&2; exit 2 ;;
esac

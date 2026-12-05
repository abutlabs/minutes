#!/usr/bin/env bash

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "This local build helper is only for macOS."
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FRONTEND_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_DIR="$(cd "$FRONTEND_DIR/.." && pwd)"
TARGET_TRIPLE="$(rustc -vV | awk '/^host:/ { print $2 }')"
SIDECAR_DIR="$FRONTEND_DIR/src-tauri/binaries"

echo "Building llama-helper with Metal support..."
cargo build --manifest-path "$REPO_DIR/Cargo.toml" --release -p llama-helper --features metal

mkdir -p "$SIDECAR_DIR"
cp "$REPO_DIR/target/release/llama-helper" "$SIDECAR_DIR/llama-helper-$TARGET_TRIPLE"

echo "Building speech-helper (FluidAudio: Core ML transcription, VAD, diarization)..."
bash "$REPO_DIR/speech-helper/build.sh" release

# A build from source turns the in-app updater off. Left on, it would offer
# to replace this build with the prebuilt release from the updater endpoint
# in tauri.conf.json, which is not the code you just built.
# MINUTES_KEEP_UPDATER=1 keeps it.
plugins_json=''
if [[ "${MINUTES_KEEP_UPDATER:-0}" == "1" ]]; then
  echo "Keeping the in-app updater (MINUTES_KEEP_UPDATER=1)."
else
  echo "Turning the in-app updater off for this build (set MINUTES_KEEP_UPDATER=1 to keep it)."
  plugins_json=',"plugins":{"updater":{"endpoints":[]}}'
fi

# Unsigned by default. MINUTES_SIGNING_IDENTITY names a code-signing identity
# in your keychain (`security find-identity -v -p codesigning`), for example a
# self-signed one. A stable identity keeps macOS's microphone and screen
# recording permissions across rebuilds; an unsigned build looks like a new
# app to macOS each time, so they have to be granted again.
bundle_json='"createUpdaterArtifacts":false'
sign_args=(--no-sign)
if [[ -n "${MINUTES_SIGNING_IDENTITY:-}" ]]; then
  if [[ ! "$MINUTES_SIGNING_IDENTITY" =~ ^[A-Za-z0-9\ ._:()-]+$ ]]; then
    echo "MINUTES_SIGNING_IDENTITY has characters this script does not accept: $MINUTES_SIGNING_IDENTITY" >&2
    exit 1
  fi
  if ! security find-identity -v -p codesigning | grep -qF "\"$MINUTES_SIGNING_IDENTITY\""; then
    echo "No valid code-signing identity named \"$MINUTES_SIGNING_IDENTITY\" in your keychain." >&2
    exit 1
  fi
  echo "Signing with \"$MINUTES_SIGNING_IDENTITY\"."
  bundle_json+=',"macOS":{"signingIdentity":"'"$MINUTES_SIGNING_IDENTITY"'"}'
  sign_args=()
else
  echo "Building unsigned (set MINUTES_SIGNING_IDENTITY to sign)."
fi

config='{"build":{"beforeBuildCommand":"bun run build"},"bundle":{'"$bundle_json"'}'"$plugins_json"'}'

echo "Building the local Minutes app..."
cd "$FRONTEND_DIR"
bunx tauri build \
  --bundles app \
  ${sign_args[@]+"${sign_args[@]}"} \
  --config "$config"

echo "Local app: $REPO_DIR/target/release/bundle/macos/minutes.app"

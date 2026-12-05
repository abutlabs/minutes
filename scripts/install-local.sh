#!/usr/bin/env bash
# Build Minutes from this checkout and install it into /Applications.
#
#   scripts/install-local.sh            # build what is checked out, install it
#   scripts/install-local.sh --update   # first merge upstream/main, after you
#                                       # have seen what it brings in
#
# Environment:
#   MINUTES_SIGNING_IDENTITY  code-signing identity (default "Minutes Local
#                             Signing" when your keychain has it). A stable
#                             identity keeps macOS permissions across rebuilds.
#   MINUTES_INSTALL_DIR       install somewhere other than /Applications
#   MINUTES_NO_OPEN=1         don't open the app afterwards
set -euo pipefail

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

step() { printf '\n==> %s\n' "$*"; }
fail() { printf 'Error: %s\n' "$*" >&2; exit 1; }

update=0
case "${1:-}" in
  "") ;;
  --update) update=1 ;;
  *) fail "unknown argument: $1 (expected --update or nothing)" ;;
esac

[[ -z "$(git status --porcelain --untracked-files=no)" ]] \
  || fail "the checkout has uncommitted changes; commit or stash them first."

# --- update from upstream ---------------------------------------------------
if [[ $update == 1 ]]; then
  git remote get-url upstream >/dev/null 2>&1 \
    || fail "no 'upstream' remote (git remote add upstream https://github.com/praveenVnktsh/minutes.git)."
  step "Fetching upstream"
  git fetch upstream
  incoming="$(git log --oneline HEAD..upstream/main)"
  if [[ -z "$incoming" ]]; then
    echo "Already up to date with upstream/main."
  else
    echo "upstream/main brings in:"
    echo "$incoming"
    echo
    git diff --stat HEAD...upstream/main | tail -n 25
    echo
    echo "Review it with: git diff HEAD...upstream/main"
    read -r -p "Merge these into $(git branch --show-current) and build? [y/N] " answer
    [[ "$answer" == "y" || "$answer" == "Y" ]] || fail "stopped before merging."
    git merge --no-edit upstream/main \
      || fail "the merge has conflicts; resolve them (or git merge --abort) and run this again."
  fi
fi

# --- check dependency sources -----------------------------------------------
# A new git dependency or registry should be a decision, not a surprise.
if command -v cargo-deny >/dev/null 2>&1; then
  step "Checking Rust dependency sources"
  cargo deny check sources || fail "a Rust dependency comes from a source deny.toml does not allow."
else
  echo "cargo-deny not installed; skipping the dependency source check (brew install cargo-deny)."
fi

# --- build ------------------------------------------------------------------
step "Installing frontend dependencies"
# COREPACK_ENABLE_STRICT=0: a packageManager pin in a parent folder must not
# stop pnpm here.
(cd frontend && COREPACK_ENABLE_STRICT=0 pnpm install --frozen-lockfile)

default_identity="Minutes Local Signing"
if [[ -z "${MINUTES_SIGNING_IDENTITY:-}" ]] \
  && security find-identity -v -p codesigning | grep -qF "\"$default_identity\""; then
  export MINUTES_SIGNING_IDENTITY="$default_identity"
fi

step "Building"
bash frontend/scripts/build-local-macos.sh

app="$root/target/release/bundle/macos/minutes.app"
[[ -d "$app" ]] || fail "the build did not produce $app"

if [[ -n "${MINUTES_SIGNING_IDENTITY:-}" ]]; then
  step "Verifying the signature"
  codesign --verify --deep --strict "$app" || fail "the built app's signature does not verify."
  codesign -d -r- "$app" 2>&1 | grep 'designated'
fi

# --- install ----------------------------------------------------------------
dest="${MINUTES_INSTALL_DIR:-/Applications}"
target="$dest/minutes.app"
mkdir -p "$dest"

if pgrep -f "$target/Contents/MacOS/" >/dev/null 2>&1; then
  step "Quitting the running Minutes"
  osascript -e "tell application \"$target\" to quit" >/dev/null 2>&1 || true
  for _ in $(seq 1 20); do
    pgrep -f "$target/Contents/MacOS/" >/dev/null 2>&1 || break
    sleep 0.5
  done
  pgrep -f "$target/Contents/MacOS/" >/dev/null 2>&1 \
    && fail "Minutes is still running (maybe recording). Quit it and run this again."
fi

step "Installing into $dest"
# Copy beside the old app, then swap, so a failed copy leaves the old one intact.
staging="$dest/.minutes-install-$$.app"
rm -rf "$staging"
ditto "$app" "$staging"
rm -rf "$target"
mv "$staging" "$target"
echo "Installed $target ($(git rev-parse --short HEAD) on $(git branch --show-current))"

if [[ "${MINUTES_NO_OPEN:-0}" != "1" ]]; then
  open "$target"
fi

#!/usr/bin/env bash
# shellcheck disable=SC2012  # ls only shows sizes
# Builds web-terminal:
#   dist/              the frontend (index.html, style.css, pkg/*.wasm): static
#                      files, any web server can serve them
#   bin/web-terminal   a small https server for dist/ (optional)
#
# Options:
#   --static          build bin/web-terminal fully static (musl; runs on any
#                     Linux of this architecture; needs musl-tools)
#   --zip             also pack out/web-terminal.zip (the frontend files)
#   --frontend-only   just dist/
#
# Needs a Rust toolchain with the wasm32-unknown-unknown target, a C compiler
# (build-essential), and wasm-bindgen-cli at the version Cargo.lock pins.
# No toolchain? Use the Dockerfile (see README). CARGO_TARGET_DIR is honoured.
set -euo pipefail

static=0
zip=0
frontend_only=0
for arg in "$@"; do
  case "$arg" in
    --static) static=1 ;;
    --zip) zip=1 ;;
    --frontend-only) frontend_only=1 ;;
    -h|--help) sed -n '3,16p' "$0"; exit 0 ;;
    *) echo "unknown option $arg (try --help)" >&2; exit 2 ;;
  esac
done
cd "$(dirname "$0")"
if [[ $frontend_only == 1 && $static == 1 ]]; then
  echo "--frontend-only doesn't go with --static" >&2
  exit 2
fi

target_dir="${CARGO_TARGET_DIR:-target}"
arch="$(uname -m)"
want_bindgen="$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/"/,"",$3); print $3; exit}' Cargo.lock)"

need_target() {
  if ! rustup target list --installed 2>/dev/null | grep -qx "$1"; then
    echo "==> adding the $1 target"
    rustup target add "$1"
  fi
}
need_target wasm32-unknown-unknown
if ! command -v wasm-bindgen >/dev/null || [[ "$(wasm-bindgen --version | awk '{print $2}')" != "$want_bindgen" ]]; then
  echo "error: wasm-bindgen-cli $want_bindgen is required:" >&2
  echo "    cargo install wasm-bindgen-cli --version $want_bindgen --locked" >&2
  exit 1
fi

echo "==> frontend (wasm)"
# Keep the target_features section wasm-bindgen reads: strip debug info only.
CARGO_PROFILE_RELEASE_STRIP=debuginfo \
  cargo build --release --locked -p web-terminal-wasm --target wasm32-unknown-unknown
rm -rf dist
mkdir -p dist/pkg
cp web/* dist/
wasm-bindgen --target web --no-typescript --remove-name-section --out-dir dist/pkg \
  "$target_dir/wasm32-unknown-unknown/release/web_terminal.wasm"
if command -v wasm-opt >/dev/null; then
  echo "==> wasm-opt"
  wasm-opt -O3 --enable-bulk-memory --enable-nontrapping-float-to-int \
    -o dist/pkg/web_terminal_bg.wasm dist/pkg/web_terminal_bg.wasm
fi

if [[ $frontend_only == 0 ]]; then
  echo "==> web-terminal (server)"
  if [[ $static == 1 ]]; then
    triple="$arch-unknown-linux-musl"
    need_target "$triple"
    cargo build --release --locked -p web-terminal --target "$triple"
    bin_dir="$target_dir/$triple/release"
  else
    cargo build --release --locked -p web-terminal
    bin_dir="$target_dir/release"
  fi
  mkdir -p bin
  cp "$bin_dir/web-terminal" bin/
fi

if [[ $zip == 1 ]]; then
  command -v zip >/dev/null || { echo "error: --zip needs the zip command" >&2; exit 1; }
  rm -rf out/web-terminal out/web-terminal.zip
  mkdir -p out/web-terminal
  cp -r dist/. out/web-terminal/
  cp packaging/README.txt out/web-terminal/
  (cd out && zip -qr web-terminal.zip web-terminal && rm -r web-terminal)
fi

echo
echo "done:"
ls -lh dist/pkg/ | sed 's/^/    /'
if [[ $frontend_only == 0 ]]; then ls -lh bin/web-terminal | sed 's/^/    /'; fi
if [[ $zip == 1 ]]; then ls -lh out/web-terminal.zip | sed 's/^/    /'; fi
if [[ $frontend_only == 0 ]]; then
  echo "serve it:  bin/web-terminal      # then open http://127.0.0.1:8080"
fi

#!/usr/bin/env bash
# Starts the web-terminal image and checks that it serves the frontend over
# https with a certificate that survives a restart.
#
#   smoke.sh <image> <version>
#
# Output is captured and matched from variables, not piped into grep -q:
# grep exiting early kills the writer with SIGPIPE, which pipefail reports.
set -euo pipefail

image=$1
version=$2
port=${SMOKE_PORT:-18443}
container=web-terminal-smoke
volume=web-terminal-smoke-data
url="https://127.0.0.1:$port"

fail() {
  echo "FAIL: $*" >&2
  docker logs "$container" >&2 || true
  exit 1
}
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup

# Starts the container; sets $fingerprint to the one it logs.
start() {
  docker run -d --name "$container" -p "127.0.0.1:$port:8080" -v "$volume:/data" "$image" >/dev/null
  fingerprint=""
  for _ in $(seq 1 30); do
    logs=$(docker logs "$container" 2>&1 || true)
    fingerprint=$(sed -n '/TLS certificate SHA-256: /{s/.*SHA-256: \([0-9A-F:]*\).*/\1/p;q;}' <<<"$logs")
    if [[ -n $fingerprint ]] && curl -fsk -o /dev/null "$url/"; then
      return
    fi
    sleep 1
  done
  fail "the server did not come up"
}

test "$(docker run --rm "$image" --version)" = "web-terminal $version" ||
  fail "the image doesn't report $version"
echo "ok: $image reports $version"

start
first=$fingerprint
echo "ok: serving https, certificate $first"

page=$(curl -fsSk "$url/")
grep -q '<title>web-terminal</title>' <<<"$page" || fail "index.html is not the frontend"
grep -q 'pkg/web_terminal.js' <<<"$page" || fail "index.html doesn't load the wasm glue"
glue=$(curl -fsSk -o /dev/null -w '%{http_code}' "$url/pkg/web_terminal.js")
wasm=$(curl -fsSk -o /dev/null -w '%{http_code} %{content_type} %{size_download}' "$url/pkg/web_terminal_bg.wasm")
[[ $glue == 200 ]] || fail "pkg/web_terminal.js: $glue"
read -r code type size <<<"$wasm"
[[ $code == 200 && $type == application/wasm && $size -gt 100000 ]] ||
  fail "pkg/web_terminal_bg.wasm: $wasm"
echo "ok: index.html, the wasm glue and the wasm module ($size bytes, $type)"

served=$(openssl s_client -connect "127.0.0.1:$port" </dev/null 2>/dev/null |
  openssl x509 -noout -fingerprint -sha256 | sed 's/.*=//')
[[ $served == "$first" ]] || fail "serves certificate $served, logged $first"
echo "ok: the served certificate is the logged one"

# Browsers trust a self-signed certificate one certificate at a time: a restart
# (or an upgrade, same volume) must keep it.
docker rm -f "$container" >/dev/null
start
[[ $fingerprint == "$first" ]] || fail "the certificate changed across a restart ($fingerprint)"
echo "ok: same certificate after a restart"

echo "smoke test passed: $image"

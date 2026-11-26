# web-terminal

A terminal in the browser, styled after Ptyxis, for shells served by
node-terminal (a separate repository). It's a terminal emulator written in Rust and
compiled to WebAssembly, drawn on a canvas: the browser only shows the screen and
sends keystrokes. The shells (and `ssh`) run on the nodes.

* Tabs, one shell each; any number of nodes, and any number of browsers per node.
* Colours as programs send them: the 16 basic colours use Ptyxis's GNOME palette,
  256 colours and 24-bit colour are exact.
* Drag and drop files into the shell's current directory, even through `ssh`.
* Server entries can carry an `ssh` command line (`-L`, `-R`, `-J`, `-o`...) and
  reconnect by themselves.
* Saved servers, tokens included, stay in this browser's localStorage. Nothing is
  stored on any server.

## Get it

* **Image** (amd64 + arm64): the frontend plus a small server that serves it over
  https with a self-signed certificate it makes on first start:

  ```sh
  docker run -d --name web-terminal -p 127.0.0.1:8443:8080 \
    -v web-terminal:/data ghcr.io/<owner>/web-terminal
  ```

  Open `https://127.0.0.1:8443/` and accept the certificate. For other machines,
  publish on another address and add `--tls-name <that address>` after the image
  name; `--tls-cert PEM --tls-key PEM` use your own certificate; `--no-tls` for
  plain http behind a proxy that does https.

* **GitHub Pages**: every release also commits the built frontend to the
  `gh-pages` branch. Once, in the repository's Settings → Pages: *Deploy from a
  branch*, `gh-pages`, `/ (root)`. It's then at
  `https://<owner>.github.io/web-terminal/` and updates with each release.
  Saved servers (tokens included) live in that origin's localStorage, which all
  of `<owner>.github.io`'s project sites share; if others there run code you
  don't fully trust, give this one a custom domain (same Settings page), which
  is an origin of its own. Nodes can be limited to the page with
  `--allow-origin https://<owner>.github.io`.

* **Plain files**: `web-terminal.zip` from a release is just `index.html`, CSS and
  the `.wasm`. Any web server works (not `file://`). Serve it over https or from
  `http://localhost`; on https, nodes must use TLS (they do by default).

* **Build it**: `docker build -t web-terminal .` (the image), or
  `docker build --target artifacts --output out .` (`dist/`, the static server,
  the zip), or with Rust installed `./build.sh [--static] [--zip]` (needs the
  `wasm32-unknown-unknown` target and `wasm-bindgen-cli` at the version
  `Cargo.lock` pins; `build.sh` checks).

## Use

**Add Server**: the node's address (`office.lan:7022`) and the token it printed.
The first time, press **Trust Certificate** to accept the node's self-signed
certificate (browsers can't ask about it for a WebSocket by themselves; Firefox
remembers it per host and port). **Use TLS** is on by default; plain `ws://`
needs it off and a node started with `--no-tls`.

### Keys (as in Ptyxis)

| Keys | Action |
| --- | --- |
| Ctrl+Shift+C / Ctrl+Shift+V | copy / paste |
| Ctrl+Shift+T / Ctrl+Shift+W | new tab on the same node / close tab |
| Ctrl+PageUp / Ctrl+PageDown, Alt+1…9 | switch tabs |
| Ctrl++ / Ctrl+- / Ctrl+0 | zoom |
| Shift+PageUp / Shift+PageDown, Shift+Home / Shift+End | scrollback |
| middle click | paste the last selection |

Browsers keep a few of these for themselves (Ctrl+Shift+T/W and Ctrl+PageUp/Down
in a normal window). Installing the page as an app (it has a web manifest) gives it
its own window; the tab bar and buttons always work.

## Releases

Change `VERSION` (e.g. `v0.2.0`, or `v0.2.0-r2` to rebuild) and push to `main`.
`.github/workflows/build.yml` then tests, builds the frontend and the server
(amd64 and arm64, cross-compiled with `cargo zigbuild`), smoke tests the image
(serves the page and the wasm over https, keeps its certificate across a
restart), and publishes `ghcr.io/<owner>/web-terminal:v0.2.0` + `:latest`, a
release `v0.2.0` with `web-terminal.zip`, and the same files on the `gh-pages`
branch (one commit per release, no history shared with `main`; `PAGES_BRANCH`
in the workflow names it). The programs report the version from
`VERSION`; nothing else needs editing, and no secrets are needed. **Run workflow**
in the Actions tab does the same by hand, with a version override and a
build-only option.

GitHub makes new packages private; to `docker pull` without logging in, set the
package's visibility to public once (your profile → Packages).

## Layout

* `crates/web`: the terminal (wasm)
* `web/`: `index.html`, CSS, icon, manifest
* `crates/server`: the `web-terminal` https server for the files
* `crates/proto`: the messages exchanged with node-terminal. node-terminal has the
  same crate; keep the two identical (`PROTOCOL_VERSION` makes a mismatch an error
  instead of a mystery)
* `crates/tls`: the self-signed certificate
* `scripts/smoke.sh`: the CI smoke test
* `scripts/publish-branch.sh`: commits a directory as a branch (the `gh-pages` step)

web-terminal frontend - static files only, no server-side code.

Serve this folder with any web server, over http(s) (opening index.html as a
file:// does not work: browsers don't load wasm modules from files). E.g.

    python3 -m http.server 8080 --bind 127.0.0.1    # http://127.0.0.1:8080
    nginx, caddy, GitHub Pages, ...; a sub-path is fine too

Notes:
  * Serve it from https, or from http://localhost: browsers only allow some
    things (like the clipboard API) on secure pages.
  * When the page is on https, nodes must use TLS (they do by default).
  * Saved servers, tokens included, live in this browser's localStorage, per
    page origin. Nothing is stored on the server.
  * .wasm should be served as application/wasm (most servers do; otherwise it
    still loads, a bit slower).

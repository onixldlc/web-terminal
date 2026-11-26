# syntax=docker/dockerfile:1
#
# web-terminal without installing Rust on the host. Docker or podman:
#
#   docker build -t web-terminal .                      the image (FROM scratch, ~6 MB)
#   docker build --target artifacts --output out .      just the files:
#       out/dist/ (the frontend), out/bin/web-terminal (static), out/web-terminal.zip
#   docker compose up -d --build                        see compose.yaml
#
# Released images are made by .github/workflows/build.yml from the same stages.

ARG RUST_VERSION=1

# ---- toolchain: Rust, the wasm32 and musl targets, wasm-bindgen-cli ------------
FROM docker.io/library/rust:${RUST_VERSION}-slim-bookworm AS toolchain
RUN apt-get update \
 && apt-get install -y --no-install-recommends musl-tools zip \
 && rm -rf /var/lib/apt/lists/*
RUN rustup target add wasm32-unknown-unknown "$(uname -m)-unknown-linux-musl"
# Must match the wasm-bindgen version in Cargo.lock (build.sh checks).
ARG WASM_BINDGEN_VERSION=0.2.130
RUN cargo install wasm-bindgen-cli --version "$WASM_BINDGEN_VERSION" --locked \
 && rm -rf /usr/local/cargo/registry /usr/local/cargo/git

# ---- build -----------------------------------------------------------------------
FROM toolchain AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    bash build.sh --static --zip \
 && mkdir -p /out /data-skel \
 && cp -r bin dist out/*.zip /out/

# ---- just the files ----------------------------------------------------------------
FROM scratch AS artifacts
COPY --from=build /out/ /

# ---- what the image is made of -------------------------------------------------------
#   /<arch>/web-terminal   arch as in TARGETARCH (amd64, arm64)
#   /frontend/             the built frontend
#   /data-skel/            an empty directory
# The CI cross-compiles instead of building under emulation, and replaces this
# stage with a directory laid out the same way:
#   docker buildx build --build-context binaries=DIR --platform linux/amd64,linux/arm64 .
FROM scratch AS binaries
ARG TARGETARCH
COPY --from=build /out/bin/ /${TARGETARCH}/
COPY --from=build /out/dist /frontend
COPY --from=build /data-skel /data-skel

# ---- the image: the frontend, served over https (self-signed) -----------------------
FROM scratch AS web-terminal
ARG TARGETARCH
COPY --from=binaries /${TARGETARCH}/web-terminal /web-terminal
COPY --from=binaries /frontend /dist
# The certificate is kept in /data/.config/web-terminal.
COPY --from=binaries --chown=65532:65532 /data-skel /data
ENV HOME=/data
USER 65532:65532
EXPOSE 8080
VOLUME /data
# Extra arguments, e.g. --tls-name myhost.lan, or --no-tls behind a proxy.
ENTRYPOINT ["/web-terminal", "--listen", "0.0.0.0:8080", "--dir", "/dist"]

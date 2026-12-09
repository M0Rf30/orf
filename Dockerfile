# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later

# orfd, with the web UI embedded, as a static musl binary on an empty image. The layout follows slskd's: everything the
# daemon keeps is under /app (orf.toml, slskd.yml, orf.db, downloads), owned by UID 1000.
# The web UI orfd embeds: the browser build of orf-ui, bundled by trunk (it fetches the
# wasm-bindgen and wasm-opt versions it needs).
FROM rust:1 AS web
RUN rustup target add wasm32-unknown-unknown \
 && curl -fsSL "https://github.com/trunk-rs/trunk/releases/download/v0.22.2/trunk-$(uname -m)-unknown-linux-gnu.tar.gz" \
  | tar -xz -C /usr/local/bin
WORKDIR /src
COPY . .
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_PROFILE_RELEASE_STRIP=false
RUN cd crates/orf-web && trunk build --release

FROM rust:1-alpine AS build
RUN apk add --no-cache build-base cmake perl git
WORKDIR /src
COPY . .
COPY --from=web /src/crates/orf-web/dist crates/orf-web/dist
# musl targets link statically by default; a global `+crt-static` RUSTFLAGS would also hit
# proc-macro crates, which the musl host cannot build as dylibs.
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true
RUN cargo build --release --locked -p orfd \
 && mkdir -p /out/app/downloads \
 && cp target/release/orfd /out/orfd \
 && chown -R 1000:1000 /out/app

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /out/orfd /orfd
COPY --from=build --chown=1000:1000 /out/app /app
USER 1000:1000
ENV SLSKD_APP_DIR=/app \
    SLSKD_HTTP_PORT=5030 \
    ORF_LISTEN_PORT=50300 \
    ORF_DOWNLOAD_DIR=/app/downloads \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
# 5030: HTTP API. 5031: HTTPS (behind a reverse proxy; the daemon speaks plain HTTP). 50300: peers.
EXPOSE 5030 5031 50300
VOLUME /app
ENTRYPOINT ["/orfd"]

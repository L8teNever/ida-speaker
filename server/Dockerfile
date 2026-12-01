# syntax=docker/dockerfile:1
# ida-server: Server fürs Zuhause (24/7-PC). Nur Rust, kein Vosk, keine Soundkarte, kein WLAN/Bluetooth.
# Bauen aus diesem Ordner: docker build -t ida-server server/

FROM rust:1-trixie AS build
WORKDIR /src
# Erst nur die Abhängigkeiten bauen – bleibt im Cache, solange Cargo.lock gleich ist
COPY Cargo.toml Cargo.lock ./
RUN mkdir src web && echo 'fn main() {}' > src/main.rs && echo '<!doctype html>' > web/index.html \
    && cargo build --release --locked && rm -rf src web
COPY src src
COPY web web
RUN touch src/main.rs && cargo build --release --locked && cp target/release/ida-server /usr/local/bin/

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl tini \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/ida-server /usr/local/bin/
RUN ! ldd /usr/local/bin/ida-server | grep "not found"
ENV IDA_SERVER_DATA=/data PORT=8080 RUST_LOG=info
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD curl -fsS http://127.0.0.1:8080/health || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ida-server"]

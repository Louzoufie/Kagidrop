# syntax=docker/dockerfile:1

FROM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake build-essential pkg-config ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

COPY apps/api/Cargo.toml apps/api/Cargo.lock ./
RUN mkdir -p src \
    && printf 'pub fn _kagidrop_cache_stub() {}\n' > src/lib.rs \
    && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release --locked --bin kagidrop-api \
    && rm -rf src target/release/kagidrop-api* target/release/deps/kagidrop_api* target/release/deps/libkagidrop_api* target/release/.fingerprint/kagidrop-api-*

COPY apps/api/migrations ./migrations
COPY apps/api/src ./src
RUN rm -rf target/release/kagidrop-api* target/release/deps/kagidrop-api* target/release/deps/kagidrop_api* target/release/deps/libkagidrop_api* target/release/.fingerprint/kagidrop-api-* target/release/.fingerprint/kagidrop_api-* \
    && touch src/lib.rs src/main.rs \
    && cargo build --release --locked --bin kagidrop-api \
    && test "$(wc -c < target/release/kagidrop-api)" -gt 2000000

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 kagidrop \
    && useradd --uid 10001 --gid 10001 --create-home --home-dir /app --shell /usr/sbin/nologin kagidrop \
    && mkdir -p /app/data/sqlite /app/data/blobs \
    && chown -R 10001:10001 /app

COPY --from=builder /build/target/release/kagidrop-api /usr/local/bin/kagidrop-api
COPY --from=builder --chown=10001:10001 /build/migrations /app/migrations

WORKDIR /app
USER kagidrop

ENV BIND_ADDR=0.0.0.0:8080 \
    DATABASE_URL=sqlite:///app/data/sqlite/kagidrop.db \
    LOCAL_STORAGE_DIR=/app/data/blobs

EXPOSE 8080
STOPSIGNAL SIGTERM

HEALTHCHECK --interval=10s --timeout=3s --retries=5 --start-period=15s \
    CMD curl -sf http://127.0.0.1:8080/api/config >/dev/null || exit 1

CMD ["/usr/local/bin/kagidrop-api"]

# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
WORKDIR /app

# Cache dependency compilation separately from application source.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs \
    && printf '' > src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 aks \
    && useradd --uid 1000 --gid 1000 --create-home --shell /usr/sbin/nologin aks \
    && mkdir -p /data \
    && chown -R aks:aks /data

COPY --from=builder /app/target/release/aks /usr/local/bin/aks

ENV AKS_HOST=0.0.0.0 \
    AKS_PORT=4320 \
    AKS_DATA_ROOT=/data

EXPOSE 4320
VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${AKS_PORT}/health || exit 1

USER aks
ENTRYPOINT ["/usr/local/bin/aks"]
CMD ["serve"]

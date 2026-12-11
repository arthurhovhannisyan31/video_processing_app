FROM lukemathwalker/cargo-chef:latest-rust-1.100 AS chef
WORKDIR /home/server

# Produce a dependency-only recipe from the manifests
FROM chef AS planner
COPY modules/backend .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build-backend
COPY --from=planner /home/server/recipe.json recipe.json
# Cached layer: rebuilt only when Cargo.toml / Cargo.lock change
RUN cargo chef cook --release --locked --recipe-path recipe.json

COPY modules/backend .
COPY configs/scripts/backend-healthcheck.sh .

ENV SQLX_OFFLINE=true
RUN cargo build --release --locked --bin video-processing-server

# glibc compatible container
FROM debian:trixie-slim

# ca-certificates: system CA bundle for native-tls (Sentry transport)
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin app

WORKDIR /home/server
COPY --from=build-backend /home/server/backend-healthcheck.sh .
COPY --from=build-backend /home/server/target/release/video-processing-server .

USER app

ENTRYPOINT ["/home/server/video-processing-server"]

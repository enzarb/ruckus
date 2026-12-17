# syntax=docker/dockerfile:1

FROM rust:1-trixie AS builder
WORKDIR /app

# Copy workspace manifests first for dependency layer caching
COPY Cargo.toml Cargo.lock ./
COPY crates/ruckus-core/Cargo.toml crates/ruckus-core/Cargo.toml
COPY crates/ruckus-tools-local/Cargo.toml crates/ruckus-tools-local/Cargo.toml
COPY crates/ruckus-tools-web/Cargo.toml crates/ruckus-tools-web/Cargo.toml
COPY crates/ruckus-a2a/Cargo.toml crates/ruckus-a2a/Cargo.toml
COPY crates/ruckus-acp/Cargo.toml crates/ruckus-acp/Cargo.toml
COPY crates/ruckus-server/Cargo.toml crates/ruckus-server/Cargo.toml
COPY crates/ruckus-cli/Cargo.toml crates/ruckus-cli/Cargo.toml

# Copy full workspace source (including sqlx migrations)
COPY crates ./crates

RUN cargo build --release --locked -p ruckus-server

FROM gcr.io/distroless/cc-debian13:nonroot AS runtime

COPY --from=builder --chown=nonroot:nonroot /app/target/release/ruckus-server /usr/local/bin/ruckus-server

EXPOSE 8080
ENV LISTEN_ADDR=0.0.0.0:8080

HEALTHCHECK --interval=10s --timeout=3s --start-period=5s --retries=5 \
    CMD ["/usr/local/bin/ruckus-server", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/ruckus-server"]

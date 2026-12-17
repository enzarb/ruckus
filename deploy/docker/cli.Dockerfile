# syntax=docker/dockerfile:1
# The `ruckus` CLI as one static linux-x64 binary:
#   docker build -f deploy/docker/cli.Dockerfile --output dist .

FROM rust:1-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p ruckus-cli \
 && strip target/release/ruckus \
 && ./target/release/ruckus --version

FROM scratch
COPY --from=builder /app/target/release/ruckus /ruckus

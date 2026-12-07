# syntax=docker/dockerfile:1
FROM rust:1.96.1-bookworm AS build
WORKDIR /workspace
ENV RUSTUP_TOOLCHAIN=1.96.1
# The release build of the API and the Kreivo fork it links is memory intensive;
# callers may raise this on larger builders.
ARG CARGO_BUILD_JOBS=2
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY services ./services
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/workspace/target \
    cargo build --locked --release -p api \
    && install -D target/release/api /out/api

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl libgcc-s1 libssl3 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
USER 65532:65532

FROM runtime AS api
COPY --from=build /out/api /usr/local/bin/api
COPY contracts/openapi.json /app/contracts/openapi.json
# The Dao and Project bundles the API deploys on a fork of Kreivo.
COPY bundles/dao.contract bundles/project.contract /app/bundles/
ENTRYPOINT ["/usr/local/bin/api"]

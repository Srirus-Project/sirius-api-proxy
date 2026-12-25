# Any compiler from the `rust-version` of Cargo.toml on; CI checks that oldest version separately.
FROM rust:1.100-alpine AS chef
# cargo-chef compiles the dependency graph from a recipe, so source-only changes reuse that layer.
RUN apk add --no-cache musl-dev cmake && cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /app

FROM chef AS planner
# The recipe is made from the manifests, targets and build scripts of the whole workspace.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
# -p: only what the program needs, with the same features as the build below.
RUN cargo chef cook --release --locked --recipe-path recipe.json -p sirius-api-proxy
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY src ./src
COPY protocol ./protocol
COPY LICENSE* ./
# Declared after the cook so tag and dev builds share the dependency layer.
ARG VERSION=dev
RUN if [ "$VERSION" != "dev" ]; then grep -Fx "version = \"${VERSION#v}\"" Cargo.toml; fi
RUN cargo build --release --locked -p sirius-api-proxy

# The packages are not pinned, because Alpine deletes old versions. A layer from the build cache keeps
# old root certificates and an old git, so build an image for use with
#   docker build --pull --no-cache-filter runtime .
FROM alpine:3.25 AS runtime
# git: master_git commits and pushes Master repositories by running the git executable.
# openssh-keygen: git signs and verifies commits with it when master_git.signing.format is ssh.
RUN apk add --no-cache ca-certificates tzdata git openssh-keygen && addgroup -S sirius && adduser -S -G sirius sirius
WORKDIR /app
COPY --from=builder /app/LICENSE* /usr/share/licenses/sirius-api-proxy/
COPY --from=builder /app/target/release/sirius-api-proxy /usr/local/bin/sirius-api-proxy
COPY --from=builder /app/protocol /app/protocol
RUN mkdir -p /app/master-data && chown sirius:sirius /app/master-data
ENV SIRIUS_CONFIG_PATH=/app/sirius-api-config.yaml
# With the defaults of mimalloc the service needs several times the memory, see docs/MEASUREMENTS.md.
ENV MIMALLOC_ARENA_EAGER_COMMIT=0 MIMALLOC_ALLOW_THP=0 MIMALLOC_PURGE_DELAY=0
ARG VERSION=dev
LABEL org.opencontainers.image.version="${VERSION}"
USER sirius
ENTRYPOINT ["sirius-api-proxy"]

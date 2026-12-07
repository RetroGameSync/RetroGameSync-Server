# SPDX-License-Identifier: AGPL-3.0-or-later
# Multi-stage build: compile with the Rust toolchain, run as an unprivileged user on Debian slim.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p rgs-server

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin rgs \
    && mkdir -p /data && chown rgs /data
COPY --from=build /src/target/release/rgs-server /usr/local/bin/rgs-server
USER rgs
ENV RGS_DATA_DIR=/data RGS_BIND=0.0.0.0:8080 RGS_LOG_FORMAT=json
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --retries=3 CMD ["rgs-server", "healthcheck"]
ENTRYPOINT ["rgs-server"]
CMD ["serve"]

ARG RUST_IMAGE=rust:1.92.0-bullseye
FROM ${RUST_IMAGE} AS builder
WORKDIR /workspace
COPY library/webdav-protocol library/webdav-protocol
COPY services/webdav/Cargo.toml services/webdav/Cargo.lock services/webdav/
COPY services/webdav/src services/webdav/src
RUN cargo build --release --locked --manifest-path services/webdav/Cargo.toml

FROM scratch AS binary
COPY --from=builder /workspace/services/webdav/target/release/loki-webdav /loki-webdav

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /workspace/services/webdav/target/release/loki-webdav /usr/local/bin/loki-webdav
USER 65532:65532
ENTRYPOINT ["loki-webdav"]

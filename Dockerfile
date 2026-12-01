FROM rust:1.100.0-alpine AS builder
RUN apk add --no-cache build-base
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY examples/mediacave-settings-mcp.mjs ./examples/
RUN cargo build --locked --release --target x86_64-unknown-linux-musl \
    && strip target/x86_64-unknown-linux-musl/release/bui-media-cave

FROM alpine:3.23
RUN apk add --no-cache setpriv ffmpeg imagemagick imagemagick-heic imagemagick-jpeg imagemagick-png imagemagick-tiff
COPY --from=builder /build/target/x86_64-unknown-linux-musl/release/bui-media-cave /usr/local/libexec/bui-media-cave
COPY --chmod=755 docker-entrypoint.sh /usr/local/bin/bui-media-cave
RUN mkdir /state && chown 10001:10001 /state
ENV MEDIACAVE_BASE_URL=http://192.168.8.26:8090 \
    PGID=65542
WORKDIR /state
EXPOSE 8090
ENTRYPOINT ["/usr/local/bin/bui-media-cave"]
CMD ["serve", "--listen", "0.0.0.0:8090", "--media-dir", "/media", "--catalog", "/config/pilot.json", "--db", "/state/pilot.sqlite"]

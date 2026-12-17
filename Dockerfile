FROM rust:1-bookworm AS build
WORKDIR /app
ENV SQLX_OFFLINE=true
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked \
 && strip target/release/tide \
 && cp target/release/tide /tmp/tide

FROM debian:bookworm-slim
# Published ports reach the container on its own address, not localhost.
ENV TIDE_DATA_DIR=/data \
    TIDE_LISTEN=0.0.0.0:8080
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      bash ca-certificates coreutils curl git openssh-client passwd procps tini util-linux \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /tmp/tide /usr/local/libexec/tide
COPY docker/tide-shim.sh /usr/local/bin/tide
RUN chmod 0755 /usr/local/bin/tide /usr/local/libexec/tide \
 && mkdir -p /data/jobs /data/ssh
VOLUME ["/data"]
EXPOSE 8080
ENTRYPOINT ["tini", "--"]
CMD ["tide", "serve"]

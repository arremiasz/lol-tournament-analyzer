# Build stage
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake && rm -rf /var/lib/apt/lists/*
WORKDIR /app
# build dependencies first so rebuilds are quick
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release && rm -rf src
COPY src ./src
RUN touch src/main.rs && cargo build --release

# Run stage
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --uid 10001 tracker \
    && mkdir /data && chown tracker /data
COPY --from=build /app/target/release/lol_tournament_analyzer /usr/local/bin/tracker
USER tracker
# The database lives on a mounted volume. Secrets come from --env-file, never the image.
ENV DATABASE_PATH=/data/tracker.db \
    BIND_ADDR=0.0.0.0:3000
VOLUME /data
EXPOSE 3000
ENTRYPOINT ["tracker"]
CMD ["serve"]

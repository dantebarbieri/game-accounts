FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY server ./server
ARG FEATURES=""
RUN cargo build --locked --release -p accounts-server --bins --features "$FEATURES"

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* && useradd --system --uid 10001 accounts
WORKDIR /app
COPY --from=build /src/target/release/accounts-server /usr/local/bin/accounts-server
COPY --from=build /src/target/release/accounts-admin /usr/local/bin/accounts-admin
COPY server/static /app/server/static
USER 10001
EXPOSE 8080 8081
ENTRYPOINT ["accounts-server"]

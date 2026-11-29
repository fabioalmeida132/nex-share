# Build context: repository root (the server embeds ../ui).
FROM rust:1-slim AS build
WORKDIR /src
COPY server server
COPY ui ui
RUN cargo build --release --manifest-path server/Cargo.toml

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 telashare
COPY --from=build /src/server/target/release/tela-server /usr/local/bin/tela-server
USER telashare
EXPOSE 8080
CMD ["tela-server"]

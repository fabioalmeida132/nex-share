# Servidor do NexShare. Build a partir da raiz do repositório (o servidor embute a pasta ui/).
FROM rust:1-slim AS build
WORKDIR /src
COPY server server
COPY ui ui
RUN cargo build --release --manifest-path server/Cargo.toml

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 nexshare
COPY --from=build /src/server/target/release/tela-server /usr/local/bin/tela-server
USER nexshare
EXPOSE 8080
CMD ["tela-server"]

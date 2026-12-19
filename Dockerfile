FROM rust:1-bookworm AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends libssl-dev libturbojpeg0-dev pkg-config && rm -rf /var/lib/apt/lists/*
COPY . .
RUN cargo build --release -p ultraviewer-web

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 libturbojpeg0 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/ultraviewer-web /usr/local/bin/ultraviewer-web
ENV PORT=7860
EXPOSE 7860
CMD ["ultraviewer-web"]

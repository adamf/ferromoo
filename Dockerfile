FROM rust:1-slim-bookworm AS build
# The cryptography library compiles C code.
RUN apt-get update && apt-get install -y --no-install-recommends cmake make g++ perl
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p ferromoo

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata && rm -rf /var/lib/apt/lists/*
# The checksum stops the build if the file on the LambdaMOO site changes.
ADD --chmod=644 --checksum=sha256:e453a0d4f837db9969e2fa00250c3a58aafcf0d843d96495c1dd81924ebf4747 https://lambda.moo.mud.org/pub/MOO/LambdaCore-latest.db /usr/share/ferromoo/LambdaCore.db
COPY --from=build /src/target/release/ferromoo /usr/local/bin/ferromoo
COPY deploy/start.sh /usr/local/bin/start.sh
VOLUME /data
EXPOSE 8080 2222
CMD ["/usr/local/bin/start.sh"]

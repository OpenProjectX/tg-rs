FROM rust:1.97.0-trixie AS build
WORKDIR /src
COPY Cargo.lock Cargo.toml ./
COPY vendor/ vendor/
COPY migrations/ migrations/
COPY src/ src/
ARG RUN_TESTS=false
RUN if [ "$RUN_TESTS" = true ]; then cargo test --locked --release || exit 1; fi && cargo build --locked --release
FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3t64 && apt-get clean && find /var/lib/apt/lists -type f -delete
COPY --from=build /src/target/release/tg-rs /usr/local/bin/tg-rs
USER 65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/tg-rs"]
CMD ["serve"]

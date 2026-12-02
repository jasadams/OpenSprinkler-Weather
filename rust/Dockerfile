# Build a fully static binary on Alpine (musl), then ship only that binary in an empty image.
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM scratch
COPY --from=build /src/target/release/os-weather /os-weather
ENV HOST=0.0.0.0 PORT=3000
EXPOSE 3000
USER 10001:10001
ENTRYPOINT ["/os-weather"]

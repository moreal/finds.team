FROM rust:1.100.1-alpine3.24 AS build

WORKDIR /workspace/backend
COPY schema/ /workspace/schema/
COPY backend/ ./
RUN cargo build --locked --release -p bootstrap

FROM alpine:3.24 AS runtime

RUN addgroup -S finds && adduser -S -G finds -u 10001 finds
COPY --from=build /workspace/backend/target/release/finds-team /usr/local/bin/finds-team

USER finds
EXPOSE 8080
ENTRYPOINT ["finds-team"]

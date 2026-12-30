# ADR 0005: Rust Backend

## Status

Accepted on 2026-12-30. Supersedes the jOOQ, Flyway and Testcontainers parts of
[ADR 0001](0001-jooq-flyway-postgresql.md).

## Context

The backend was written in Kotlin on Spring Boot. It moves to Rust as a whole,
while deployed databases, Passkeys, and the GraphQL API must keep working.

## Decision

- The backend is one Cargo workspace with the module boundaries of the Kotlin
  version.
- axum serves HTTP. One route table denies everything it does not list.
- sqlx runs handwritten SQL. The migration runner reads and writes the existing
  `flyway_schema_history` table with Flyway's checksums, so deployed databases
  continue without conversion.
- NecrassRs executes GraphQL. Its types are generated from
  `schema/finds.graphqls`, so a resolver missing for a schema field is a compile
  error. Only `adapter-graphql` knows the library; other crates use its own
  request type and JSON results.
- WebAuthn verification is our own code over aws-lc-rs, because webauthn-rs
  cannot verify the Ed25519 Passkeys that existing accounts may have.
- Expected failures are enums in `Result`, matched exhaustively.
- PostgreSQL tests use the server named by `FINDS_TEST_DATABASE_URL`, with one
  database for each test.

- Settings come only from environment variables, each with one name, and
  `FINDS_ENV` selects `production` or `development`. Spring's names, profiles,
  `jdbc:` URLs, `/actuator` and `/login/webauthn` paths, and `JSESSIONID` cookie
  are not supported.

## Consequences

SQL is not checked against the schema at compile time, so persistence tests must
cover every query. NecrassRs is young and has no stable release yet: upgrades need
the adapter's tests, and replacing it means rewriting that one crate. Security
fixes in WebAuthn verification are ours to make. Browser sessions are kept in
memory, as before, so a restart signs users out.

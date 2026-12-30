# finds.team Roadmap

This roadmap turns finds.team from its JPA prototype into a domain-driven job
aggregation service. The roadmap is executable: every phase has an observable
exit condition and exact verification commands. Detailed local agent working
documents live under the ignored `docs/superpowers/` directory; this roadmap is
the repository's durable delivery contract.

Phases 0–7 record the original Kotlin and Spring Boot delivery, including the
commands used then. Phase 8 replaced that backend with Rust; use its commands and
the README for the current code.

## Delivery principles

- Target stable Rust, supplied by the Nix shell.
- Build a pure domain before infrastructure.
- Keep provider parsing separate from crawl policy and orchestration.
- Treat PostgreSQL migrations as the source of truth.
- Introduce each new behavior with a failing test, then implement the smallest
  complete behavior that makes it pass.
- Preserve the working Flex and Greeting parsing behavior while removing its
  dependency on JPA entities.
- Finish each phase with the listed verification before starting a dependent
  phase.
- Remove the legacy JPA/H2 path after the replacement modules are independently
  proven, then prove the assembled vertical slice end to end.

## Target structure

```text
schema/                         GraphQL API contract
backend/
  domain/                       Pure domain model and policies
  application/                  Use cases and ports
  adapter-source/               Flex, Greeting, Ninehire and web protocols
  adapter-persistence/          PostgreSQL migrations and queries
  adapter-graphql/              GraphQL transport mapping
  bootstrap/                    Wiring, HTTP, scheduling and configuration
docs/adr/                       Durable technical decisions
```

The dependency direction is:

```text
bootstrap -> adapter-* -> application -> domain
```

## Phase 0 — Architecture baseline

Deliverables:

- [x] Convert `backend` to a Gradle multi-project build.
- [x] Add a version catalog and centralize plugin/dependency versions.
- [x] Add empty `domain`, `application`, `adapter-source`,
      `adapter-persistence`, `adapter-graphql`, and `bootstrap` modules.
- [x] Add an architecture test that prevents framework, database, HTTP, and
      Spring imports from entering `domain`.
- [x] Add ADRs for jOOQ/Flyway, error modeling, provider detection, and crawl
      policy ownership.
- [x] Add CI-compatible `check` tasks for every module.

Exit criteria:

```sh
cd backend
./gradlew check
```

## Phase 1 — Domain core

Deliverables:

- [x] Model `CareerSite`, `SiteHost`, `SourceProvider`, `JobPosting`,
      `PostingStatus`, identifiers, and normalized posting content as immutable
      Kotlin values.
- [x] Validate absolute HTTPS URLs, normalized hosts, and provider-independent
      posting identity.
- [x] Implement the composable `Filter` algebra and in-memory reference
      semantics.
- [x] Implement crawl eligibility, retry/backoff, freshness, and close-grace
      policies as pure decisions.
- [x] Implement snapshot reconciliation producing a `SyncPlan` with insert,
      update, touch, close, and reopen operations.
- [x] Reject suspicious empty snapshots when previously open postings exist.
- [x] Unit- and property-test all domain decisions without Spring or a database.

Exit criteria:

```sh
cd backend
./gradlew :domain:test
```

## Phase 2 — Application use cases and ports

Deliverables:

- [x] Define repository, clock, source discovery, source fetch, and crawl lease
      ports, with atomic `SyncPlan` application as the transaction boundary.
- [x] Implement `RegisterCareerSite`, `SearchPostings`, `CrawlSite`,
      `CrawlAllDue`, and `GetCrawlStatus` use cases.
- [x] Keep policy decisions in `domain`; application code only coordinates
      ports and executes domain decisions.
- [x] Record every crawl attempt and its outcome without applying a sync plan
      after fetch or validation failure.
- [x] Add deterministic in-memory fakes in application test fixtures.

Exit criteria:

```sh
cd backend
./gradlew :application:test
```

## Phase 3 — Source protocol and provider adapters

Deliverables:

- [x] Implement an RFC 9309 robots.txt client with bounded caching and explicit
      allow/deny/unavailable decisions.
- [x] Implement sitemap URL-set and sitemap-index parsing, including recursive
      indexes, same-site validation, limits, and optional `lastmod` metadata.
- [x] Implement per-host request serialization, minimum request spacing,
      timeouts, response-size limits, redirects, and an identifying User-Agent.
- [x] Migrate Flex parsing to `FlexSourceAdapter` returning `RawPosting` values.
- [x] Migrate Greeting parsing to `GreetingSourceAdapter` returning
      `RawPosting` values.
- [x] Implement `NinehireSourceAdapter` for `*.ninehire.site`, including
      `/job_posting/{externalKey}` URLs and custom-domain fingerprinting.
- [x] Store sanitized response fixtures and keep live network tests excluded
      from normal CI.
- [x] Make provider adapters incapable of deciding crawl cadence, retries, or
      posting closure.

Exit criteria:

```sh
cd backend
./gradlew :adapter-source:test
```

## Phase 4 — PostgreSQL persistence

Deliverables:

- [x] Add PostgreSQL migrations for career sites, postings, posting skills,
      crawl runs, and crawl leases.
- [x] Configure jOOQ generation from the migrated schema; generated sources are
      build artifacts and are not committed.
- [x] Implement jOOQ repositories and transactional `SyncPlan` application.
- [x] Translate the domain filter algebra to jOOQ `Condition` values.
- [x] Prove SQL filter semantics agree with the in-memory domain semantics.
- [x] Prove applying a sync plan is idempotent.
- [x] Test against PostgreSQL with Testcontainers.

Exit criteria:

```sh
cd backend
./gradlew :adapter-persistence:test
```

## Phase 5 — API contract and transport

Deliverables:

- [x] Commit the schema-first GraphQL contract for posting search, career-site
      registration, crawl triggering, and crawl status.
- [x] Map GraphQL inputs to domain commands and filters without leaking GraphQL
      types inward.
- [x] Implement stable cursor pagination and default filtering to open postings.
- [x] Return typed registration, validation, unsupported-provider, and crawl
      errors.
- [x] Verify every root schema field has a resolver and representative client
      queries and mutations execute against the committed schema.

Exit criteria:

```sh
cd backend
./gradlew :adapter-graphql:test
```

## Phase 6 — Runtime, scheduling, and operations

Deliverables:

- [x] Wire the application in `bootstrap` with Spring Boot.
- [x] Poll for due sites at a short fixed scheduler interval while domain policy
      controls each site's actual recrawl cadence.
- [x] Bound global and per-host concurrency and acquire database-backed crawl
      leases before fetching.
- [x] Enforce deployment-level outbound network policy as defense in depth
      against DNS rebinding, in addition to source-layer DNS validation.
- [x] Expose configuration for crawl interval, timeouts, concurrency, request
      spacing, close grace, User-Agent, and contact URL.
- [x] Provide Docker Compose for local PostgreSQL and documented run commands.
- [x] Add structured crawl logs and health/metrics endpoints without placing
      operational concerns in the domain.
- [x] Verify registration -> crawl -> reconciliation -> search end to end.

Exit criteria:

```sh
cd backend
./gradlew :bootstrap:test
docker compose up -d postgres
./gradlew :bootstrap:bootRun
```

The final `bootRun` command is a documented manual smoke test; automated tests
must cover the same vertical slice in CI.

## Phase 7 — Legacy removal and completion audit

Deliverables:

- [x] Delete JPA entities, Spring Data repositories, legacy REST controllers,
      synchronous crawl-on-registration flow, and the empty background task.
- [x] Remove H2, `kotlin-jpa`, and Spring Data JPA dependencies.
- [x] Remove legacy `bin` artifacts and expand ignore rules for local IDE/build
      output without deleting user-owned untracked files.
- [x] Confirm no `jakarta.persistence`, H2, or Spring Data JPA references remain
      in production sources and build dependencies.
- [x] Run the full test suite and architecture checks from a clean build.
- [x] Reconcile this roadmap against the implementation and record every item as
      complete only when direct evidence exists.

Exit criteria:

```sh
cd backend
./gradlew clean check
cd ..
test -z "$(git grep -nE 'jakarta\.persistence|com\.h2database|spring-boot-starter-data-jpa' -- 'backend/*/src/main/**' 'backend/*.gradle.kts' backend/gradle/libs.versions.toml || true)"
```

## Phase 8 — Rust backend

Deliverables:

- [x] Port every backend module to a Cargo workspace with the same boundaries.
- [x] Keep the PostgreSQL migrations, their recorded history, the GraphQL schema
      and stored data unchanged.
- [x] Replace Spring's setting names, profiles, health routes and session cookie.
- [x] Port the behavioral tests, and compare HTTP responses with the Kotlin
      service.
- [x] Remove Kotlin, Gradle, and Java from the repository.

Exit criteria:

```sh
cd backend
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Initial policy defaults

Defaults are configuration, not hard-coded provider behavior:

| Policy | Initial value |
|---|---:|
| Successful recrawl interval | 6 hours |
| Scheduler scan interval | 15 minutes |
| Failed crawl retry sequence | 5m, 30m, 2h, then 6h |
| Global crawl concurrency | 3 |
| Per-host concurrency | 1 |
| Minimum per-host request spacing | 500 ms |
| Site crawl timeout | 60 seconds |
| Posting close grace | 2 consecutive successful snapshots |
| robots.txt success cache | 24 hours |
| robots.txt transient-failure cache | 5 minutes |

These values can change through deployment configuration. The meaning and
invariants of each policy remain in the domain.

## Definition of complete

The roadmap is complete only when all phases are checked, the Phase 8 commands
pass, the end-to-end vertical slice works with PostgreSQL, all three
providers have fixture-backed adapter tests, and no JPA/H2 implementation path
remains.

## Completion audit — 2026-09-22

- `./gradlew clean check` completed with all 40 tasks executed successfully on
  Java 25.
- `BootstrapVerticalSliceTest` covers Spring startup/Flyway and GraphQL
  registration -> fixture crawl -> transactional reconciliation -> search and
  crawl status against PostgreSQL Testcontainers.
- A Compose smoke run reported Actuator health `UP` and returned an empty,
  error-free GraphQL search/status response; the test container and network were
  then stopped while preserving the named volume.
- Production-source/build grep contains no JPA, H2, or Spring Data JPA path.
- Provider fixtures cover Flex, Greeting, and Ninehire; outbound protocol tests
  cover DNS/redirect constraints, robots.txt, sitemap bounds, host serialization,
  timeouts, and response limits.

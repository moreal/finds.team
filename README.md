# finds.team

A domain-driven job aggregation service for Flex, Greeting, and Ninehire career
sites. PostgreSQL migrations are the persistence source of truth; the runtime
is a Rust workspace built on axum, NecrassRs and sqlx.

## Local development

Prerequisites are Nix and a Docker-compatible daemon. Start PostgreSQL from the
repository root, enter the development shell, and run the backend:

```sh
docker compose up -d postgres
docker compose run --rm postgres-roles
nix develop
cd backend
SPRING_PROFILES_ACTIVE=dev FINDS_MAIL_RECORDING=true cargo run -p bootstrap
```

### Frontend workspace

The Nix development shell supplies Node.js 24 and a `pnpm` command backed by
Corepack. Its version is pinned by the root `packageManager` field. When using
Node outside Nix, enable the Corepack shims once before running pnpm:

```sh
corepack enable
```

Install the locked frontend dependencies from the repository root:

```sh
pnpm install --frozen-lockfile
pnpm --dir frontend exec playwright install chromium
pnpm frontend:check
```

`pnpm frontend:check` is the canonical compatibility gate. It fails at the
first error and runs Relay artifact validation, TypeScript, Vitest, all fixture
Playwright acceptance specifications, the production build, and the
built-handler security/artifact tests in that order. On macOS, use the Linux
Chromium server documented in
[`frontend/COMPATIBILITY.md`](frontend/COMPATIBILITY.md) for the native-select
keyboard case, then run the same root command with
`PW_TEST_CONNECT_WS_ENDPOINT` and `PW_TEST_CONNECT_EXPOSE_NETWORK` set.

The browser suite includes discovery, authentication, administration, component
catalogs, keyboard and axe checks for 11 primary routes at desktop/mobile widths
in light/dark themes, and concurrent two-user SSR isolation. Browser fixture
servers stop before the production build starts. Run it alone with
`pnpm --dir frontend test:e2e`.

Each route/theme/viewport check attaches a full-page PNG to Playwright results
for visual review and checks horizontal overflow and visible keyboard focus.
These main-route captures are review artifacts rather than host-dependent pixel
goldens; catalog pixel baselines remain in `frontend/e2e/ui-catalog.spec.ts-snapshots`.
Review the route captures when changing layout and retain them as CI artifacts.
Catalog goldens are compared only on native macOS Chromium. On Linux, Windows,
and remote browser connections, all catalog axe/control checks still run and
screenshots are saved and attached for review; no absent platform golden is
required. Keep native macOS pixel comparisons in release checks until separately
reviewed Linux goldens exist. Update catalog baselines only after reviewing
differences on the pinned browser and matching OS. An inherited
`FINDS_PUBLIC_ORIGIN` never disables fixture servers: live smoke uses its own
explicit Playwright configuration. Fixture coverage does not prove real backend/browser integration:
the same-origin production smoke below remains a separate final program gate.

The backend applies pending migrations at startup. The service listens on port 8080 by
default. Its operational endpoints are:

```text
POST /graphql
GET  /actuator/health
GET  /actuator/health/readiness
GET  /actuator/health/liveness
```

A small GraphQL smoke query is:

```sh
curl --fail-with-body \
  -H 'content-type: application/json' \
  --data '{"query":"{ jobPostings { totalCount } viewer { user { id roles } } }"}' \
  http://localhost:8080/graphql
```

`viewer` is null anonymously. Public company pages can read `crawlSummary`;
`crawlHistory`, `crawlStatuses` and `auditEvents` require an administrator.
These collections use bounded Relay connections (`edges`, `pageInfo`,
`totalCount`) with `first` from 1–100 and opaque `after` cursors. Account and
administrator mutations use input objects with UUID `idempotencyKey` and optional
`clientMutationId`; `triggerCrawl` takes `TriggerCrawlInput`. Authenticated
mutations still require a session CSRF token and application authorization.

Stop the local database without deleting its named volume:

```sh
cd ..
docker compose down
```

### Same-origin production topology

The opt-in `app` Compose profile builds the Rust backend and TanStack Start
production images and exposes one Caddy origin at `http://127.0.0.1:8080`:

The backend explicitly uses the `dev` profile and recording mail for this
local topology; it sends no external mail. External deployments must supply the
production mail settings described below.

```sh
docker compose --profile app up -d --build
FINDS_PUBLIC_ORIGIN=http://127.0.0.1:8080 pnpm --dir frontend test:production
```

Caddy sends `/graphql`, `/auth/*`, `/webauthn/*`, and `/login/webauthn` directly to the backend and
sends every other path to the Start production server. The browser therefore
uses relative `/graphql` requests without CORS, while Start SSR alone receives
`FINDS_INTERNAL_GRAPHQL_URL=http://backend:8080/graphql`. The backend and
frontend have no host ports; set `FINDS_APP_PORT` to change the proxy's
localhost-only host port. Set `FINDS_PUBLIC_ORIGIN` to the matching origin when
running the routing test on a custom port, for example:

```sh
FINDS_APP_PORT=8081 docker compose --profile app up -d --build
FINDS_PUBLIC_ORIGIN=http://127.0.0.1:8081 pnpm --dir frontend test:production
```

The existing PostgreSQL development binding and named volume are unchanged.
The `postgres-roles` service runs before the backend, including on an existing
volume. It creates the limited `finds_app` and schema-owning `finds_migrator`
roles and transfers existing public schema objects to the migrator without
changing rows or migration history. The backend then applies pending migrations. Repeating the bootstrap is safe and does not broaden audit
permissions. No `down -v` or volume reset is needed.

Inspect health and stop the application without deleting database data:

```sh
docker compose --profile app ps
docker compose --profile app down
```

## Configuration

### Passkey authentication

Passkeys require an HTTPS browser origin, including local development. The plain
HTTP Compose topology above remains useful for public pages and queries. To use
the explicit local origin `https://localhost:8443` and RP ID `localhost`:

```sh
docker compose -f compose.yaml -f compose.https.yaml --profile app up -d --build
docker compose -f compose.yaml -f compose.https.yaml exec -T proxy cat /data/caddy/pki/authorities/local/root.crt > /tmp/finds-local-root.crt
```

Trust that development CA in your browser/OS before opening the site. Only the
public root certificate is exported. The proxy runs unprivileged and keeps its
development CA in memory-backed storage, so recreating it requires trusting a new
root. Do not use this override or local profiles in production.
If port 8443 is occupied, set `FINDS_TLS_PORT` on both Compose commands and use
that port in the browser; the override also sets the matching backend origin.

Production startup requires `FINDS_WEBAUTHN_RP_ID`, exact HTTPS
`FINDS_WEBAUTHN_ORIGINS` (comma-separated), and externally injected
`finds.security.hash-keys.<version>` values (Base64 random keys of at least 32
bytes). Set `FINDS_IDENTITY_HASH_VERSION` to an available positive version and
retain old versions while stored challenges/recovery proofs remain valid. The
adapter derives independent HMAC keys for each identity purpose. Only an explicit
`dev` or `test` profile allows temporary in-memory keys and the local RP/origin
defaults; adding a production profile disables these defaults.
Keep `finds.security.command-scope-hash-version` (default `1`) and its key stable
through the command retention window when rotating the active proof-hash key.
Each minute, maintenance removes at most 100 restricted sessions after their
24-hour replay window and 100 authentication challenges after expiry plus 24
hours. Registration challenges are deleted with their parent restricted session.

`FINDS_INITIAL_ADMIN_EMAILS` is an exact normalized-email allowlist, evaluated
only after email ownership verification. It does not match domains, wildcards,
plus-tags, or dot variations. Call `GET /auth/csrf` to obtain the session-bound
token and header name before ceremony POSTs. Cookies are always `Secure`,
`HttpOnly`, and `SameSite=Lax`; normal sessions require a discoverable Passkey
with user verification. Public GraphQL queries remain open; authenticated
GraphQL security and administrator mutations use audited command adapters.

Registration completion uses `Idempotency-Key` (UUID), with optional UUID
`X-Request-ID` and `X-Correlation-ID`. Only a server-bound restricted enrollment,
recovery or additional-Passkey session can register. Enrollment/recovery
completion returns the recovery code once; same-command retries return success
without the secret. Additional-Passkey completion returns only its opaque
management ID and retains the normal login.
`POST /auth/enrollment/otp/request` and `/auth/recovery/otp/request` accept
`{"email":"person@example.com"}` and the same idempotency/correlation headers.
Both return `202 {"accepted":true}` regardless of account existence, with the
same 200–220ms minimum response timing class. Database slowness may exceed that
floor. `/auth/enrollment/otp/verify` accepts `email` and `otp`; recovery verification
also requires `recoveryCode`. Proof verification replaces the browser session and
CSRF token; fetch `/auth/csrf` again before registering a Passkey. Neither proof
flow logs in. Enrollment/recovery restricted sessions cannot access
`/auth/session` or GraphQL. An additional-Passkey restricted session can read
`/auth/session` to confirm its account, but cannot use GraphQL. For a live
Passkey session, `GET /auth/session` returns the raw user ID, opaque
`userGlobalId`, roles and authentication time; expired/revoked sessions return
problem-details 401. Account-security GraphQL mutations require
`expectedUserId` (the viewer's opaque User ID), and
`POST /webauthn/register/begin` requires the same field in its JSON body.
Additional-Passkey `/webauthn/register/options` requires both that ID and the
original `beginKey`; enrollment/recovery options remain unbound and reject those
additional-registration fields. The adapters
reject a changed account or superseded begin before a security command, new
registration scope, or additional-registration challenge is created.

V6 stores shared fixed-window abuse counters keyed by purpose-separated HMACs;
raw email/IP/device values never enter the counter table. Enrollment and recovery
share request budgets of 3/email, 30/IP and 10/device per 60 seconds. Verification
has separate budgets of 10/email, 60/IP and 20/device. Idempotent retries count
toward these budgets. Throttling returns generic problem-details 429 and
`Retry-After` between 1 and 60 seconds. Account lockout remains 15 minutes after
five failed proofs, and reissue never resets failures. Recovery reissue requires
60 seconds. Cleanup deletes at most 1,000 expired buckets every 10 seconds.

The `__Host-finds-device` cookie is server-issued, MAC-authenticated, Secure,
HttpOnly, SameSite=Lax and valid for 30 days. It survives session rotation and
is an abuse signal, never an authentication credential. Client IP defaults to the
socket peer. Set `FINDS_TRUSTED_PROXY_CIDRS` to the actual ingress proxy addresses
or narrowly scoped networks to enable right-to-left `X-Forwarded-For` parsing.
Without an allowlist,
proxied clients share the proxy's IP budget; arbitrary forwarding headers are
ignored. Production replicas must share stable identity HMAC keys and PostgreSQL.
Security-management HTTP routes are added separately.

To bootstrap the first administrator, put the administrator's full email address
in `FINDS_INITIAL_ADMIN_EMAILS` in the **backend deployment environment** before
enrollment. A host shell variable is not automatically forwarded into a Compose
container; include it in that service's environment or deployment override.
Complete email verification and the first Passkey registration, save the recovery
code, then sign in with that Passkey. Only completed enrollment assigns `ADMIN`;
the allowlist does not promote existing users on restart. Administrators use the
same Passkey login and two-proof recovery as everyone else. Role changes require
a live administrator session authenticated with a Passkey within five minutes.

Recording mode has no public inbox or OTP-reading HTTP endpoint and never logs
codes. Automated lifecycle tests read the recording transport directly after
the real encrypted outbox dispatcher runs. For manual enrollment, use a local
SMTP capture server: disable `FINDS_MAIL_RECORDING`, enable SMTP, configure its
host/port, and explicitly select `finds.mail.smtp.tls=NONE` only for that trusted
local relay. Supply an external 32-byte AES key via `FINDS_MAIL_ENCRYPTION_KEY`
even under `dev` when SMTP is enabled. Read the OTP in the capture server's inbox;
no production mailbox, SMTP credentials, or production secrets are needed.
Keep using `localhost` in the browser: `127.0.0.1` is a different WebAuthn RP/origin.

The real-signature lifecycle gate runs PostgreSQL, encrypted mail delivery,
WebAuthn registration/login, session and credential invalidation,
two-proof recovery, role authorization, and audit/outbox rollback tests:

```sh
cd backend
export FINDS_TEST_DATABASE_URL=postgres://finds:finds@localhost:55432/finds_team
cargo test -p adapter-persistence -p adapter-notification -p bootstrap
```

After installing the locked frontend dependencies and Playwright Chromium above,
run the browser gate from `backend/`:

```sh
cargo test -p bootstrap browser -- --ignored
```

This opt-in test starts a temporary loopback HTTPS server on a free port with RP
`localhost`, an exact matching origin, and a throwaway test certificate. Chromium
uses a CDP virtual authenticator with resident credentials and user verification.
The test alone accepts that temporary certificate; OS trust is unchanged. OTPs
travel through the recording transport and a private test process pipe. The
browser checks actual Secure/HttpOnly/SameSite cookies, session and CSRF rotation,
registration, discoverable login, recovery, and rejection of the old key and
session. The certificate is never written to disk, and the browser is closed when
the test ends.
The ordinary backend gate does not require Node or a browser installation.

Defaults live in `backend/bootstrap/src/settings`. Every `finds.*` property below
can be given as an environment variable (`finds.crawl.lease-owner` becomes
`FINDS_CRAWL_LEASE_OWNER`) or as an argument (`--finds.crawl.lease-owner=a`).
Database URLs may use the `jdbc:postgresql:` or the `postgresql:` form. `RUST_LOG`
sets the log level. The most commonly deployed overrides are:

| Environment variable | Purpose | Default |
|---|---|---|
| `FINDS_DB_URL` | PostgreSQL URL | `jdbc:postgresql://localhost:55432/finds_team` |
| `FINDS_DB_PORT` | Compose host port | `55432` |
| `FINDS_DB_USER` | Runtime PostgreSQL user | `finds_app` |
| `FINDS_DB_PASSWORD` | Runtime PostgreSQL password | `finds` (development only) |
| `FINDS_MIGRATION_DB_URL` | URL for migrations | Runtime URL |
| `FINDS_MIGRATION_DB_USER` | Schema owner for migrations | `finds_migrator` |
| `FINDS_MIGRATION_DB_PASSWORD` | Schema owner password | `finds` (development only) |
| `FINDS_APP_PORT` | Same-origin proxy host port | `8080` |
| `FINDS_PUBLIC_ORIGIN` | Routing Playwright test origin; set to match `FINDS_APP_PORT` | `http://127.0.0.1:8080` |
| `FINDS_USER_AGENT_PRODUCT` | HTTP User-Agent product | `finds.team` |
| `FINDS_ROBOTS_PRODUCT_TOKEN` | robots.txt product token | `findsteam` |
| `FINDS_CONTACT_URL` | HTTPS operator contact in User-Agent | `https://finds.team/contact` |
| `FINDS_LEASE_OWNER` | Unique database lease owner | container hostname, then `local` |

Durations, concurrency, retry backoff, close grace, sitemap bounds, response
limits, and the GraphQL body limit are configuration properties under
 `finds.source`, `finds.crawl`, and `finds.graphql`.

### Verification mail

Default and production startup require an enabled SMTP or SES transport and an
external AES-256 key. Inject a Base64-encoded 32-byte random key through
`FINDS_MAIL_ENCRYPTION_KEY`, with its positive version in
`FINDS_MAIL_ACTIVE_KEY_VERSION`. Never store this key in the database or repository.
Set `FINDS_MAIL_SENDER` to the verified sending address.

Enable SMTP using `FINDS_MAIL_SMTP_ENABLED=true`, `FINDS_MAIL_SMTP_HOST`, and
`FINDS_MAIL_SMTP_PORT`. Credentials bind through `finds.mail.smtp.username` and
`finds.mail.smtp.password` (environment variables
`FINDS_MAIL_SMTP_USERNAME` and `FINDS_MAIL_SMTP_PASSWORD`). TLS defaults to required
STARTTLS; `finds.mail.smtp.tls=IMPLICIT` selects implicit TLS, and `NONE` is an
explicit trusted-local-relay setting. Enable SES using
`FINDS_MAIL_SES_ENABLED=true` and `FINDS_MAIL_SES_REGION`; SES uses the default AWS
credential chain. `finds.mail.ses.configuration-set` is optional.

Provider `priority` values under `finds.mail.smtp` and `finds.mail.ses` determine
order (larger first, defaults 100 and 50). Each provider has bounded retries under
`finds.mail.retry`; only definite temporary rejection permits retry or fallback.
`finds.mail.dispatch` configures the batch, lease, total send timeout, maximum
outbox attempts and retry delays. The lease must exceed the send timeout by at
least five seconds. SMTP also has connect/read timeouts. Expiry is checked before
every provider attempt. An ambiguous send or recovered lease is held until expiry,
because neither SMTP Message-ID nor SES tags guarantee deduplication.

On key rotation, keep old Base64 keys in `finds.mail.retained-keys` keyed by their
integer version until all outbox payloads for those versions expire or are
redacted. The active version must not also appear in this map. Explicit `dev` or
`test` with `FINDS_MAIL_RECORDING=true` may use an ephemeral in-memory key; queued
development mail cannot survive a restart unless a stable external key is supplied.
Recording cannot be combined with `production`/`prod` or an enabled real provider.
Delivery logs contain only categorical outcomes, provider names, latency and queue age.

### Database roles and existing volumes

The checked-in Compose credentials are only for local development. For an
external deployment, inject distinct role passwords through the deployment's
secret environment; never paste passwords into commands, documentation, or
version control. The bootstrap reads `FINDS_MIGRATION_DB_PASSWORD` and
`FINDS_DB_PASSWORD` directly from its environment. It requires an administrator
connection (`POSTGRES_USER`, `POSTGRES_DB`, and the usual libpq `PGHOST` /
`PGPASSWORD` settings). Run `deploy/postgres/00-create-runtime-role.sh` once
before deploying the backend, including for databases already at V1 or V2.
The Docker init directory only runs for new volumes; for local existing
volumes use the explicit `docker compose run --rm postgres-roles` command above.
The app profile automates this step.

The script is scoped to a dedicated finds.team database whose `public` schema
belongs to this service. It transfers table, sequence, and non-extension
function ownership in that schema; it refuses roles with inherited memberships.
Take the normal database backup before an operational ownership change. No
application data is deleted and no migrations are marked as applied. Custom
deployments using different login names must provision equivalent ownership
and grants themselves; the bundled SQL provisions `finds_migrator` and
`finds_app`. Future migrations must explicitly grant their runtime privileges.

Set `SPRING_PROFILES_ACTIVE=production` (or `prod`) in deployed environments;
startup rejects equal runtime and migrator usernames. The local app Compose
profile uses `dev` with recording mail and still supplies distinct database roles.
The runtime login has read/insert permission only on
the audit and security ledgers, no ownership or role membership, and no schema
CREATE permission. It cannot change migration history, disable triggers, or
truncate the audit ledger. The migrator remains a privileged operational
credential and must not be used for application queries.

Ordinary command request rows expire after 24 hours; `AUDIT` retention has no
ordinary expiration. Scheduled maintenance runs every minute (override
`finds.audit.maintenance-interval`), deleting at most 100 expired ordinary
requests per invocation. It also closes at most 100 abandoned crawl runs as
`LEASE_EXPIRED` after their lease window, provided no matching live lease
remains. It never fetches sources, replays a reserved run, or removes a newer
lease. A later scheduler window may create a new eligible run.

`SearchAuditEvents` is the administrator-only application query for immutable
history. Actor, action, target and half-open time filters use a descending
`(occurred_at, event_id)` cursor, with at most 100 events per page. Runtime
queries use the existing SELECT grant; no audit edit or delete API is exposed.

Identity denials write categorical security events without request bodies or
authentication material. If that independent write fails, the HTTP boundary
preserves its denial status and increments
`finds.security.events{outcome=write_failed,action=...}` with a categorical
warning. Alert on any increase: authorization remains denied, but security
history is degraded and the failed event is not retried. Administrator command
denials retain their stricter event-store failure propagation.

Audit retention/legal deletion is an explicit operator
procedure using a separately controlled administrative connection and backup:
stop writers, begin a transaction, disable `audit_events_immutable`, perform
only the approved scoped deletion, enable the trigger with `ENABLE ALWAYS`,
and commit. Record the authorization and affected event IDs externally. Roll
back on error. Never grant this capability to `finds_app`; automated audit
deletion is not part of application startup or ordinary command cleanup.

The scheduler scans every 15 minutes, but the domain policy—not the provider
adapter—decides whether each site is due. Database leases prevent cross-instance
overlap, a global semaphore bounds total crawling, and the source layer permits
one request per host with at least 500 ms between starts. robots.txt decisions
and bounded sitemap traversal are applied before provider parsing.

## Deployment egress policy

[`deploy/network-policy.yaml`](deploy/network-policy.yaml) is a defense-in-depth
Kubernetes policy for pods labeled `app.kubernetes.io/name=finds-team`. It
allows cluster DNS, PostgreSQL pods labeled
`app.kubernetes.io/name=postgresql`, and public HTTPS while excluding private,
loopback, link-local, documentation, multicast, and reserved address ranges.
Adjust the PostgreSQL peer for an external managed database before applying it.
The in-process DNS destination checks remain required because an egress policy
does not replace application-level redirect and DNS-rebinding validation.

## Verification

From the repository root, verify the shared Relay contract with:

```sh
pnpm relay:check
```

This checks committed Relay artifact freshness before any compiler-enabled test
can refresh output, tests the byte-identical canonical `.graphqls` launcher, and
runs the domain, application, persistence, GraphQL, and assembled backend
tests against PostgreSQL. `bootstrap/src/tests/relay.rs` sends the actual generated
Relay request text through `/graphql`, including fragments and variables, to
check public discovery, pagination, account isolation, administration, and
mutation replay. Cargo, the locked frontend dependencies, and
`FINDS_TEST_DATABASE_URL` are required. When schema or operation sources change,
run `pnpm --dir frontend relay`, commit the generated artifacts, and rerun this
gate. `pnpm frontend:check` remains the complete frontend compatibility gate.

The backend needs Cargo and a C compiler; the Nix shell supplies both. Tests that
use PostgreSQL connect to `FINDS_TEST_DATABASE_URL`, which must name a superuser
of a disposable server such as the Compose one. Each test creates its own
`finds_test_*` database, and later runs drop those older than an hour. Run every
check:

```sh
docker compose up -d postgres
nix develop
cd backend
export FINDS_TEST_DATABASE_URL=postgres://finds:finds@localhost:55432/finds_team
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Run one layer while iterating:

```sh
cargo test -p finds-domain
cargo test -p finds-application
cargo test -p adapter-source
cargo test -p adapter-persistence
cargo test -p adapter-graphql
cargo test -p bootstrap
```

The backend crates have inward-only dependencies:

- `domain`: immutable values and pure business policies;
- `application`: use cases and ports;
- `mail` and `mail-transports`: delivery contract, retries, SMTP and SES;
- `adapter-notification`: encrypted outbox delivery;
- `adapter-source`: safe web protocols and provider parsers;
- `adapter-persistence`: PostgreSQL migrations and queries;
- `adapter-graphql`: schema and transport mapping;
- `bootstrap`: wiring, scheduling, HTTP, authentication and operations.

The dependency direction is `bootstrap -> adapter-* -> application -> domain`.
GraphQL types are generated from `schema/finds.graphqls` into Cargo's build
output and are never committed.

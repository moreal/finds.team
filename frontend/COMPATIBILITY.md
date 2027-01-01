# Frontend compatibility foundation

The baseline is Solid/Web `2.0.6`, TanStack Start/Router `2.0.0-rc.12`, Relay compiler/runtime `20.1.1`, and Vite `8.3.8`. Controls come from SolidUI on
UI SDK, styled with Tailwind CSS 4.

## Resolved package matrix

The exact direct versions below are present in `pnpm-lock.yaml` and were
confirmed from the installed graph with `pnpm list --depth 0 --json`. The Nix
shell resolves Node `24.19.0`; the root `packageManager` and Corepack-managed
lock resolve pnpm `12.10.1`.

| Package | Resolved version | Scope |
| --- | --- | --- |
| `solid-js` / `@solidjs/web` | `2.0.6` / `2.0.6` | Active application runtime |
| `@tanstack/solid-start` / `@tanstack/solid-router` | `2.0.0-rc.12` / `2.0.0-rc.12` | Active SSR/router runtime |
| `relay-runtime` / `relay-compiler` | `20.1.1` / `20.1.1` | Active runtime and build-time codegen |
| `graphql` | `16.11.0` | Relay compiler input tooling |
| `@tanstack/virtual-core` | `3.17.11` | Active virtual-list engine |
| `@ui-sdk/solid` / `@ui-sdk/core` | `0.1.0-beta.26` / `0.1.0-beta.26` | Active control behavior under the SolidUI components |
| `tailwindcss` / `@tailwindcss/vite` | `4.3.5` / `4.3.5` | Build-time styling |
| `tw-animate-css` | `1.5.0` | Build-time overlay animations |
| `class-variance-authority` / `clsx` / `tailwind-merge` | `0.7.1` / `2.1.1` / `3.7.3` | Class composition used by the SolidUI components |
| `@tanstack/solid-virtual` | `3.13.40` | Test-only failed candidate; virtual-core is active |
| `vite` / `@solidjs/vite-plugin` | `8.3.8` / `3.0.1` | Build and Solid transform |
| `vite-plugin-relay-lite` / `vite-plugin-cjs-interop` | `0.12.0` / `4.0.3` | Relay transform and runtime interop |
| `typescript` / `vitest` | `5.9.3` / `5.0.5` | Type and unit-test gates |
| `@playwright/test` | `1.63.0` | Browser compatibility gate |
| `@solidjs/testing-library` / `@testing-library/jest-dom` | `1.0.0-rc.2` / `7.0.1` | DOM test support |
| `jsdom` / `@types/jsdom` | `28.1.0` / `28.0.3` | DOM test environment and types |
| `@types/node` / `@types/relay-runtime` | `24.10.0` / `20.1.1` | Type-only tooling |

## Peer policy, overrides, and remaining diagnostics

`.npmrc` keeps `strict-peer-dependencies=false` only for this prerelease
compatibility foundation. `pnpm-workspace.yaml` contains exactly one scoped
`allowedVersions` entry:

| Override | Declared peer | Resolved peer | Scope and evidence |
| --- | --- | --- | --- |
| `@tanstack/solid-virtual>solid-js` | `^1.3.0` | `2.0.6` | Test-only Solid adapter probe; its production bundle fails and virtual-core remains active. |

`pnpm peers check` intentionally remains nonzero. Every reported mismatch is
named here; none has an additional override:

| Packages reporting the peer | Wanted | Installed | Scope |
| --- | --- | --- | --- |
| `@solid-primitives/utils@6.4.1`, `refs@1.1.4`, `static-store@0.1.4`, `styles@0.1.4`, `rootless@1.5.4`, `scheduled@1.5.3`, `event-listener@2.4.6`, `media@2.3.6`, `keyboard@1.3.7`, `bounds@0.1.7`, `resize-observer@2.2.0` → `solid-js` | `^1.6.12` | `2.0.6` | Transitive through the TanStack router's Solid devtools graph; covered by SSR, hydration, DOM, type, browser, and build gates. |
| `@solid-devtools/logger@0.9.11`, `shared@0.20.0`, `debugger@0.28.1` → `solid-js` | `^1.9.0` | `2.0.6` | Transitive through `@tanstack/solid-router@2.0.0-rc.12`; same active-runtime gate coverage. |
| `vite-plugin-relay-lite@0.12.0` → `vite` | `^2.0.0 || ^3.0.0 || ^4.0.0 || ^5.0.0 || ^6.0.0 || ^7.0.0` | `8.3.8` | Build-time Relay transform; covered by codegen, query, hydration, typecheck, and production-build gates. |

No package is patched.

## Relay runtime boundary

- `solid-relay@1.0.0-beta.29` imports removed Solid 1 APIs and
  `solid-js/store`, so it cannot load on this baseline. `src/relay/RelayRoot.tsx`
  supplies only the local environment provider/context. Replace that boundary
  with upstream bindings once compatible; add query/fragment/pagination/mutation
  bindings only when product code needs them. We own binding correctness meanwhile.
- Relay 20 rejects `.graphqls`. `scripts/relay.ts` refreshes `.relay/schema.graphql`
  from the canonical `../schema/finds.graphqls` bytes and derives an ignored
  compiler config before every compile, validation, watch, and Vite codegen run.
  Watch mode also refreshes on canonical schema changes. Neither derived file is
  committed. Remove the adapter once Relay accepts the canonical extension.
- `vite-plugin-relay-lite@0.12.0` declares Vite peers through 7. The pinned Vite 8
  combination passes compiled-query tests, actual production-mode DOM hydration,
  typecheck, and client/server production builds. Its automatic codegen launcher
  emits Node's `DEP0190` warning because the upstream plugin uses `spawn` with
  `shell: true`; our launcher passes argument arrays without a shell.
- Existing Solid 1 peer declarations under Solid devtools/primitives remain
  upstream metadata mismatches from the scaffold. No Solid 1 runtime is added.

Route loaders preload and await their Relay queries before Start dehydrates the
router. Only `RecordSource.toJSON()` enters Start's nonce-protected serialization;
the browser restores it before rendering the provider. SSR calls require
`FINDS_INTERNAL_GRAPHQL_URL`; browser requests use `/graphql` with same-origin
credentials. Server forwarding allows `cookie`, `accept-language`, `x-request-id`,
and, for mutations only, `x-csrf-token`/`x-xsrf-token`. Browser mutation CSRF-token
acquisition belongs to the later identity/mutation integration.

Run the full fail-fast gate from the repository root with the pinned
Corepack/pnpm toolchain:

```sh
pnpm install --frozen-lockfile
pnpm --dir frontend exec playwright install chromium
pnpm frontend:check
```

The gate order is Relay validation, TypeScript, Vitest, all fixture Playwright
acceptance specs (compatibility, catalog, discovery, authentication,
administration, the primary-route accessibility/keyboard matrix, and concurrent
SSR isolation), the production build, then `test:built` against the
emitted artifacts. That final suite verifies nonce-only CSP, a unique nonce on
every script, one hydration bootstrap, no dynamic evaluation, and no internal
GraphQL endpoint in the client bundle. The opt-in Solid Virtual failure
reproduction below remains outside the passing gate.

Catalog pixel comparisons run only with native macOS Chromium. The Darwin goldens
of the previous design were removed with it; record and review new ones with
`--update-snapshots` before relying on that comparison. Linux, Windows, and remote browser connections still run every
catalog accessibility/control assertion and save/attach screenshot artifacts
under `frontend/test-results`; they do not look for absent platform goldens.
Those runs require artifact review for visual changes, not an automatic pixel
comparison claim. Main-route captures use artifact review on every platform.
Keep macOS pixel comparison in the release checks until a separately reviewed,
pinned Linux baseline is committed. Do not generate or approve baseline images
as a side effect of an ordinary gate run.

Fixture configuration never selects live infrastructure from environment
variables. Live backend/Caddy checks use the separate production configuration:
`FINDS_PUBLIC_ORIGIN=http://127.0.0.1:8080 pnpm --dir frontend test:production`.

## SolidUI and UI SDK

Three layers separate upstream code from product code:

- `src/components/ui/` holds SolidUI components copied by `solidui-cli@1.0.3`
  (`components.json`, style `vega`). Keep them as upstream wrote them so they can
  be refreshed; delete a component nobody imports.
- `src/ui/` is the finds.team design system. It adapts those components to our
  tokens, target sizes, Korean wording, and server rendering. Pages and features
  import only from here.
- `src/ui/theme.css` maps the approved palette to SolidUI's variables for light,
  dark, and the system preference. `src/styles/app.css` is the only stylesheet
  entry; `src/styles/solid-ui.css` carries the state variants the components use.

Add a component with `pnpm dlx solidui-cli@1.0.3 add <name>` from `frontend/`, then
wrap it in `src/ui/`. UI SDK is a beta: pin it exactly and run the gate below on
every update.

The Content Security Policy is unchanged, so server markup must not contain
`style` attributes. UI SDK's Select, Combobox, and Checkbox render hidden form
inputs with inline styles on the server. Therefore:

- `Select` wraps the native `<select>`, which also works before hydration and
  opens the platform picker on phones.
- `Combobox` and `MultiCombobox` render a plain labelled field until hydration.
- `Checkbox` is used only in content that appears after a client action.

UI SDK adds its own rules through constructed stylesheets, which the policy allows.

```sh
pnpm --dir frontend exec playwright install chromium
pnpm --dir frontend test --run src/ui
pnpm --dir frontend exec playwright test e2e/controls-hydration.spec.ts e2e/composites.spec.ts
```

`src/ui/__tests__/hydration.test.tsx` builds production SSR and client bundles of
the controls and the job filters, checks that the served HTML has no `style`
attribute, hydrates it in jsdom, and drives buttons, fields, overlays, tabs, and
comboboxes. The Playwright specs repeat this in a browser under the application's
nonce-only CSP and fail on any console warning or error.

On macOS, headless Chromium and WebKit cannot drive a native select popup with
synthetic ArrowDown/Enter, even for a plain HTML select outside Solid. Use Linux
Chromium for the complete keyboard gate; a local Linux browser server is supported:

```sh
docker run --rm --init --publish 127.0.0.1:3300:3000 mcr.microsoft.com/playwright:v1.63.0-noble npx -y playwright@1.63.0 run-server --host 0.0.0.0 --port 3000
# In another terminal; choose a free local port if 3300 is occupied.
PW_TEST_CONNECT_WS_ENDPOINT=ws://127.0.0.1:3300/ PW_TEST_CONNECT_EXPOSE_NETWORK='<loopback>' pnpm --dir frontend exec playwright test e2e/controls-hydration.spec.ts
```

## SOLID-VIRTUAL3-SOLID2

`src/ui/virtual/VirtualList.tsx` uses `@tanstack/virtual-core@3.17.11` with
Solid 2's `onSettled` lifecycle and two-phase effects. Product code imports only
this local component. Its public `VirtualListProps<T>` exposes local props and
Solid accessor/JSX types, with no TanStack types. Pass readonly `items`, a positive
`estimateSize(index)` in pixels, stable unique `getKey(item)` values, and a
`children(item, index)` renderer whose two arguments are reactive accessors.
The renderer runs once for each mounted key; read `item()` and `index()` in JSX
or component props so same-key data updates and reorder positions stay live
without recreating the row's subtree or local state:

```tsx
<VirtualList items={rows()} estimateSize={() => 80} getKey={(row) => row.id} enabled={enabled()}>
  {(item, index) => <Row item={item()} position={index() + 1} />}
</VirtualList>
```

The exact `@tanstack/solid-virtual@3.13.40` candidate declares `solid-js@^1.3.0`.
With the package-scoped peer allowance resolving it to `2.0.6`, the actual
production SSR/client browser harness fails during bundling: `"./store" is not
exported` by Solid 2. The adapter also imports removed `createComputed`,
`mergeProps`, and `onMount` APIs. It cannot reach hydration on this baseline;
this is a build incompatibility, not a passing hydration result. No Solid 1
shim or downgraded runtime is introduced.

The failed adapter is retained only as an exact development dependency and
reproduction fixture in `src/ui/virtual/__tests__/solid/`. Reproduce the failure:

```sh
SOLID_VIRTUAL_COMPATIBILITY=1 pnpm --dir frontend exec playwright test e2e/virtual-list.spec.ts
```

Remove that fixture, development dependency, and scoped peer allowance when a
Solid 2 adapter passes the same gate. The allowance does not assert production
compatibility. The existing unrelated peer diagnostics remain unchanged.

The local contract is:

- SSR renders at most the first 20 items in normal flow, with list semantics and
  full-set positions. It never estimates or measures row geometry, emits inline
  styles, or creates a virtualizer. Hydration uses those same keys and nodes.
- After hydration settles, `enabled` still defaults to false. Disabled lists
  render all supplied items. Callers enable only collections their product
  measurements justify; the adapter additionally requires more than 20 rows and
  more than three viewportfuls, computed from the first page's actual average
  row height. That keyed measurement evidence survives the page leaving the
  mounted window; the current window does not replace the collection sample.
  Evidence is tied to the current collection, item identities, and caller
  enablement. Replaced content must be measured after its DOM update before it
  can activate virtualization, even when its keys are retained.
  Empty, hidden, and unmeasurable lists remain disabled until measurable.
- Resize observation and a coalesced post-update measurement pass recheck the
  threshold after collection/content changes. Pending fresh evidence may retain
  an already-active mode but cannot activate an inactive list. Fresh first-page
  heights can activate or deactivate it; ordinary scrolling retains the same
  collection sample and cannot cause mode oscillation. When changed sample rows
  are offscreen, they are temporarily mounted to obtain fresh evidence.
  Real size changes on already-mounted rows, or a changed container width,
  invalidate offscreen sample geometry even when item identities are unchanged.
  Newly mounted window rows establish a size baseline; their initial observer
  notifications and canvas estimate corrections do not trigger resampling.
  The core measures variable-height rows and positions them only after activation.
  Styles use an external stylesheet plus browser CSSOM property assignments,
  preserving the existing nonce-only CSP. The scroll container has a default
  `max-height: min(70vh, 40rem)`; a containing stylesheet can size
  `.ui-virtual-list` for its layout.
- Keys preserve the row subtree, component state, and focus across append,
  reorder, and same-key data replacement, as well as scroll/measurement updates.
  Solid's keyed entry accessors own each row's live values until disposal, so
  removal, clearing, and full replacement cannot read already-deleted map keys.
  Activation seeds the core with existing row measurements and the current
  scroll offset. Mode transitions preserve the visible keyed item and its
  within-row offset even when preceding estimates differed from real heights.
  Five overscan rows
  surround the visible range. The focused row and its five neighbours on each
  side remain mounted even when pointer scrolling moves the viewport away;
  leaving the list releases that retained range. The initial page remains
  mounted while scrolled to the top.
- Server pagination remains the caller's responsibility. The initial SSR bound
  is not a substitute for a server connection page or its continuation controls.

Run the local gate:

```sh
pnpm --dir frontend test --run src/ui/virtual
pnpm --dir frontend exec playwright test e2e/virtual-list.spec.ts
```

The 20 real-browser cases passed on macOS Chromium and Linux Chromium with Solid
`2.0.0-rc.9`; rerun them on the current versions. They cover
retained SSR nodes with no diagnostics, caller/measurement gating, growth and
shrink, disabling, initially empty data, resizing, variable-height end/back
scrolling, child DOM/state retention with live item/index updates, scrolled mode
transitions, heterogeneous-height mode stability, removal/replacement/clearing
in both modes with owner disposal, fresh activation evidence in both size
directions, offscreen CSS shrink/re-expand with unchanged items, width-only
container invalidation with the sample offscreen, no sample remounts during
ordinary scroll estimate corrections, and forward/backward keyboard traversal
through 35 rows. SSR assertions check the exact 20-row page and retained
child identity/text after hydration. All browser
console warnings/errors fail the gate.

import { resolve } from "node:path";
import { runInContext } from "node:vm";
import { JSDOM, VirtualConsole } from "jsdom";
import { fetchQuery } from "relay-runtime";
import { afterEach, expect, it, vi } from "vitest";

import { createServerRelayEnvironment } from "../environment";
import { buildHydrationFixture } from "../../test/hydrationFixture";
import { probeQuery, probeResponse } from "./RelayProbe";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

it("hydrates the existing SSR DOM from restored records without a duplicate initial query", async () => {
  vi.stubEnv("FINDS_INTERNAL_GRAPHQL_URL", "http://backend.test/graphql");
  const fetch = vi.fn().mockResolvedValue(Response.json(probeResponse("from-server")));
  vi.stubGlobal("fetch", fetch);
  const server = createServerRelayEnvironment(new Request("https://finds.team/jobs"));
  await fetchQuery(server, probeQuery, {}).toPromise();
  const records = JSON.stringify(server.getStore().getSource().toJSON());
  const [serverCode, clientCode] = await Promise.all([
    buildHydrationFixture(resolve(import.meta.dirname, "hydrate-server.tsx"), { server: true }),
    buildHydrationFixture(resolve(import.meta.dirname, "hydrate-client.tsx"), { globalName: "RelayHydrationFixture" }),
  ]);
  const serverFixture = await import(/* @vite-ignore */ `data:text/javascript;base64,${Buffer.from(serverCode).toString("base64")}`);
  const html = serverFixture.renderProbe(server);

  const errors: unknown[] = [];
  const browser = new JSDOM(`<!doctype html>${html}`, {
    url: "https://finds.team/", runScripts: "outside-only",
    virtualConsole: new VirtualConsole().on("error", (error) => errors.push(error)).on("warn", (warning) => errors.push(warning)),
  });
  const original = browser.window.document.querySelector("p");
  fetch.mockClear();
  browser.window.fetch = fetch;
  try {
    const vm = browser.getInternalVMContext();
    for (const script of browser.window.document.querySelectorAll("script")) {
      runInContext(script.textContent ?? "", vm);
    }
    runInContext(clientCode, vm);
    const fixture = (browser.window as unknown as {
      RelayHydrationFixture: { hydrateProbe(records: Record<string, unknown>): Promise<() => void> };
    }).RelayHydrationFixture;
    const dispose = await fixture.hydrateProbe(JSON.parse(records));
    expect(browser.window.document.querySelector("p")).toBe(original);
    expect(original?.textContent).toBe("from-server");
    expect(fetch).not.toHaveBeenCalled();
    expect(errors).toEqual([]);
    dispose();
  } finally {
    browser.window.close();
  }
}, 20_000);

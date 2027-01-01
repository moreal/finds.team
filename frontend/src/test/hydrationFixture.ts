import { resolve } from "node:path";
import solid from "@solidjs/vite-plugin";
import { build } from "vite";
import relay from "vite-plugin-relay-lite";

// Vitest deliberately disables Solid hydration markers. Build both production
// conditions so these tests exercise the actual SSR/client hydration contract.
export async function buildHydrationFixture(entry: string, target: { server: true } | { server?: false; globalName: string }) {
  const output = await build({
    configFile: false,
    root: resolve(import.meta.dirname, "../.."),
    plugins: [relay({ codegen: false }), solid({ ssr: true })],
    logLevel: "silent",
    resolve: { tsconfigPaths: true, alias: { "solid-js/web": "@solidjs/web" } },
    define: { "process.env.NODE_ENV": '"production"' },
    ssr: { noExternal: true },
    build: {
      write: false,
      minify: false,
      ...(target.server
        ? { ssr: entry }
        : { lib: { entry, formats: ["iife" as const], name: target.globalName } }),
    },
  });
  if ("close" in output) throw new Error("Expected a one-shot build");
  const code = (Array.isArray(output) ? output[0] : output).output.find((chunk) => chunk.type === "chunk")!;
  if (code.type !== "chunk") throw new Error("Expected a JavaScript bundle");
  return code.code;
}

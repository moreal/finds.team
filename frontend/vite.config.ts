import solid from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { tanstackStart } from "@tanstack/solid-start/plugin/vite";
import { defineConfig } from "vitest/config";
import { cjsInterop } from "vite-plugin-cjs-interop";
import relay from "vite-plugin-relay-lite";

export default defineConfig(({ command }) => ({
  plugins: [
    tailwindcss(),
    tanstackStart({ router: { routeFileIgnorePattern: command === "build" ? "__dev" : undefined } }),
    relay({ cwd: import.meta.dirname }),
    cjsInterop({ dependencies: ["relay-runtime"] }),
    solid({ ssr: true }),
  ],
  resolve: {
    tsconfigPaths: true,
    alias: {
      "solid-js/web": "@solidjs/web",
    },
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.{ts,tsx}"],
  },
}));

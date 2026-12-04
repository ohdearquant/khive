import { configDefaults, defineConfig } from "vitest/config";
import { fileURLToPath } from "node:url";

export default defineConfig({
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  test: {
    environment: "jsdom",
    setupFiles: ["./src/test/setup.ts"],
    css: false,
    // The showcase component tests render the golden repository bundle in jsdom: about 1-5 s
    // each, and up to about 18 s when the whole suite shares the CI runner's cores. At the
    // default 5 s the slowest of them fail by turns, so every test gets the headroom.
    testTimeout: 30_000,
    exclude: [
      ...configDefaults.exclude,
      "e2e/**",
      "scripts/design-token-contract.test.mjs",
    ],
  },
});

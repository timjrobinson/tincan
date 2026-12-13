import { defineConfig } from "vitest/config";

// Most tests drive React-free modules and need nothing of a browser. The few that render
// say so themselves with `// @vitest-environment jsdom`.
export default defineConfig({
  test: { include: ["src/**/*.test.{ts,tsx}"], environment: "node" },
});

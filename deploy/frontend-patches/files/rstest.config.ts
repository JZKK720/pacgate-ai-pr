import { resolve } from "path";

import { pluginReact } from "@rsbuild/plugin-react";
import { defineConfig } from "@rstest/core";

// Build wiring is identical across projects; only the environment and which
// files each one claims differ.
const shared = {
  plugins: [pluginReact()],
  resolve: {
    alias: {
      "@": resolve(__dirname, "src"),
    },
  },
  output: {
    // Streamdown imports KaTeX CSS as a side effect. Bundle these packages so
    // Rsbuild processes that CSS import instead of Node trying to load it.
    // Nextra's client icons also use extensionless imports that need bundling.
    // Pacgate overlay: @openuidev/react-ui ships an index.css side effect that
    // markdown-content.tsx pulls in; without bundling it, every .dom.test.tsx
    // that renders <MarkdownContent> dies on "Unknown file extension .css".
    bundleDependencies: ["streamdown", "katex", "nextra", "@openuidev/react-ui"],
  },
};

export default defineConfig({
  projects: [
    {
      ...shared,
      name: "node",
      include: ["tests/unit/**/*.test.ts", "tests/unit/**/*.test.tsx"],
      // A DOM environment costs roughly 3x the runtime of this suite, so the
      // pure-logic tests that make up nearly all of it stay on node and only
      // `*.dom.test.*` pays for a document.
      exclude: { patterns: ["**/*.dom.test.*"], override: false },
    },
    {
      ...shared,
      name: "dom",
      testEnvironment: "happy-dom",
      include: ["tests/unit/**/*.dom.test.ts", "tests/unit/**/*.dom.test.tsx"],
    },
  ],
});

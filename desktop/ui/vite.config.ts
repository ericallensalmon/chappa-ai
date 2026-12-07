import { defineConfig } from "vite";

export default defineConfig({
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
  },
  build: {
    // The app loads its UI from local files inside the bundle, never over a
    // network, so one large chunk costs nothing at start-up. The default
    // 500 kB warning would fire on every build and hide a real one; this
    // still warns if the bundle grows well past its current size.
    chunkSizeWarningLimit: 2000,
  },
  // vitest reads this block; jsdom is opted into per-file via
  // `// @vitest-environment jsdom` where DOM APIs are needed.
  test: {
    environment: "node",
    setupFiles: ["./src/test-setup.ts"],
  },
} as never);

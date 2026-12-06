import { defineConfig } from "vite";

// Tauri expects a fixed port and must see Rust errors in the terminal.
// Two pages: the main window and the About window.
export default defineConfig({
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "safari15",
    outDir: "dist",
    rollupOptions: {
      input: {
        main: `${import.meta.dirname}/index.html`,
        about: `${import.meta.dirname}/about.html`,
      },
    },
  },
});

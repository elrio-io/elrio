// The interface's build (ARCHITECTURE.md §15). `pnpm dev` runs the pages
// with instant reloads and passes /api to a local `elrio serve`.
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    proxy: {
      "/api": process.env.ELRIO_SERVE ?? "http://127.0.0.1:8080",
    },
  },
});

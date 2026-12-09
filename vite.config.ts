import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import { resolve } from "path";

export default defineConfig({
  plugins: [vue()],
  resolve: {
    alias: {
      "@": resolve(__dirname, "src")
    }
  },
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        popup: resolve(__dirname, "popup.html"),
        editor: resolve(__dirname, "editor.html"),
        capture: resolve(__dirname, "capture.html")
      }
    }
  },
  server: {
    port: 5173,
    strictPort: true
  }
});

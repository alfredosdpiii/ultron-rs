import { defineConfig } from "vite";
import tailwindcss from "@tailwindcss/vite";

const aelApiTarget = process.env.VITE_AEL_API?.trim();
const apiProxy = aelApiTarget
  ? {
      "/api": {
        target: aelApiTarget,
        changeOrigin: true,
      },
    }
  : undefined;

export default defineConfig({
  plugins: [tailwindcss()],
  clearScreen: false,
  esbuild: {
    jsx: "automatic",
  },
  optimizeDeps: {
    exclude: ["ael-ui"],
    include: [
      "react",
      "react-dom",
      "react/jsx-runtime",
      "react/jsx-dev-runtime",
      "ael-ui > @tanstack/react-query",
      "ael-ui > @tanstack/react-router",
      "ael-ui > @tanstack/react-virtual",
      "ael-ui > @base-ui/react",
      "ael-ui > @base-ui/react > @base-ui/utils > use-sync-external-store/shim",
      "ael-ui > @base-ui/react > @base-ui/utils > use-sync-external-store/shim/with-selector",
      "ael-ui > @phosphor-icons/react",
      "ael-ui > allotment",
      "ael-ui > zod",
    ],
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
    ...(apiProxy ? { proxy: apiProxy } : {}),
  },
  preview: {
    port: 1420,
    strictPort: true,
    ...(apiProxy ? { proxy: apiProxy } : {}),
  },
});

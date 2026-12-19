// Builds ServeMate's settings page into one file, `../src/page.html`, which
// the server carries inside its program. Run `bun run build` in this folder
// after a change here, and commit the file: the server then builds with
// cargo alone.

import { readFileSync, rmSync, writeFileSync } from "fs";
import { resolve } from "path";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig, type Plugin } from "vite";

const here = import.meta.dirname;
const built = resolve(here, "dist");

/** Puts the page's script and styles into its HTML, and the HTML where the
    server reads it. */
function onePage(): Plugin {
  return {
    name: "servemate-one-page",
    closeBundle() {
      const file = (path: string) =>
        readFileSync(resolve(built, path.replace(/^\//, "")), "utf8");
      const page = file("index.html")
        .replace(
          /<script type="module"[^>]*src="([^"]+)"[^>]*><\/script>/,
          (_, path) =>
            // The page ends the script where the text "</script" stands.
            `<script type="module">${file(path).replaceAll("</script", "<\\/script")}</script>`,
        )
        .replace(
          /<link rel="stylesheet"[^>]*href="([^"]+)"[^>]*>/,
          (_, path) => `<style>${file(path)}</style>`,
        );
      if (/<script[^>]*\ssrc=|<link rel="stylesheet"/.test(page))
        throw new Error("the page still loads a file of its own");
      writeFileSync(resolve(here, "../src/page.html"), page);
      rmSync(built, { recursive: true });
    },
  };
}

export default defineConfig({
  root: here,
  plugins: [react(), tailwindcss(), onePage()],
  resolve: { alias: { "@": resolve(here, "src") } },
  build: {
    outDir: built,
    emptyOutDir: true,
    cssCodeSplit: false,
    modulePreload: false,
    // The page is one file by design.
    chunkSizeWarningLimit: 1024,
    rollupOptions: { output: { inlineDynamicImports: true } },
  },
});

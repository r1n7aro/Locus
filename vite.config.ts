import path from "node:path";
import { readdirSync, writeFileSync } from "node:fs";
import { defineConfig, normalizePath } from "vite";
import vue from "@vitejs/plugin-vue";
// @ts-expect-error build helper is a native Node module
import { clientEdition } from "./scripts/client-edition.mjs";

const edition: "public" | "internal" = clientEdition();
const internalClient = edition === "internal";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;

// https://vitejs.dev/config/
export default defineConfig(async ({ mode }) => ({
  plugins: [vue(), {
    name: "locus-client-edition",
    generateBundle() {
      if (!internalClient) {
        for (const id of this.getModuleIds()) {
          const normalized = normalizePath(id);
          if (normalized.includes("/src/server-client/") && !normalized.endsWith("/public.ts")) {
            this.error(`Internal client module in public build: ${normalized}`);
          }
        }
      }
    },
    writeBundle() {
      if (mode === "remote") return;
      const output = path.resolve(import.meta.dirname, internalClient ? "dist-internal" : "dist");
      const files = readdirSync(output, { recursive: true, withFileTypes: true })
        .filter(entry => entry.isFile() && entry.name !== ".locus-edition.json")
        .map(entry => normalizePath(path.relative(output, path.join(entry.parentPath, entry.name))));
      writeFileSync(path.join(output, ".locus-edition.json"), JSON.stringify({ edition, files }));
    },
  }],
  define: { __LOCUS_SERVER_CLIENT__: internalClient },

  resolve: {
    alias: [
      { find: "@locus/server-client", replacement: path.resolve(import.meta.dirname,
        `src/server-client/${internalClient ? "internal" : "public"}.ts`) },
      {
        find: /^vue$/,
        replacement: "vue/dist/vue.esm-bundler.js",
      },
    ],
  },

  test: {
    setupFiles: ["src/__tests__/setupVitest.ts"],
    include: ["src/__tests__/**/*.test.ts"],
    exclude: ["ref/**"],
  },

  build: {
    outDir: mode === "remote" ? "mobile/dist/remote" : internalClient ? "dist-internal" : "dist",
    copyPublicDir: mode !== "remote",
    emptyOutDir: true,
    // Locus ships exclusively on WebView2 (Chromium); top-level await in
    // src/i18n.ts (async locale catalogs) needs a post-es2020 target.
    target: "chrome105",
    chunkSizeWarningLimit: 800, // three.js chunk ~725KB, already lazy-loaded
    rollupOptions: {
      input: mode === "remote" ? path.resolve(import.meta.dirname, "mobile.html") : {
        // Main app entry plus the lightweight sub-window entry; sub-windows
        // (plan review, diff review, View hosts, ...) skip the main store
        // and service graph entirely.
        main: path.resolve(import.meta.dirname, "index.html"),
        window: path.resolve(import.meta.dirname, "window.html"),
        unityView: path.resolve(import.meta.dirname, "unity-view.html"),
        // Page the desktop serves to the Locus Remote mobile app.
        mobile: path.resolve(import.meta.dirname, "mobile.html"),
      },
      output: {
        manualChunks(id) {
          const normalizedId = normalizePath(id);
          if (normalizedId.includes("/node_modules/ag-psd/")) return "binary-preview";
          if (normalizedId.includes("/node_modules/three/")) return "three-preview";
          if (
            normalizedId.includes("/node_modules/@codemirror/")
            || normalizedId.includes("/node_modules/@lezer/")
            || normalizedId.includes("/node_modules/style-mod/")
            || normalizedId.includes("/node_modules/w3c-keyname/")
            || normalizedId.includes("/node_modules/crelt/")
          ) {
            return "markdown-editor";
          }
          // The mobile home screen needs Vue, but not the desktop SFC compiler
          // or Markdown renderer. Each chunk crosses the phone's TLS proxy.
          if (normalizedId.includes("/node_modules/@vue/compiler-sfc/")) return "vue-sfc";
          if (normalizedId.includes("/node_modules/highlight.js/") || normalizedId.includes("/node_modules/marked/")) {
            return "markdown-renderer";
          }
          if (
            normalizedId.includes("/node_modules/vue/")
            || normalizedId.includes("/node_modules/@vue/")
            || normalizedId.includes("/node_modules/pinia/")
          ) {
            return "vendor";
          }
        },
      },
    },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: internalClient ? 14902 : 14901,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. Tell Vite's file watcher to ignore large / churny trees that don't
      //    need HMR. On Windows each watched directory costs one
      //    ReadDirectoryChangesW handle; build churn (src-tauri/obj, dotnet,
      //    parallel-agent worktrees) leaks them, and left unbounded the dev
      //    server accrued ~46k handles within minutes of startup. The compile
      //    -server apphost.exe in obj/ can also be locked by dotnet while
      //    Tauri rebuilds, making Node's fs watcher exit on EBUSY.
      //    node_modules & .git are already ignored by Vite's defaults; the
      //    rest mirrors .gitignore.
      ignored: [
        // native / .NET build outputs (locked & churny during tauri dev)
        "**/src-tauri/**", // also covers src-tauri/gen managed runtimes (~1.4k dirs)
        "**/locus_compile_server/**/bin/**",
        "**/locus_compile_server/**/obj/**",
        // workspace-only trees (see .gitignore)
        "**/.claude/**", // parallel-agent worktrees + session data (~9k dirs)
        "**/testproject/**",
        "**/ref/**",
        "**/plans/**",
        "**/experiments/**",
        "**/docs/**", // separate Mintlify site with its own node_modules
        // caches / temp / artifacts
        "**/.cache/**",
        "**/.tmp/**",
        "**/tmp/**",
        "**/debug/**",
        "**/.codex/**",
        "**/codex-artifacts/**",
        "**/artifacts/**", // CLI driver binaries, profiles and isolated runtimes
        "**/.venv/**",
        "**/.venv-docs/**",
        // build output
        "**/dist/**",
        "**/dist-internal/**",
        "**/crates/locus-server/**",
        "**/dist-ssr/**",
        "**/site/**",
        // editor / logs
        "**/.vscode/**",
        "**/.idea/**",
        "**/logs/**",
        "**/*.log",
      ],
    },
  },
}));

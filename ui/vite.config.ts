import fs from "node:fs";
import path from "node:path";
import { getLicenseFileText } from "generate-license-file";
import { defineConfig, type PluginOption } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import basicSsl from "@vitejs/plugin-basic-ssl";

declare const process: {
  env: {
    LEAFKVM_SERVER?: string;
    USE_SSL: string;
    ONBOARD_STORAGE_EMULATION: string;
  };
};

export default defineConfig(({ command }) => {
  const { LEAFKVM_SERVER, USE_SSL, ONBOARD_STORAGE_EMULATION } = process.env;
  const useSSL = USE_SSL === "true";
  // Mounting images from the device's own file store; the build leaves
  // its code (devices.$id.mount.storage.tsx) out without it.
  const onboardStorageEmulation = ONBOARD_STORAGE_EMULATION === "true";

  // Dev proxy.
  //
  // The device build addresses the device at `DEVICE_API === ""`
  // (src/ui.config.ts), i.e. `window.location.origin` — the vite dev server —
  // so everything the app talks to has to be proxied from here.
  //
  // leafkvm-server serves the whole protobuf protocol under `/api` and has no
  // CORS layer: `/api/ws` and `/api/rt` are WebSocket upgrades, `/api/auth/*`,
  // `/api/webrtc/{offer,candidate}` and `/api/file/{upload,download}` are plain
  // HTTP. One prefix with `ws: true` covers all of them (this mirrors what
  // test-ui/vite.config.ts did before it was absorbed into ui/).
  //
  //   LEAFKVM_SERVER=http://192.168.1.50:8080 npx vite dev --mode=device
  //
  // `./dev_device.sh <ip|url>` sets it for you; it also works against a PC
  // build of the daemon (`cargo run -p leafkvm-server --no-default-features`,
  // default http://localhost:8080).

  const devProxy: Record<string, string | { target: string; changeOrigin: boolean; ws: boolean }> =
    {};
  if (LEAFKVM_SERVER) {
    devProxy["/api"] = { target: LEAFKVM_SERVER, changeOrigin: true, ws: true };
  }

  let resolvedOutDir = "../static";
  const thirdPartyLicensesPlugin: PluginOption = {
    name: "third-party-licenses",
    apply: "build",
    configResolved(cfg) {
      resolvedOutDir = cfg.build.outDir;
    },
    async closeBundle() {
      const uiThirdParty = await getLicenseFileText("./package.json");
      const sections = [
        ["LeafKVM Backend & GUI (AGPL-3.0-only)", fs.readFileSync("../crates/LICENSE", "utf8")],
        ["slint-drm (GPL-3.0-only)", fs.readFileSync("../crates/slint-drm/LICENSE", "utf8")],
        ["LeafKVM Web UI (GPL-2.0-only)", fs.readFileSync("./LICENSE", "utf8")],
        ["edid-decode (MIT)", fs.readFileSync("./public/edid-decode/LICENSE", "utf8")],
        // Data the server's keyboard layout tables are generated from
        // (crates/leafkvm-server/src/input/layouts/data.rs).
        [
          "Keyboard layout data: Unicode CLDR (Unicode License Agreement - Data Files and Software)",
          fs.readFileSync("../crates/leafkvm-server/src/input/layouts/LICENSE-CLDR.txt", "utf8"),
        ],
        [
          "Keyboard layout data: xkeyboard-config (MIT/X11)",
          fs.readFileSync(
            "../crates/leafkvm-server/src/input/layouts/LICENSE-xkeyboard-config.txt",
            "utf8",
          ),
        ],
        [
          "Keyboard layout data: libX11 Compose tables (MIT/X11)",
          fs.readFileSync("../crates/leafkvm-server/src/input/layouts/LICENSE-libX11.txt", "utf8"),
        ],
        ["Web UI Third-Party Dependencies", uiThirdParty],
      ];
      const header =
        "LeafKVM Open-Source Licenses\nSource: https://github.com/leafkvm/controller\n";
      const body = sections
        .map(
          ([title, content]) =>
            `\n${"=".repeat(80)}\n${title}\n${"=".repeat(80)}\n\n${content.trim()}\n`,
        )
        .join("");
      fs.writeFileSync(path.resolve(resolvedOutDir, "LICENSES.txt"), header + body, "utf8");
    },
  };

  const plugins: PluginOption[] = [tailwindcss(), react(), thirdPartyLicensesPlugin];
  if (useSSL) {
    plugins.push(basicSsl());
  }

  return {
    plugins,
    define: {
      ONBOARD_STORAGE_EMULATION_ENABLED: JSON.stringify(onboardStorageEmulation),
    },
    // vite 8 resolves tsconfig `paths` natively (replaces vite-tsconfig-paths).
    resolve: {
      tsconfigPaths: true,
    },
    assetsInclude: ["**/*.woff2"],
    build: {
      outDir: "../static",
      rollupOptions: {
        // vite 8 bundles with rolldown/oxc, which ignores `esbuild.pure`;
        // marking console.debug pure lets DCE drop it from release builds.
        treeshake: command === "build" ? { manualPureFunctions: ["console.debug"] } : undefined,
        output: {
          codeSplitting: {
            // Download the whole app, but cache third-party code separately.
            groups: [
              { name: "vendor", test: /node_modules/, priority: 20 },
              { name: "app", test: /./, priority: 10 },
            ],
          },
          assetFileNames: "assets/immutable/[name]-[hash][extname]",
          chunkFileNames: "assets/immutable/[name]-[hash].js",
          entryFileNames: "assets/immutable/[name]-[hash].js",
        },
      },
    },
    server: {
      host: "0.0.0.0",
      https: useSSL,
      proxy: Object.keys(devProxy).length > 0 ? devProxy : undefined,
    },
    base: command === "build" ? "/static" : "/",
  };
});

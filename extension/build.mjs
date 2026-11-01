// Builds dist/: one file per entry, nothing loaded at run time. VERSION is the only place the version is written.
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const here = dirname(fileURLToPath(import.meta.url));
const dist = join(here, "dist");
mkdirSync(dist, { recursive: true });

await build({
  entryPoints: ["worker", "page", "profile", "perm"].map((n) => join(here, "core", `${n}.ts`)),
  outdir: dist,
  bundle: true,
  minify: true,
  format: "iife",
  target: "chrome116",
  legalComments: "none",
});

const manifest = JSON.parse(readFileSync(join(here, "manifest.json"), "utf8"));
// Chrome refuses an all-zero version, which is what an unreleased tree has.
const version = readFileSync(join(here, "..", "VERSION"), "utf8").trim();
manifest.version = version === "0.0.0" ? "0.0.0.1" : version;
writeFileSync(join(dist, "manifest.json"), JSON.stringify(manifest));
for (const page of ["profile.html", "perm.html"]) copyFileSync(join(here, "core", page), join(dist, page));

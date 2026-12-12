// Copies the latin variable-font files out of the @fontsource packages into
// src/fonts so the bundle carries only what it needs (~90 KB instead of ~700 KB
// of cyrillic/greek/vietnamese subsets).
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const ui = join(here, "..");
const out = join(ui, "src", "fonts");
mkdirSync(out, { recursive: true });

const files = [
  ["@fontsource-variable/inter/files/inter-latin-wght-normal.woff2", "inter-latin-wght-normal.woff2"],
  ["@fontsource-variable/jetbrains-mono/files/jetbrains-mono-latin-wght-normal.woff2", "jetbrains-mono-latin-wght-normal.woff2"],
];

for (const [from, to] of files) {
  const src = join(ui, "node_modules", ...from.split("/"));
  copyFileSync(src, join(out, to));
  console.log(`copied ${to}`);
}

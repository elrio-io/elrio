// Generates src/api/types.ts from schema/api.schema.json, which elrio
// generates from its Rust types (ARCHITECTURE.md §15). With --check, fails
// if the committed file is stale instead of writing it.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "json-schema-to-typescript";

const here = dirname(fileURLToPath(import.meta.url));
const schemaPath = join(here, "../../schema/api.schema.json");
const outPath = join(here, "../src/api/types.ts");

const schema = JSON.parse(readFileSync(schemaPath, "utf8"));
const banner =
  "// Generated from schema/api.schema.json by scripts/gen-types.mjs.\n" +
  "// Do not edit: run `pnpm --filter ui gen:types`.\n";
const generated = await compile(schema, "ApiTypes", {
  bannerComment: banner,
  additionalProperties: false,
  format: true,
});

if (process.argv.includes("--check")) {
  let current = "";
  try {
    current = readFileSync(outPath, "utf8");
  } catch {}
  if (current !== generated) {
    console.error("ui/src/api/types.ts is stale; run `pnpm --filter ui gen:types`");
    process.exit(1);
  }
  console.log("ui/src/api/types.ts is fresh");
} else {
  writeFileSync(outPath, generated);
  console.log(`wrote ${outPath}`);
}

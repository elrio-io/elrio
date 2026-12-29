#!/usr/bin/env node
// Writes the release's template: pnpm run template [out-file]
// (default dist/elrio.template.json), minified to stay well under the
// 51,200 bytes CloudFormation takes inline.
import * as fs from "fs";
import * as path from "path";
import { template } from "../lib/template";

const out = process.argv[2] ?? path.join(__dirname, "../dist/elrio.template.json");
fs.mkdirSync(path.dirname(out), { recursive: true });
fs.writeFileSync(out, JSON.stringify(template()));
console.log(`${out}: ${fs.statSync(out).size} bytes`);

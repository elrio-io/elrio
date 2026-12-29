// Serves ui/dist on 127.0.0.1, answering every page address with
// index.html, for the screenshot tests (playwright.screenshots.config.ts).
// Node's own modules only, so it runs anywhere Playwright does.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join, normalize } from "node:path";

const dist = join(import.meta.dirname, "../dist");
const port = Number(process.argv[2] ?? 4400);
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".svg": "image/svg+xml" };

createServer(async (req, res) => {
  const path = normalize(decodeURIComponent((req.url ?? "/").split("?")[0] ?? "/")).replace(/^(\.\.[/\\])+/, "");
  const file = extname(path) ? join(dist, path) : join(dist, "index.html");
  try {
    const body = await readFile(file);
    res.writeHead(200, { "content-type": types[extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end();
  }
}).listen(port, "127.0.0.1");

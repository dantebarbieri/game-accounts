import { copyFileSync, existsSync } from "node:fs";
const staticDirectory = new URL("../../../server/static/", import.meta.url);
if (existsSync(staticDirectory)) {
  copyFileSync(new URL("../dist/symbol.js", import.meta.url), new URL("symbol.js", staticDirectory));
  copyFileSync(new URL("../dist/errors.js", import.meta.url), new URL("errors.js", staticDirectory));
}

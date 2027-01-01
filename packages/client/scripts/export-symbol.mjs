import { copyFileSync, existsSync } from "node:fs";
const staticDirectory = new URL("../../../server/static/", import.meta.url);
if (existsSync(staticDirectory)) {
  for (const file of ["symbol.js", "errors.js", "replay-share.js", "share-dialog.js", "scorecard-share.js"]) {
    copyFileSync(new URL(`../dist/${file}`, import.meta.url), new URL(file, staticDirectory));
  }
}

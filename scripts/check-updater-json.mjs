// 檢查草稿 release 的 latest.json 是否包含所有平台，且網址與簽章正確。
//
//   node scripts/check-updater-json.mjs <標籤> <owner/name> <資料夾>
//
// 資料夾內要有 latest.json、所有 .sig，以及 assets.txt（release 的檔名，每行一個）；
// 由 .github/workflows/release.yml 以 gh 下載。
// 純函式在 updater-json-lib.mjs，測試在 updater-json-lib.test.mjs。

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { checkUpdaterJson } from "./updater-json-lib.mjs";

const [tag, repository, dir] = process.argv.slice(2);
if (!tag || !repository || !dir) {
  console.error("用法：node scripts/check-updater-json.mjs <標籤> <owner/name> <資料夾>");
  process.exit(1);
}

const read = (name) => readFileSync(join(dir, name), "utf8");
const problems = checkUpdaterJson({
  manifest: JSON.parse(read("latest.json")),
  tag,
  repository,
  assets: read("assets.txt").split(/\r?\n/).filter(Boolean),
  signatures: Object.fromEntries(
    readdirSync(dir)
      .filter((name) => name.endsWith(".sig"))
      .map((name) => [name, read(name)]),
  ),
});

if (problems.length > 0) {
  console.error(problems.map((p) => `  ✘ ${p}`).join("\n"));
  console.error("\nlatest.json 檢查失敗：不要發佈這個草稿。請刪除草稿後重新執行整個流程");
  process.exit(1);
}
console.log("latest.json 檢查通過");

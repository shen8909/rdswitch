// 前端檔案的清單：以 index.html 的 <script> 為準，測試與檢查才不會漏掉新增的檔案。

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");

export const html = read("src/index.html");

/** 依載入順序排列的 script：[{ name, code }]。 */
export const scripts = [...html.matchAll(/<script src="([\w.-]+)"><\/script>/g)].map(([, name]) => ({
  name,
  code: read(`src/${name}`),
}));

/** 像瀏覽器一樣，依序在同一個環境執行全部 script。 */
export function runScripts(ctx) {
  vm.createContext(ctx);
  for (const { name, code } of scripts) vm.runInContext(code, ctx, { filename: name });
}

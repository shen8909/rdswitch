// 編譯 NSIS 安裝程式之後，檢查 hooks.nsh 依賴的範本行為是否仍成立。只讀檔案，不執行安裝程式。
//
//   npm run tauri build -- --debug --bundles nsis --no-sign
//   node scripts/check-nsis.mjs [installer.nsi 的路徑]
//
// 沒有給路徑時讀 src-tauri/target/debug/nsis/x64/installer.nsi。
// 純函式在 nsis-lib.mjs，測試在 nsis-lib.test.mjs。

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkCloseMacro, checkFinishPageMacro, checkHooks, checkInstallerScript } from "./nsis-lib.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const script = process.argv[2] ?? join(root, "src-tauri/target/debug/nsis/x64/installer.nsi");

const localAppData = process.env.LOCALAPPDATA;
if (!localAppData) {
  console.error("缺少環境變數 LOCALAPPDATA，只能在 Windows 執行");
  process.exit(1);
}
// Tauri CLI 下載的 NSIS
const finishPage = join(localAppData, "tauri/NSIS/Contrib/Modern UI 2/Pages/Finish.nsh");

// 範本的巨集，Tauri CLI 產生在 installer.nsi 旁邊
const utils = join(dirname(script), "utils.nsh");
const windows = join(root, "src-tauri/windows");
const closeOverride = join(windows, "close-running-app.nsh");
// hooks.nsh 與它載入的檔案
const scripts = readdirSync(windows).filter((name) => name.endsWith(".nsh"));
const hooks = scripts.map((name) => readFileSync(join(windows, name), "utf8")).join("\n");

const problems = [
  ...checkInstallerScript(readFileSync(script, "utf8")),
  ...checkFinishPageMacro(readFileSync(finishPage, "utf8")),
  ...checkHooks(hooks),
  ...checkCloseMacro(readFileSync(closeOverride, "utf8"), readFileSync(utils, "utf8")),
];

if (problems.length > 0) {
  console.error(problems.map((p) => `  ✘ ${p}`).join("\n"));
  console.error("\nNSIS 檢查失敗：升級 Tauri CLI 後，請依 src-tauri/windows/hooks.nsh 的說明重新核對");
  process.exit(1);
}
console.log("NSIS 檢查通過");

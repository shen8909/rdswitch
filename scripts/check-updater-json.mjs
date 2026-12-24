// 檢查草稿 release 的 latest.json：包含所有平台、網址正確，且更新檔的簽章通過程式內嵌的公鑰。
//
//   node scripts/check-updater-json.mjs <標籤> <owner/name> <資料夾>
//
// 資料夾內是 release 的 latest.json、更新檔與所有 .sig，由 .github/workflows/release.yml 以 gh 下載。
// 簽章以 minisign（官方命令列工具）驗證，要先安裝。
// 純函式在 updater-json-lib.mjs，測試在 updater-json-lib.test.mjs。

import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkUpdaterJson, minisignPublicKey, signedVersion, updateFiles } from "./updater-json-lib.mjs";

const [tag, repository, folder] = process.argv.slice(2);
if (!tag || !repository || !folder) {
  console.error("用法：node scripts/check-updater-json.mjs <標籤> <owner/name> <資料夾>");
  process.exit(1);
}

const dir = resolve(folder);
const read = (name) => readFileSync(join(dir, name), "utf8");
const root = join(dirname(fileURLToPath(import.meta.url)), "..");

/** 以公鑰驗證 files 的簽章，並確認簽章綁定的版本；回傳問題清單。 */
function verifySignatures(files, version) {
  const config = JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"));
  const publicKey = minisignPublicKey(config.plugins.updater.pubkey);
  const temp = mkdtempSync(join(tmpdir(), "rdswitch-verify-"));
  try {
    return files.flatMap((file) => {
      // Tauri 的 .sig 是 minisign 簽章檔再做一次 base64
      const signature = join(temp, "signature");
      writeFileSync(signature, Buffer.from(read(`${file}.sig`), "base64"));
      let comment;
      try {
        // -Q：驗證通過時只輸出受簽章保護的註解
        const args = ["-V", "-Q", "-P", publicKey, "-x", signature, "-m", join(dir, file)];
        comment = execFileSync("minisign", args, { encoding: "utf8" });
      } catch (error) {
        return [`${file} 的簽章驗證失敗：${error.message.trim()}`];
      }
      const signed = signedVersion(comment);
      return signed === version ? [] : [`${file} 簽章綁定的版本是 ${signed}，不是 ${version}`];
    });
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

const manifest = JSON.parse(read("latest.json"));
const names = readdirSync(dir);
const problems = checkUpdaterJson({
  manifest,
  tag,
  repository,
  assets: names,
  signatures: Object.fromEntries(names.filter((n) => n.endsWith(".sig")).map((n) => [n, read(n)])),
});
// 清單正確才驗證簽章：這時檔名都已確認在資料夾內
if (problems.length === 0) {
  problems.push(...verifySignatures(updateFiles(manifest), manifest.version));
}

if (problems.length > 0) {
  console.error(problems.map((p) => `  ✘ ${p}`).join("\n"));
  console.error("\nlatest.json 檢查失敗：不要發佈這個草稿。請刪除草稿後重新執行整個流程");
  process.exit(1);
}
console.log("latest.json 與簽章檢查通過");

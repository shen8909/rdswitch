import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { PLATFORMS, checkUpdaterJson, minisignPublicKey, signedVersion, updateFiles } from "./updater-json-lib.mjs";

const tag = "v0.3.0-rc.1";
const repository = "acme/tool";
const base = `https://github.com/${repository}/releases/download/${tag}/`;

/** 完整且正確的輸入；每次重新建立，測試可以直接修改。 */
function valid() {
  const files = [...new Set(Object.values(PLATFORMS))].map((suffix) => `tool${suffix}`);
  return {
    tag,
    repository,
    manifest: {
      version: "0.3.0-rc.1",
      platforms: Object.fromEntries(
        Object.entries(PLATFORMS).map(([name, suffix]) => [
          name,
          { url: `${base}tool${suffix}`, signature: `sig of tool${suffix}` },
        ]),
      ),
    },
    assets: ["latest.json", ...files, ...files.map((f) => `${f}.sig`)],
    signatures: Object.fromEntries(files.map((f) => [`${f}.sig`, `sig of ${f}\n`])),
  };
}

const failsWith = (input, pattern) => assert.match(checkUpdaterJson(input).join("\n"), pattern);

test("所有平台齊全、網址與簽章正確：通過", () => {
  assert.deepEqual(checkUpdaterJson(valid()), []);
});

test("少了任何一個平台：失敗", () => {
  for (const name of Object.keys(PLATFORMS)) {
    const input = valid();
    delete input.manifest.platforms[name];
    assert.deepEqual(checkUpdaterJson(input), [`缺少平台 ${name}`]);
  }
});

test("沒有 platforms：每個平台都回報", () => {
  const input = valid();
  delete input.manifest.platforms;
  assert.equal(checkUpdaterJson(input).length, Object.keys(PLATFORMS).length);
});

test("版本與標籤不符：失敗", () => {
  const input = valid();
  input.manifest.version = "0.3.0";
  failsWith(input, /version/);
});

test("網址指向別的標籤、儲存庫或檔案類型：失敗", () => {
  for (const url of [
    "https://github.com/acme/tool/releases/download/untagged-abc/tool-setup.exe",
    "https://github.com/other/tool/releases/download/v0.3.0-rc.1/tool-setup.exe",
    `${base}tool.deb`,
  ]) {
    const input = valid();
    input.manifest.platforms["windows-x86_64"].url = url;
    failsWith(input, /windows-x86_64 的網址不正確/);
  }
});

test("更新檔不在 release 裡：失敗", () => {
  const input = valid();
  input.assets = input.assets.filter((name) => name !== "tool.deb");
  failsWith(input, /linux-x86_64-deb 指向的檔案不在/);
});

test("簽章是舊的，或沒有 .sig：失敗", () => {
  const stale = valid();
  stale.manifest.platforms["darwin-aarch64"].signature = "old";
  failsWith(stale, /darwin-aarch64 的簽章/);

  const missing = valid();
  delete missing.signatures["tool.rpm.sig"];
  failsWith(missing, /linux-x86_64-rpm 的簽章/);
});

test("更新檔檔名：每個檔案只列一次", () => {
  assert.deepEqual(updateFiles(valid().manifest).sort(), [
    "tool-setup.exe",
    "tool.AppImage",
    "tool.app.tar.gz",
    "tool.deb",
    "tool.rpm",
  ]);
});

test("公鑰：接受專案實際的設定，拒絕其他內容", () => {
  const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  assert.match(minisignPublicKey(config.plugins.updater.pubkey), /^RW/);
  assert.throws(() => minisignPublicKey(""), /pubkey/);
  assert.throws(() => minisignPublicKey(Buffer.from("comment\n-x").toString("base64")), /pubkey/);
});

test("簽章綁定的版本：只認 version 欄位", () => {
  assert.equal(signedVersion("timestamp:1\tfile:a.exe\tversion:0.3.0-rc.1\n"), "0.3.0-rc.1");
  assert.equal(signedVersion("timestamp:1\tfile:version:9"), null);
});

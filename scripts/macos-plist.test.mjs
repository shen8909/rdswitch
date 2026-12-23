// macOS 的 Info.plist 用途說明：預設文字與四種語言的翻譯都要存在，且會被打包進 App。
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const tauri = join(dirname(fileURLToPath(import.meta.url)), "..", "src-tauri");
const KEY = "NSAppleEventsUsageDescription";
const LOCALES = ["zh-Hant", "en", "zh-Hans", "ja"];

test("Info.plist 有非空白的 Apple 事件用途說明", () => {
  const plist = readFileSync(join(tauri, "Info.plist"), "utf8");
  assert.match(plist, new RegExp(`<key>${KEY}</key>\\s*<string>[^<]*\\S[^<]*</string>`));
});

test("四種語言都有翻譯，並由 bundle.macOS.files 打包到 Resources", () => {
  const { files } = JSON.parse(readFileSync(join(tauri, "tauri.conf.json"), "utf8")).bundle.macOS;
  for (const locale of LOCALES) {
    const source = files[`Resources/${locale}.lproj/InfoPlist.strings`];
    assert.ok(source, `沒有打包 ${locale}`);
    assert.ok(existsSync(join(tauri, source)), `找不到 ${source}`);
    assert.match(readFileSync(join(tauri, source), "utf8"), new RegExp(`^"${KEY}" = "[^"\\n]+";\\n$`));
  }
  assert.equal(Object.keys(files).length, LOCALES.length);
});

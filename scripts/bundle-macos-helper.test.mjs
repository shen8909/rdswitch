// macOS root 小工具要跟著 App 一起打包，通用版還要先合併兩個架構。
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { mergePlan } from "./bundle-macos-helper.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");

test("macOS 的設定會建置小工具並執行合併腳本", () => {
  const { build } = JSON.parse(read("src-tauri/tauri.macos.conf.json"));
  const cargo = read("src-tauri/Cargo.toml");
  assert.deepEqual(build.features, ["macos-helper"]);
  assert.match(cargo, /\[\[bin\]\]\nname = "rdswitch-helper"\npath = "helper\/main\.rs"\nrequired-features = \["macos-helper"\]/);
  const [program, script] = build.beforeBundleCommand.split(" ");
  assert.equal(program, "node");
  assert.ok(existsSync(join(root, script)));
  // 其他平台不可建置它
  assert.equal(JSON.parse(read("src-tauri/tauri.conf.json")).build.features, undefined);
});

test("只有通用版需要合併", () => {
  assert.equal(mergePlan({}, "/p"), null);
  assert.equal(mergePlan({ TAURI_ENV_TARGET_TRIPLE: "aarch64-apple-darwin" }, "/p"), null);
});

test("依建置設定與 CARGO_TARGET_DIR 找到檔案", () => {
  const universal = { TAURI_ENV_TARGET_TRIPLE: "universal-apple-darwin" };
  assert.deepEqual(mergePlan(universal, join(root, "p")), {
    output: join(root, "p", "target", "universal-apple-darwin", "release", "rdswitch-helper"),
    inputs: ["aarch64", "x86_64"].map((arch) => join(root, "p", "target", `${arch}-apple-darwin`, "release", "rdswitch-helper")),
  });
  const custom = mergePlan({ ...universal, TAURI_ENV_DEBUG: "true", CARGO_TARGET_DIR: join(root, "t") }, join(root, "p"));
  assert.equal(custom.output, join(root, "t", "universal-apple-darwin", "debug", "rdswitch-helper"));
});

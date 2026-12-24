// 打包 macOS 通用版（universal）之前，把 root 小工具的兩個架構合併成一個執行檔。
//
// Tauri 會把 rdswitch-helper 一起放進 App，但建置通用版時只合併主程式。
// 由 src-tauri/tauri.macos.conf.json 的 beforeBundleCommand 執行；只建置單一架構時不需要做任何事。

import { spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HELPER = "rdswitch-helper";
const UNIVERSAL = "universal-apple-darwin";
const TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin"];

/** 要合併的檔案與輸出位置；不是通用版時為 null。`env` 由 Tauri 設定。 */
export function mergePlan(env, tauriDir) {
  if (env.TAURI_ENV_TARGET_TRIPLE !== UNIVERSAL) return null;
  const target = env.CARGO_TARGET_DIR ? resolve(tauriDir, env.CARGO_TARGET_DIR) : join(tauriDir, "target");
  const profile = env.TAURI_ENV_DEBUG === "true" ? "debug" : "release";
  const at = (triple) => join(target, triple, profile, HELPER);
  return { output: at(UNIVERSAL), inputs: TARGETS.map(at) };
}

function lipo(args) {
  const { status, error } = spawnSync("/usr/bin/lipo", args, { stdio: "inherit" });
  if (error) throw error;
  if (status !== 0) throw new Error(`lipo 失敗（${status}）：${args.join(" ")}`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const plan = mergePlan(process.env, join(dirname(fileURLToPath(import.meta.url)), "..", "src-tauri"));
  if (plan) {
    lipo(["-create", "-output", plan.output, ...plan.inputs]);
    lipo([plan.output, "-verify_arch", "arm64", "x86_64"]);
    console.log(`已合併 ${plan.output}`);
  }
}

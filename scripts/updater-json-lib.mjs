// 檢查 release 的 latest.json（應用程式內更新的清單）是否完整的純函式。
// latest.json 由 tauri-action 在每個平台的作業中下載、合併再上傳；缺少平台或簽章對不上時
// 上傳照樣成功，要等使用者更新失敗才會發現，所以發佈流程的最後另外檢查。

/** 必須出現的平台，以及各自更新檔的檔名結尾。 */
export const PLATFORMS = {
  "windows-x86_64": "-setup.exe",
  "windows-x86_64-nsis": "-setup.exe",
  "linux-x86_64": ".AppImage",
  "linux-x86_64-appimage": ".AppImage",
  "linux-x86_64-deb": ".deb",
  "linux-x86_64-rpm": ".rpm",
  "darwin-x86_64": ".app.tar.gz",
  "darwin-x86_64-app": ".app.tar.gz",
  "darwin-aarch64": ".app.tar.gz",
  "darwin-aarch64-app": ".app.tar.gz",
};

/**
 * @param manifest latest.json 解析後的內容
 * @param tag 標籤，例如 v0.3.0-rc.1
 * @param repository owner/name
 * @param assets release 上所有檔案的名稱
 * @param signatures 檔名（含 .sig）對應的內容
 * @returns 問題清單，空陣列代表通過
 */
export function checkUpdaterJson({ manifest, tag, repository, assets, signatures }) {
  const problems = [];
  const version = tag.replace(/^v/, "");
  if (manifest?.version !== version) {
    problems.push(`version 是 ${manifest?.version}，與標籤 ${tag} 不符`);
  }

  const platforms = manifest?.platforms ?? {};
  const base = `https://github.com/${repository}/releases/download/${encodeURIComponent(tag)}/`;
  for (const [name, suffix] of Object.entries(PLATFORMS)) {
    const entry = platforms[name];
    if (!entry) {
      problems.push(`缺少平台 ${name}`);
      continue;
    }
    const url = String(entry.url);
    const file = url.startsWith(base) ? url.slice(base.length) : null;
    if (file === null || !file.endsWith(suffix)) {
      problems.push(`${name} 的網址不正確：${url}`);
      continue;
    }
    if (!assets.includes(file)) {
      problems.push(`${name} 指向的檔案不在 release 裡：${file}`);
    }
    // 重跑 macOS 作業時，tauri-action 會換掉更新檔，卻保留 latest.json 裡舊的簽章
    const signature = signatures[`${file}.sig`]?.trim();
    if (!signature || String(entry.signature).trim() !== signature) {
      problems.push(`${name} 的簽章與 ${file}.sig 不符`);
    }
  }
  return problems;
}

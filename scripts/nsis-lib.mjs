// 檢查 Tauri 產生的 installer.nsi 是否仍符合 src-tauri/windows/hooks.nsh 依賴的範本行為。
// 這些行為改變時 makensis 照樣編譯成功，安裝程式卻會退回範本的啟動方式，所以要另外檢查。

/** 去掉空行與整行註解，只留下前後沒有空白的指令。 */
function statements(text) {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line !== "" && !line.startsWith(";") && !line.startsWith("#"));
}

/** 取出 start 到 end 之間的指令；找不到時回傳 null。 */
function block(lines, start, end) {
  const from = lines.findIndex((line) => start.test(line));
  if (from === -1) return null;
  const to = lines.findIndex((line, i) => i > from && line === end);
  return to === -1 ? null : lines.slice(from + 1, to);
}

const indexesOf = (lines, pattern) => lines.flatMap((line, i) => (pattern.test(line) ? [i] : []));

/** 回傳問題清單，空陣列代表通過。 */
export function checkInstallerScript(text) {
  const lines = statements(text);
  const problems = [];

  const mui = indexesOf(lines, /^!include\s+"?MUI2\.nsh"?$/);
  const hooks = indexesOf(lines, /^!include\s+".*[\\/]hooks\.nsh"$/);
  const page = indexesOf(lines, /^!insertmacro\s+MUI_PAGE_FINISH$/);
  if (mui.length !== 1 || hooks.length !== 1 || page.length !== 1 || !(mui[0] < hooks[0] && hooks[0] < page[0])) {
    problems.push("MUI2.nsh、hooks.nsh、MUI_PAGE_FINISH 必須各出現一次且依此順序，否則完成頁的覆寫不會生效");
  }

  const install = block(lines, /^Section\s+Install$/, "SectionEnd");
  if (!install?.includes("!insertmacro NSIS_HOOK_POSTINSTALL")) {
    problems.push("Section Install 沒有插入 NSIS_HOOK_POSTINSTALL");
  }

  if (!lines.includes("Var PassiveMode")) {
    problems.push("範本沒有宣告 PassiveMode 變數，掛鉤無法判斷被動更新");
  }

  // 掛鉤靠清空 $CMDLINE 讓 .onInstSuccess 找不到 /R，範本的啟動必須排在這個判斷之後
  const success = block(lines, /^Function\s+\.onInstSuccess$/, "FunctionEnd") ?? [];
  const restartFlag = success.findIndex((line) => line.startsWith('${GetOptions} $CMDLINE "/R"'));
  const successRuns = indexesOf(success, /RunAsUser/);
  if (restartFlag === -1 || successRuns.length !== 1 || successRuns[0] < restartFlag) {
    problems.push(".onInstSuccess 不再只依 $CMDLINE 的 /R 重新啟動程式");
  }

  // 範本啟動本程式的地方只能是已被取代的兩處
  const finishRun = block(lines, /^Function\s+RunMainBinary$/, "FunctionEnd") ?? [];
  const launch = /RunAsUser|ShellExecAsUser|^ExecShell(Wait)?\b.*MAINBINARYNAME/;
  const known = indexesOf(finishRun, launch).length + indexesOf(success, launch).length;
  if (indexesOf(lines, launch).length !== known) {
    problems.push("範本出現了掛鉤沒有取代的程式啟動方式");
  }
  if (lines.some((line) => /^Call\s+RunMainBinary$/.test(line))) {
    problems.push("範本直接呼叫 RunMainBinary，不經過被取代的完成頁");
  }

  return [...problems, ...checkWebview2(lines, page[0] ?? Infinity)];
}

// 範本判斷 WebView2 是否已安裝的指令；掛鉤用同樣的條件搶先安裝，範本才會略過自己的 %TEMP% 流程
const WEBVIEW2_DETECTION = [
  "${If} ${RunningX64}",
  'ReadRegStr $4 HKLM "SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\${WEBVIEW2APPGUID}" "pv"',
  "${Else}",
  'ReadRegStr $4 HKLM "SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${WEBVIEW2APPGUID}" "pv"',
  "${EndIf}",
  '${If} $4 == ""',
  'ReadRegStr $4 HKCU "SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\${WEBVIEW2APPGUID}" "pv"',
  "${EndIf}",
  '${If} $4 == ""',
  "${If} $UpdateMode <> 1",
];

function checkWebview2(lines, finishPage) {
  const problems = [];

  if (!lines.includes('!define INSTALLWEBVIEW2MODE "embedBootstrapper"')) {
    problems.push("webviewInstallMode 不是 embedBootstrapper：會以明文 HTTP 下載 WebView2 安裝程式並以系統管理員權限執行");
  }

  const sections = indexesOf(lines, /^Section\b/);
  const webview2 = lines.indexOf("Section WebView2");
  if (webview2 === -1 || sections[0] !== webview2 || webview2 < finishPage) {
    problems.push("Section WebView2 必須是範本的第一個區段且在完成頁之後，否則掛鉤不會先安裝 WebView2");
  }

  const body = block(lines, /^Section WebView2$/, "SectionEnd") ?? [];
  if (WEBVIEW2_DETECTION.some((line, i) => body[i] !== line)) {
    problems.push("範本判斷 WebView2 是否已安裝的方式已改變，hooks.nsh 要同步更新");
  }

  const temp = /\$\{?TEMP\b/;
  if (indexesOf(lines, temp).length !== indexesOf(body, temp).length) {
    problems.push("範本在 Section WebView2 以外使用 $TEMP，要確認是否會以系統管理員權限執行其中的檔案");
  }

  return problems;
}

// hooks.nsh 以同樣的內容覆寫 MUI2 的 MUI_PAGE_FINISH，MUI2 改了就要跟著改
const FINISH_PAGE_MACRO = [
  "!verbose push",
  "!verbose ${MUI_VERBOSE}",
  "!insertmacro MUI_PAGE_INIT",
  "!insertmacro MUI_PAGEDECLARATION_FINISH",
  "!verbose pop",
];

/** 檢查 MUI2 的 Finish.nsh；回傳問題清單。 */
export function checkFinishPageMacro(text) {
  const body = block(statements(text), /^!macro\s+MUI_PAGE_FINISH$/, "!macroend");
  return body?.join("\n") === FINISH_PAGE_MACRO.join("\n")
    ? []
    : ["MUI2 的 MUI_PAGE_FINISH 內容已改變，hooks.nsh 的覆寫要同步更新"];
}

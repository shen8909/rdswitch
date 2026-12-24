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

  const uninstall = block(lines, /^Section\s+Uninstall$/, "SectionEnd");
  if (!uninstall?.includes("!insertmacro NSIS_HOOK_POSTUNINSTALL") || !lines.includes("Var UpdateMode")) {
    problems.push("Section Uninstall 沒有插入 NSIS_HOOK_POSTUNINSTALL，或沒有宣告 UpdateMode 變數");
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

  return [...problems, ...checkClosing(lines, install, uninstall), ...checkWebview2(lines, page[0] ?? Infinity)];
}

// 掛鉤要先取得操作鎖，範本才可以強制關閉執行中的程式，否則會中斷別人的切換
function checkClosing(lines, install, uninstall) {
  const problems = [];
  const closing = /^!insertmacro\s+CheckIfAppIsRunning\b|RmShutdown|KillProcess/;
  const sections = [
    ["Section Install", install ?? [], "!insertmacro NSIS_HOOK_PREINSTALL"],
    ["Section Uninstall", uninstall ?? [], "!insertmacro NSIS_HOOK_PREUNINSTALL"],
  ];
  for (const [name, body, hook] of sections) {
    const hooked = body.indexOf(hook);
    const closes = body.findIndex((line) => closing.test(line));
    if (hooked === -1 || closes === -1 || closes < hooked) {
      problems.push(`${name} 必須先插入 ${hook.split(" ")[1]}，才以 CheckIfAppIsRunning 關閉執行中的程式`);
    }
  }
  const known = sections.reduce((sum, [, body]) => sum + indexesOf(body, closing).length, 0);
  if (indexesOf(lines, closing).length !== known) {
    problems.push("範本在兩個區段以外關閉執行中的程式，不受操作鎖保護");
  }
  return problems;
}

// 掛鉤停用範本的 Section WebView2（以「自己的下一個區段」定位），改由受保護的位置安裝
function checkWebview2(lines, finishPage) {
  const problems = [];

  if (!lines.includes('!define INSTALLWEBVIEW2MODE "embedBootstrapper"')) {
    problems.push("webviewInstallMode 不是 embedBootstrapper：會以明文 HTTP 下載 WebView2 安裝程式並以系統管理員權限執行");
  }

  const sections = indexesOf(lines, /^Section(Group)?\b/);
  const webview2 = lines.indexOf("Section WebView2");
  if (webview2 === -1 || sections[0] !== webview2 || webview2 < finishPage) {
    problems.push("Section WebView2 必須是範本的第一個區段且在完成頁之後，否則掛鉤無法停用它");
  }

  if (!lines.includes("Var UpdateMode")) {
    problems.push("範本沒有宣告 UpdateMode 變數，掛鉤無法判斷更新");
  }

  const body = block(lines, /^Section WebView2$/, "SectionEnd") ?? [];
  const temp = /\$\{?TEMP\b/;
  if (indexesOf(lines, temp).length !== indexesOf(body, temp).length) {
    problems.push("範本在 Section WebView2 以外使用 $TEMP，要確認是否會以系統管理員權限執行其中的檔案");
  }

  return problems;
}

const RELEASE = "!insertmacro RDSWITCH_RELEASE_LOCK";
const closeMacro = (text) => block(statements(text), /^!macro\s+CheckIfAppIsRunning\b/, "!macroend") ?? [];

/**
 * 檢查 close-running-app.nsh 的覆寫：除了釋放操作鎖，內容要與範本的 utils.nsh 相同，
 * 而且每次中止之前都已釋放。回傳問題清單。
 */
export function checkCloseMacro(override, template) {
  const own = closeMacro(override);
  const original = closeMacro(template);
  const problems = [];
  if (original.length === 0 || own.filter((line) => line !== RELEASE).join("\n") !== original.join("\n")) {
    problems.push("範本的 CheckIfAppIsRunning 內容已改變，close-running-app.nsh 的覆寫要同步更新");
  }
  if (own.some((line, i) => /\bAbort\b/.test(line) && own[i - 1] !== RELEASE)) {
    problems.push("close-running-app.nsh 有 Abort 之前沒有釋放操作鎖");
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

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

// 範本「刪除應用程式資料」的內容。hooks.nsh 的 NSIS_HOOK_PREUNINSTALL 讓範本略過它，並自己清除其中的登錄
const REGISTRY_CLEANUP = [
  'DeleteRegKey SHCTX "${MANUPRODUCTKEY}"',
  'DeleteRegKey /ifempty SHCTX "${MANUKEY}"',
  'DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"',
  'DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"',
  'DeleteRegKey /ifempty HKCU "${MANUKEY}"',
];
const APP_DATA_CLEANUP = [
  "${If} $DeleteAppDataCheckboxState = 1",
  "${AndIf} $UpdateMode <> 1",
  ...REGISTRY_CLEANUP,
  "SetShellVarContext current",
  'RmDir /r "$APPDATA\\${BUNDLEID}"',
  'RmDir /r "$LOCALAPPDATA\\${BUNDLEID}"',
  "${EndIf}",
];
// 會進入 junction，刪除連結指向的內容
const RECURSIVE_DELETE = /^RMDir\s+(\/REBOOTOK\s+)?\/r\b/i;

const includesAll = (lines, expected) => lines.join("\n").includes(expected.join("\n"));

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

  return [...problems, ...checkUninstall(lines), ...checkWebview2(lines, page[0] ?? Infinity)];
}

// 解除安裝時由掛鉤移除 WebView2 的資料夾（需要還沒刪除的執行檔）與操作鎖，更新時則保留
function checkUninstall(lines) {
  const problems = [];
  const uninstall = block(lines, /^Section\s+Uninstall$/, "SectionEnd") ?? [];

  const before = uninstall.indexOf("!insertmacro NSIS_HOOK_PREUNINSTALL");
  // 掛鉤以同樣的方式結束本程式
  const closed = uninstall.indexOf('!insertmacro CheckIfAppIsRunning "$INSTDIR\\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"');
  const deleted = uninstall.indexOf('Delete "$INSTDIR\\${MAINBINARYNAME}.exe"');
  const after = uninstall.indexOf("!insertmacro NSIS_HOOK_POSTUNINSTALL");
  if (before === -1 || !(before < closed && closed < deleted && deleted < after) || !lines.includes("Var UpdateMode")) {
    problems.push("Section Uninstall 的順序不是 NSIS_HOOK_PREUNINSTALL、結束本程式、刪除執行檔、NSIS_HOOK_POSTUNINSTALL，或沒有 UpdateMode 變數");
  }

  if (!lines.includes('WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR')) {
    problems.push("範本沒有把安裝位置寫入登錄，掛鉤無法確認要執行的程式，不會移除資料");
  }

  if (!lines.includes("Var DeleteAppDataCheckboxState") || !includesAll(uninstall.slice(before + 1), APP_DATA_CLEANUP)) {
    problems.push("範本「刪除應用程式資料」的內容已改變，hooks.nsh 的 NSIS_HOOK_PREUNINSTALL 要同步更新");
  }
  const skipped = indexesOf(APP_DATA_CLEANUP, RECURSIVE_DELETE).length;
  if (indexesOf(lines, RECURSIVE_DELETE).length !== skipped) {
    problems.push("範本在別處使用 RMDir /r：它會進入 junction，要確認一般使用者不能更改那個資料夾");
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

  const body = block(lines, /^Section WebView2$/, "SectionEnd") ?? [];
  const temp = /\$\{?TEMP\b/;
  if (indexesOf(lines, temp).length !== indexesOf(body, temp).length) {
    problems.push("範本在 Section WebView2 以外使用 $TEMP，要確認是否會以系統管理員權限執行其中的檔案");
  }

  return problems;
}

/** 檢查 hooks.nsh 與程式啟動時的要求一致（src-tauri/src/platform/winwebview.rs）；回傳問題清單。 */
export function checkHooks(text) {
  const lines = statements(text);
  const problems = [];

  // 只能刪除，不能讀取
  if (lines.some((line) => /\b(HKCU|HKEY_CURRENT_USER|SHCTX|SHELL_CONTEXT)\b/.test(line) && !/^DeleteReg(Key|Value)\b/.test(line))) {
    problems.push("hooks.nsh 讀取了使用者的登錄：個人版 WebView2 不可沿用，程式會拒絕啟動");
  }
  const read = block(lines, /^!macro\s+RDSWITCH_READ_WEBVIEW2$/, "!macroend") ?? [];
  const compare = '${VersionCompare} "$R9" "${RDSWITCH_MIN_WEBVIEW2}.0.0.0" $R8';
  if (!lines.some((line) => /^!define\s+RDSWITCH_MIN_WEBVIEW2\s+\d+$/.test(line)) || !read.includes(compare)) {
    problems.push("hooks.nsh 沒有檢查全機版 WebView2 的最低版本：版本太舊時程式會拒絕啟動");
  }
  const webview2 = block(lines, /^!macro\s+RDSWITCH_SECTION_WEBVIEW2$/, "!macroend") ?? [];
  // 先更新，仍不足再安裝；每次之後都要再讀一次，以登錄的結果決定
  const READ = "!insertmacro RDSWITCH_READ_WEBVIEW2";
  const retry = [
    "!insertmacro RDSWITCH_UPDATE_WEBVIEW2",
    READ,
    "${EndIf}",
    "${EndIf}",
    "${If} $R8 = 0",
    "!insertmacro RDSWITCH_INSTALL_WEBVIEW2",
    READ,
    "${EndIf}",
    "${If} $R8 = 1",
  ];
  const abort = webview2.lastIndexOf('Abort "$(webview2AbortError)"');
  if (!includesAll(webview2, retry) || abort < webview2.lastIndexOf(READ)) {
    problems.push("hooks.nsh 沒有可用的全機版 WebView2 時沒有再試安裝或中止");
  }
  if (webview2.some((line) => line.includes("$UpdateMode"))) {
    problems.push("hooks.nsh 在更新時的處理不同：更新後的程式同樣需要全機版 WebView2");
  }

  if (lines.some((line) => RECURSIVE_DELETE.test(line))) {
    problems.push("hooks.nsh 使用了 RMDir /r：它會進入 junction，刪除連結指向的內容");
  }
  const uninstall = block(lines, /^!macro\s+NSIS_HOOK_PREUNINSTALL$/, "!macroend") ?? [];
  const skip = ["${If} $DeleteAppDataCheckboxState = 1", "StrCpy $DeleteAppDataCheckboxState 0", ...REGISTRY_CLEANUP];
  if (uninstall[0] !== "${If} $UpdateMode <> 1" || !includesAll(uninstall, skip)) {
    problems.push("hooks.nsh 沒有讓範本略過「刪除應用程式資料」：範本的 RMDir /r 會進入 junction");
  }
  const run = uninstall.findIndex((line) => line.startsWith("ExecWait "));
  if (uninstall[run - 2] !== "${If} $R8 == $INSTDIR") {
    problems.push("hooks.nsh 沒有確認 $INSTDIR 是登錄的安裝位置就執行其中的程式");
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

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { checkCloseMacro, checkFinishPageMacro, checkInstallerScript } from "./nsis-lib.mjs";

// 照 Tauri 2.12.6 產生的 installer.nsi 節錄
const template = String.raw`!include MUI2.nsh
!include "D:\repo\src-tauri\windows\hooks.nsh"
!define INSTALLWEBVIEW2MODE "embedBootstrapper"
Var PassiveMode
Var UpdateMode
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!insertmacro MUI_PAGE_FINISH
Function RunMainBinary
  nsis_tauri_utils::RunAsUser "$INSTDIR\app.exe" ""
FunctionEnd
Section WebView2
  StrCpy $6 "$TEMP\MicrosoftEdgeWebview2Setup.exe"
  ExecWait "$6 /install" $1
SectionEnd
Section Install
  !insertmacro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\app.exe" "app"
  !insertmacro NSIS_HOOK_POSTINSTALL
SectionEnd
Section Uninstall
  !insertmacro NSIS_HOOK_PREUNINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\app.exe" "app"
  !insertmacro NSIS_HOOK_POSTUNINSTALL
SectionEnd
Function .onInstSuccess
  ${"$"}{GetOptions} $CMDLINE "/R" $R0
  nsis_tauri_utils::RunAsUser "$INSTDIR\app.exe" "$R0"
FunctionEnd
`;

const failsWith = (text, pattern) => assert.match(checkInstallerScript(text).join("\n"), pattern);

test("目前的範本：通過（CRLF 也一樣）", () => {
  assert.deepEqual(checkInstallerScript(template), []);
  assert.deepEqual(checkInstallerScript(template.replaceAll("\n", "\r\n")), []);
});

test("完成頁改用別的方式建立，或 hooks.nsh 太晚載入：失敗", () => {
  failsWith(template.replace("!insertmacro MUI_PAGE_FINISH", "!insertmacro OTHER_PAGE"), /完成頁/);
  const hooks = String.raw`!include "D:\repo\src-tauri\windows\hooks.nsh"`;
  failsWith(template.replace(`${hooks}\n`, "") + hooks, /完成頁/);
});

test("安裝後掛鉤沒有插入，或只剩註解：失敗", () => {
  failsWith(template.replace("  !insertmacro NSIS_HOOK_POSTINSTALL", "  ; !insertmacro NSIS_HOOK_POSTINSTALL"), /NSIS_HOOK_POSTINSTALL/);
});

test("解除安裝後掛鉤沒有插入，或 UpdateMode 改名：失敗", () => {
  failsWith(template.replace("  !insertmacro NSIS_HOOK_POSTUNINSTALL\n", ""), /POSTUNINSTALL/);
  failsWith(template.replace("Var UpdateMode", "Var Updating"), /UpdateMode/);
});

test("關閉執行中的程式之前沒有取得操作鎖：失敗", () => {
  const closing = '  !insertmacro CheckIfAppIsRunning "$INSTDIR\\app.exe" "app"\n';
  for (const [name, section] of [["PREINSTALL", "Section Install"], ["PREUNINSTALL", "Section Uninstall"]]) {
    const hook = `  !insertmacro NSIS_HOOK_${name}\n`;
    failsWith(template.replace(hook, ""), new RegExp(`${section} 必須先`));
    failsWith(template.replace(hook + closing, closing + hook), new RegExp(`${section} 必須先`));
  }
  failsWith(`${template}Function Extra\n${closing}FunctionEnd\n`, /不受操作鎖保護/);
});

test("PassiveMode 改名：失敗", () => {
  failsWith(template.replace("Var PassiveMode", "Var Passive"), /PassiveMode/);
});

test("範本不看 /R 就重新啟動：失敗", () => {
  failsWith(template.replace('$CMDLINE "/R"', '$CMDLINE "/RESTART"'), /onInstSuccess/);
});

test("範本多了別的啟動點：失敗", () => {
  failsWith(`${template}Function .onGUIEnd\n  nsis_tauri_utils::RunAsUser "x" ""\nFunctionEnd\n`, /沒有取代/);
  failsWith(`${template}Function Extra\n  Call RunMainBinary\nFunctionEnd\n`, /RunMainBinary/);
});

test("WebView2 安裝程式不是內嵌的：失敗", () => {
  failsWith(template.replace("embedBootstrapper", "downloadBootstrapper"), /明文 HTTP/);
});

test("UpdateMode 改名：失敗", () => {
  failsWith(template.replace("Var UpdateMode", "Var Updating"), /UpdateMode/);
});

test("WebView2 區段不是第一個，或排在完成頁之前：失敗", () => {
  failsWith(template.replace("Section WebView2", "Section Early\nSectionEnd\nSection WebView2"), /第一個區段/);
  failsWith(template.replace("Section WebView2", "SectionGroup Early\nSection WebView2"), /第一個區段/);
  const page = "!insertmacro MUI_PAGE_FINISH\n";
  failsWith(template.replace(page, "") + page, /第一個區段/);
});

test("範本在別處使用 $TEMP：失敗", () => {
  failsWith(`${template}Function Extra\n  Exec "$TEMP\\x.exe"\nFunctionEnd\n`, /以外使用 \$TEMP/);
});

test("覆寫的 CheckIfAppIsRunning：只比範本多了中止前釋放鎖", () => {
  const override = readFileSync(new URL("../src-tauri/windows/close-running-app.nsh", import.meta.url), "utf8");
  const release = /^ *!insertmacro RDSWITCH_RELEASE_LOCK\n/gm;
  const original = override.replace(release, "");
  assert.equal(override.match(release).length, 3);
  assert.deepEqual(checkCloseMacro(override, original.replaceAll("\n", "\r\n")), []);

  const failsWith = (own, template, pattern) => assert.match(checkCloseMacro(own, template).join("\n"), pattern);
  failsWith(override, original.replace("RmForceShutdown", "RmShutdownOnlyRegistered"), /內容已改變/);
  failsWith(override, "", /內容已改變/);
  failsWith(override.replace(release, ""), original, /沒有釋放/);
  failsWith(original, original, /沒有釋放/);
});

test("MUI_PAGE_FINISH 的內容：相同才通過", () => {
  const macro = [
    "!macro MUI_PAGE_FINISH",
    "",
    "  !verbose push",
    "  !verbose ${MUI_VERBOSE}",
    "  !insertmacro MUI_PAGE_INIT",
    "  !insertmacro MUI_PAGEDECLARATION_FINISH",
    "  !verbose pop",
    "!macroend",
  ].join("\r\n");
  assert.deepEqual(checkFinishPageMacro(macro), []);
  assert.equal(checkFinishPageMacro(macro.replace("MUI_PAGE_INIT", "MUI_PAGE_SETUP")).length, 1);
  assert.equal(checkFinishPageMacro("").length, 1);
});

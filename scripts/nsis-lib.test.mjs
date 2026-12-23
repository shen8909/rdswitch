import assert from "node:assert/strict";
import { test } from "node:test";
import { checkFinishPageMacro, checkInstallerScript } from "./nsis-lib.mjs";

// 照 Tauri 2.12.6 產生的 installer.nsi 節錄
const template = String.raw`!include MUI2.nsh
!include "D:\repo\src-tauri\windows\hooks.nsh"
!define INSTALLWEBVIEW2MODE "embedBootstrapper"
Var PassiveMode
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!insertmacro MUI_PAGE_FINISH
Function RunMainBinary
  nsis_tauri_utils::RunAsUser "$INSTDIR\app.exe" ""
FunctionEnd
Section WebView2
  ; Check if Webview2 is already installed and skip this section
  ${"$"}{If} ${"$"}{RunningX64}
    ReadRegStr $4 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${"$"}{Else}
    ReadRegStr $4 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${"$"}{EndIf}
  ${"$"}{If} $4 == ""
    ReadRegStr $4 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WEBVIEW2APPGUID}" "pv"
  ${"$"}{EndIf}
  ${"$"}{If} $4 == ""
    ${"$"}{If} $UpdateMode <> 1
      StrCpy $6 "$TEMP\MicrosoftEdgeWebview2Setup.exe"
      ExecWait "$6 /install" $1
    ${"$"}{EndIf}
  ${"$"}{EndIf}
SectionEnd
Section Install
  !insertmacro NSIS_HOOK_POSTINSTALL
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

test("範本判斷 WebView2 的方式改變：失敗", () => {
  failsWith(template.replace("$4 HKCU", "$4 HKLM"), /判斷 WebView2/);
  failsWith(template.replace("$UpdateMode <> 1", "$UpdateMode = 0"), /判斷 WebView2/);
});

test("WebView2 區段不是第一個，或排在完成頁之前：失敗", () => {
  failsWith(template.replace("Section WebView2", "Section Early\nSectionEnd\nSection WebView2"), /第一個區段/);
  const page = "!insertmacro MUI_PAGE_FINISH\n";
  failsWith(template.replace(page, "") + page, /第一個區段/);
});

test("範本在別處使用 $TEMP：失敗", () => {
  failsWith(`${template}Function Extra\n  Exec "$TEMP\\x.exe"\nFunctionEnd\n`, /以外使用 \$TEMP/);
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

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { checkFinishPageMacro, checkHooks, checkInstallerScript } from "./nsis-lib.mjs";

// 照 Tauri 2.12.6 產生的 installer.nsi 節錄
const template = String.raw`!include MUI2.nsh
!include "D:\repo\src-tauri\windows\hooks.nsh"
!define INSTALLWEBVIEW2MODE "embedBootstrapper"
Var PassiveMode
Var UpdateMode
Var DeleteAppDataCheckboxState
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
  WriteRegStr SHCTX "${"$"}{MANUPRODUCTKEY}" "" $INSTDIR
  !insertmacro NSIS_HOOK_POSTINSTALL
SectionEnd
Section Uninstall
  !ifmacrodef NSIS_HOOK_PREUNINSTALL
    !insertmacro NSIS_HOOK_PREUNINSTALL
  !endif
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${"$"}{PRODUCTNAME}"
  Delete "$INSTDIR\${MAINBINARYNAME}.exe"
  ${"$"}{If} $DeleteAppDataCheckboxState = 1
  ${"$"}{AndIf} $UpdateMode <> 1
    ; Clear the install location $INSTDIR from registry
    DeleteRegKey SHCTX "${"$"}{MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${"$"}{MANUKEY}"

    ; Clear the install language from registry
    DeleteRegValue HKCU "${"$"}{MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${"$"}{MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${"$"}{MANUKEY}"

    SetShellVarContext current
    RmDir /r "$APPDATA\${BUNDLEID}"
    RmDir /r "$LOCALAPPDATA\${BUNDLEID}"
  ${"$"}{EndIf}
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

test("解除安裝的掛鉤沒有插入，或順序不對：失敗", () => {
  const start = "Section Uninstall\n";
  const end = "SectionEnd\nFunction .onInstSuccess";
  for (const name of ["PREUNINSTALL", "POSTUNINSTALL"]) {
    failsWith(template.replace(`!insertmacro NSIS_HOOK_${name}`, "Nop"), /NSIS_HOOK_PREUNINSTALL/);
  }
  const before = "!insertmacro NSIS_HOOK_PREUNINSTALL\n";
  const after = "!insertmacro NSIS_HOOK_POSTUNINSTALL\n";
  failsWith(template.replace(before, "\n").replace(end, before + end), /順序/);
  failsWith(template.replace(after, "\n").replace(start, start + after), /順序/);
  failsWith(template.replace("Var UpdateMode", "Var Updating"), /UpdateMode/);
  failsWith(template.replace('Delete "$INSTDIR\\${MAINBINARYNAME}.exe"', "Nop"), /順序/);
});

test("範本刪除應用程式資料的內容改變，或別處使用 RMDir /r：失敗", () => {
  failsWith(template.replace("Var DeleteAppDataCheckboxState", "Var DeleteAppData"), /已改變/);
  failsWith(template.replace("DeleteRegKey /ifempty HKCU", "DeleteRegKey HKCU"), /已改變/);
  failsWith(template.replace("SetShellVarContext current", 'SetShellVarContext current\nRmDir /r "$APPDATA\\app"'), /已改變[^]*別處/);
  failsWith(template.replace("Section Install\n", 'Section Install\n  rmdir /REBOOTOK /r "$INSTDIR"\n'), /別處使用/);
});

test("範本不再記錄安裝位置：失敗", () => {
  failsWith(template.replace("WriteRegStr SHCTX", "WriteRegStr HKCU"), /安裝位置/);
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

test("hooks.nsh 不沿用個人版 WebView2，沒有夠新的全機版就中止", () => {
  const hooks = readFileSync(new URL("../src-tauri/windows/hooks.nsh", import.meta.url), "utf8");
  assert.deepEqual(checkHooks(hooks), []);

  const fails = (text, pattern) => {
    assert.notEqual(text, hooks); // 確認真的有改到
    assert.match(checkHooks(text).join("\n"), pattern);
  };
  fails(hooks.replace("ReadRegStr $R9 HKLM", "ReadRegStr $R9 HKCU"), /使用者的登錄/);
  fails(hooks.replace('Abort "$(webview2AbortError)"', "Nop"), /再試安裝或中止/);
  fails(hooks.replace("${If} $R8 = 1", "${If} $1 = 0"), /再試安裝或中止/);
  fails(hooks.replace("\n        !insertmacro RDSWITCH_INSTALL_WEBVIEW2\n", "\n"), /再試安裝或中止/);
  fails(hooks.replace("!define RDSWITCH_MIN_WEBVIEW2 150", ""), /最低版本/);
  fails(hooks.replace("${VersionCompare}", "; ${VersionCompare}"), /最低版本/);
  const unusable = '${If} $R8 = 0\n      DetailPrint "$(installingWebview2)"';
  fails(hooks.replaceAll("\r\n", "\n").replace(unusable, () => unusable.replace("\n", "\n    ${AndIf} $UpdateMode <> 1\n")), /更新時/);
});

test("hooks.nsh 解除安裝時不以會進入 junction 的方式刪除", () => {
  const hooks = readFileSync(new URL("../src-tauri/windows/hooks.nsh", import.meta.url), "utf8").replaceAll("\r\n", "\n");
  const fails = (text, pattern) => {
    assert.notEqual(text, hooks); // 確認真的有改到
    assert.match(checkHooks(text).join("\n"), pattern);
  };
  const post = "!macro NSIS_HOOK_POSTUNINSTALL\n";
  fails(hooks.replace(post, `${post}  RMDir /r "$PROGRAMFILES64\\x"\n`), /使用了 RMDir/);
  fails(hooks.replace("StrCpy $DeleteAppDataCheckboxState 0", ""), /略過/);
  fails(hooks.replace('DeleteRegKey /ifempty HKCU "${MANUKEY}"', ""), /略過/);
  fails(hooks.replace("!macro NSIS_HOOK_PREUNINSTALL\n  ${If} $UpdateMode <> 1", "!macro NSIS_HOOK_PREUNINSTALL\n  ${If} 1 = 1"), /略過/);
  fails(hooks.replace("${If} $R8 == $INSTDIR", '${If} $R8 != ""'), /登錄的安裝位置/);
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

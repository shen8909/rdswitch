import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { checkCloseMacro, checkFinishPageMacro, checkHooks, checkInstallerScript } from "./nsis-lib.mjs";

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
  !insertmacro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${"$"}{PRODUCTNAME}"
  WriteRegStr SHCTX "${"$"}{MANUPRODUCTKEY}" "" $INSTDIR
  !insertmacro NSIS_HOOK_POSTINSTALL
SectionEnd
Section Uninstall
  !insertmacro NSIS_HOOK_PREUNINSTALL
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

// hooks.nsh 與它載入的檔案
const windows = new URL("../src-tauri/windows/", import.meta.url);
const scripts = readdirSync(windows).filter((name) => name.endsWith(".nsh"));
const hooks = scripts.map((name) => readFileSync(new URL(name, windows), "utf8")).join("\n").replaceAll("\r\n", "\n");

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

test("關閉執行中的程式之前沒有取得操作鎖：失敗", () => {
  const closing = '  !insertmacro CheckIfAppIsRunning "$INSTDIR\\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"\n';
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

test("hooks.nsh 不沿用個人版 WebView2，沒有夠新的全機版就中止", () => {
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
  fails(hooks.replace(unusable, () => unusable.replace("\n", "\n    ${AndIf} $UpdateMode <> 1\n")), /更新時/);
});

test("hooks.nsh 解除安裝時不以會進入 junction 的方式刪除", () => {
  const fails = (text, pattern) => {
    assert.notEqual(text, hooks); // 確認真的有改到
    assert.match(checkHooks(text).join("\n"), pattern);
  };
  const post = "!macro NSIS_HOOK_POSTUNINSTALL\n";
  fails(hooks.replace(post, `${post}  RMDir /r "$PROGRAMFILES64\\x"\n`), /使用了 RMDir/);
  fails(hooks.replace("StrCpy $DeleteAppDataCheckboxState 0", ""), /略過/);
  fails(hooks.replace("StrCpy $RdswitchAppData 1", ""), /略過/);
  const step = "    !insertmacro RDSWITCH_REMOVE_DATA\n";
  const close = '    !insertmacro CheckIfAppIsRunning "$INSTDIR\\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"\n';
  fails(hooks.replace(step, ""), /結束本程式之後移除/);
  fails(hooks.replace(close + step, step + close), /結束本程式之後移除/);
  fails(hooks.replace(/\$UpdateMode <> 1(\n.*\n +!insertmacro CheckIfAppIsRunning)/, "$PassiveMode <> 1$1"), /結束本程式之後移除/);
  const lock = "!macro NSIS_HOOK_PREUNINSTALL\n  !insertmacro RDSWITCH_HOLD_LOCK";
  fails(hooks.replace(lock, "!macro NSIS_HOOK_PREUNINSTALL\n  Nop\n  !insertmacro RDSWITCH_HOLD_LOCK"), /取得操作鎖/);
  fails(hooks.replace("${If} $R8 == $INSTDIR", '${If} $R8 != ""'), /登錄的安裝位置/);
  const run = "nsExec::Exec /TIMEOUT=60000 ";
  fails(hooks.replace(run, "ExecWait "), /等待時間/);
  fails(hooks.replace(run, "nsExec::Exec "), /等待時間/);
  fails(hooks.replace(run, "nsExec::Exec /TIMEOUT=0 "), /等待時間/);
});

test("hooks.nsh 到解除安裝的最後才清除登錄，之前中止時下一次仍認得安裝位置", () => {
  const fails = (text) => {
    assert.notEqual(text, hooks); // 確認真的有改到
    assert.match(checkHooks(text).join("\n"), /的登錄/);
  };
  fails(hooks.replace('DeleteRegKey /ifempty HKCU "${MANUKEY}"', ""));
  fails(hooks.replace("${If} $RdswitchAppData = 1", "${If} 1 = 1"));
  const [clean, release] = ["  !insertmacro RDSWITCH_REMOVE_REGISTRY\n", "  !insertmacro RDSWITCH_RELEASE_LOCK\n"];
  fails(hooks.replace(clean + release, release));
  fails(hooks.replace(clean + release, release + clean));
  const early = "StrCpy $RdswitchAppData 1\n";
  fails(hooks.replace(early, () => `${early}    DeleteRegKey SHCTX "\${MANUPRODUCTKEY}"\n`));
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

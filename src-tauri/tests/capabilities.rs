//! 前端權限（capabilities/default.json）的整合測試：用出貨的設定與 mock 視窗實際送出 IPC，
//! 確認前端用到的 API 可用、其餘核心 API 被拒絕。不會開啟真的視窗。

use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, noop_assets, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{App, WebviewWindow, WebviewWindowBuilder};

/// 代表 lib.rs 以 invoke_handler 註冊的自訂命令。
#[tauri::command]
fn ping() -> &'static str {
    "pong"
}

fn app_with_window(label: &str) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
    let mut ctx = tauri::generate_context!(assets = noop_assets(), test = true);
    ctx.config_mut().app.windows.clear(); // 視窗由測試自己建立
    ctx.config_mut().plugins.0.clear();
    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![ping])
        .build(ctx)
        .expect("建立 mock 應用程式");
    let window = WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .expect("建立 mock 視窗");
    (app, window)
}

fn call(window: &WebviewWindow<MockRuntime>, cmd: &str, args: Value) -> Result<(), String> {
    let url = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let request = InvokeRequest {
        cmd: cmd.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: url.parse().unwrap(),
        body: InvokeBody::Json(args),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    };
    get_ipc_response(window, request)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn listen_args(event: &str) -> Value {
    json!({ "event": event, "target": { "kind": "Any" }, "handler": 0 })
}

#[test]
fn front_end_apis_are_allowed() {
    let (_app, main) = app_with_window("main");
    // app.js 監聽的所有事件
    for event in [
        "toast",
        "changed",
        "update-available",
        "update-progress",
        "update-installing",
    ] {
        assert_eq!(
            call(&main, "plugin:event|listen", listen_args(event)),
            Ok(()),
            "{event}"
        );
    }
    assert_eq!(call(&main, "ping", json!({})), Ok(()));
}

#[test]
fn unused_core_apis_are_denied() {
    let (_app, main) = app_with_window("main");
    for (cmd, args) in [
        ("plugin:event|emit", json!({ "event": "toast" })),
        ("plugin:window|title", json!({})),
        ("plugin:webview|get_all_webviews", json!({})),
        ("plugin:app|version", json!({})),
        ("plugin:path|resolve_directory", json!({ "directory": 1 })),
        ("plugin:menu|new", json!({})),
        ("plugin:tray|new", json!({})),
        ("plugin:image|new", json!({})),
        ("plugin:resources|close", json!({ "rid": 0 })),
    ] {
        let err = call(&main, cmd, args).expect_err(cmd);
        // 必須是權限拒絕，不能是參數錯誤之類的其他失敗
        assert!(err.contains("not allowed"), "{cmd}: {err}");
    }
}

#[test]
fn other_windows_get_no_permissions() {
    let (_app, other) = app_with_window("other");
    let err = call(&other, "plugin:event|listen", listen_args("toast")).unwrap_err();
    assert!(err.contains("not allowed"), "{err}");
}

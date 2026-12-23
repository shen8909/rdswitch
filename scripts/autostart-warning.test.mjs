// 「開機排程指向別的程式」警告與移除按鈕的前端測試（不引入任何相依）。
//
//   node --test scripts/autostart-warning.test.mjs
//
// 作法同 test-favorites-banner.mjs：以最小的假 DOM 與假的 window.__TAURI__ 執行 src/app.js。
// 這不是真實瀏覽器：版面、顏色對比不在驗證範圍內。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");

const OLD_EXE = "C:\\Users\\alice\\AppData\\Local\\rdswitch\\rdswitch.exe";

class FakeEl {
  constructor() {
    this.hidden = false;
    this.text = "";
    this.textWrites = 0;
    this.innerHTML = "";
    this.dataset = {};
    this.style = {};
    this.classList = { add() {}, remove() {} };
  }
  get textContent() {
    return this.text;
  }
  set textContent(value) {
    this.text = value;
    this.textWrites += 1;
  }
  addEventListener() {}
  setAttribute() {}
  removeAttribute() {}
  contains() {
    return false; // 清單內沒有任何按鈕
  }
  querySelector() {
    return new FakeEl();
  }
}

const settle = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setTimeout(r, 0));
};

/** 載入前端；`backend.foreign` 是後端目前回報的排程路徑，`backend.fail` 是移除時的錯誤。 */
async function boot(backend) {
  const els = new Map();
  const getEl = (id) => {
    if (!els.has(id)) {
      const el = new FakeEl();
      el.focus = () => (ctx.document.activeElement = el);
      els.set(id, el);
    }
    return els.get(id);
  };
  const removals = [];
  const listeners = {};
  const body = {};
  const ctx = {
    navigator: { language: "zh-TW" },
    document: {
      documentElement: {},
      body,
      activeElement: body, // 按鈕停用時瀏覽器會把焦點移到 body
      getElementById: getEl,
      querySelectorAll: () => [],
      addEventListener() {},
      visibilityState: "hidden",
    },
    setInterval: () => 0,
    setTimeout: (fn, ms) => (ms ? 0 : setTimeout(fn, 0)), // 不等待 toast 自動關閉
    clearTimeout() {},
    addEventListener() {},
  };
  ctx.window = ctx;
  ctx.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        if (cmd === "check_servers") return [];
        if (cmd === "set_autostart") {
          removals.push(args.enabled);
          if (backend.fail) throw backend.fail;
          backend.foreign = null;
          return undefined;
        }
        return {
          platform: "windows",
          autostart: false,
          autostart_foreign: backend.foreign,
          lang: "zh-TW",
          lang_setting: "auto",
          version: "0.0.0",
          update: null,
          current: "",
          profiles: [],
          favorites_error: null,
        };
      },
    },
    event: { listen: (name, fn) => (listeners[name] = fn) },
  };
  vm.createContext(ctx);
  vm.runInContext(read("src/i18n.js"), ctx);
  vm.runInContext(read("src/app.js"), ctx);
  await settle();
  return { getEl, removals, listeners, doc: ctx.document };
}

test("沒有指向別處的排程：不顯示警告", async () => {
  const { getEl } = await boot({ foreign: null });
  assert.equal(getEl("task-warn").hidden, true);
});

test("顯示排程的路徑；重新渲染時不重寫相同內容，也不當成 HTML", async () => {
  const evil = '<img src=x onerror="alert(1)">';
  const { getEl, listeners } = await boot({ foreign: evil });
  assert.equal(getEl("task-warn").hidden, false);
  assert.equal(getEl("task-warn-path").textContent, evil);
  assert.equal(getEl("task-warn-path").innerHTML, "");
  await listeners.changed();
  await settle();
  assert.equal(getEl("task-warn-path").textWrites, 1);
});

test("按下移除：停用排程、收起警告並把焦點移到仍存在的按鈕", async () => {
  const { getEl, removals, doc } = await boot({ foreign: OLD_EXE });
  await getEl("task-remove").onclick();
  await settle();
  assert.deepEqual(removals, [false]);
  assert.equal(getEl("task-warn").hidden, true);
  assert.equal(getEl("toast").textContent, "已移除開機排程");
  assert.equal(doc.activeElement, getEl("open-settings"));
});

test("移除失敗：顯示後端的錯誤，警告保留、焦點接回按鈕且可以再試", async () => {
  const { getEl, removals, doc } = await boot({ foreign: OLD_EXE, fail: "排程工作操作失敗：存取被拒" });
  await getEl("task-remove").onclick();
  await settle();
  assert.deepEqual(removals, [false]);
  assert.equal(getEl("task-warn").hidden, false);
  assert.equal(getEl("toast").textContent, "排程工作操作失敗：存取被拒");
  assert.equal(getEl("toast").className, "toast err");
  assert.equal(getEl("task-remove").disabled, false);
  assert.equal(doc.activeElement, getEl("task-remove"));
});

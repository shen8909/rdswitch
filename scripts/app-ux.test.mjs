// 前端互動行為測試（不引入任何相依）。
//
//   node --test scripts/app-ux.test.mjs
//
// 作法同 test-favorites-banner.mjs：用 node:vm 執行 src/i18n.js 與 src/app.js，配上最小的假 DOM。
// 這不是真實瀏覽器：版面、顏色對比、瀏覽器原生的焦點移動不在驗證範圍內。

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");
const flush = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setTimeout(r, 0));
};

/** 建立假 DOM；清單內的按鈕由寫入的 innerHTML 解析出來，每次重寫都是新物件。 */
function fakeDom() {
  const doc = { documentElement: {}, visibilityState: "visible", activeElement: null, listeners: {} };
  const el = (dataset = {}) => {
    let html = "";
    let buttons = null;
    const node = {
      hidden: false,
      textContent: "",
      value: "",
      checked: false,
      disabled: false,
      dataset,
      style: {},
      attrs: {},
      listeners: {},
      writes: 0,
      offsetWidth: 0,
      offsetHeight: 0,
      classList: { add() {}, remove() {} },
      get innerHTML() {
        return html;
      },
      set innerHTML(v) {
        html = v;
        buttons = null;
        node.writes++;
      },
      addEventListener: (type, fn) => (node.listeners[type] = fn),
      setAttribute: (k, v) => (node.attrs[k] = String(v)),
      removeAttribute: (k) => delete node.attrs[k],
      getBoundingClientRect: () => ({ top: 0, bottom: 0, right: 0, left: 0 }),
      focus: () => (doc.activeElement = node),
      scrollIntoView() {},
      closest: () => null,
      contains: (x) => (buttons ?? []).includes(x),
      children: new Map(),
      querySelector(selector) {
        if (!node.children.has(selector)) node.children.set(selector, el());
        return node.children.get(selector);
      },
      querySelectorAll(selector) {
        buttons ??= [...html.matchAll(/<li class="row [^"]*" data-n="([^"]*)">([\s\S]*?)<\/li>/g)].flatMap(([, name, body]) =>
          [...body.matchAll(/<button [^>]*data-act="(\w+)"[^>]*>/g)].map(([, act]) => {
            const b = el({ act });
            b.closest = (sel) => (sel === ".row" ? { dataset: { n: name } } : b);
            return b;
          }),
        );
        const act = /data-act="(\w+)"/.exec(selector)?.[1];
        return buttons.filter((b) => !act || b.dataset.act === act);
      },
    };
    return node;
  };
  const els = new Map();
  doc.getElementById = (id) => {
    if (!els.has(id)) els.set(id, el());
    return els.get(id);
  };
  doc.querySelectorAll = () => [];
  doc.addEventListener = (type, fn) => (doc.listeners[type] = fn);
  return { doc, $: doc.getElementById, el };
}

const profile = (name, server, extra) => ({ name, server, relay: "", api: "", key: "", builtin: false, favorite: false, active: false, ...extra });

const baseState = (over) => ({
  platform: "windows",
  elevated: true,
  needs_admin: false,
  service_unsupported: false,
  autostart: false,
  lang: "zh-TW",
  lang_setting: "auto",
  version: "0.0.0",
  update: null,
  current: "a.example:21116",
  profiles: [profile("a", "a.example:21116", { active: true }), profile("b", "b.example:21116")],
  favorites_error: null,
  ...over,
});

const online = (server, ms = 10) => ({ server, ok: true, ms, udp_ok: true, udp_ms: ms });

/** 載入前端。handlers 可覆寫任一後端指令。 */
async function boot(handlers = {}) {
  const dom = fakeDom();
  const events = {};
  const calls = [];
  let tick;
  let state = baseState();
  const backend = {
    get_state: () => state,
    check_servers: ({ servers }) => servers.map((s) => online(s)),
    ...handlers,
  };
  const ctx = {
    navigator: { language: "zh-TW" },
    document: dom.doc,
    setInterval: (fn) => (tick = fn),
    setTimeout,
    clearTimeout,
  };
  ctx.window = ctx;
  ctx.addEventListener = () => {};
  ctx.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        calls.push([cmd, args]);
        return backend[cmd]?.(args);
      },
    },
    event: { listen: (name, fn) => (events[name] = fn) },
  };
  vm.createContext(ctx);
  vm.runInContext(read("src/i18n.js"), ctx);
  vm.runInContext(read("src/app.js"), ctx);
  await flush();
  return {
    ...dom,
    calls,
    events,
    tick: async () => {
      tick();
      await flush();
    },
    setState: async (over) => {
      state = baseState(over);
      events.changed();
      await flush();
    },
    button: (name, act) => dom.$("groups").querySelectorAll(`[data-act="${act}"]`).find((b) => b.closest(".row").dataset.n === name),
    click: async (target) => {
      await dom.$("groups").listeners.click({ target });
      await flush();
    },
  };
}

test("定時重新檢查結果相同時不重寫畫面", async () => {
  const app = await boot();
  const before = [app.$("groups").writes, app.$("cur-info").writes];
  await app.tick();
  assert.deepEqual([app.$("groups").writes, app.$("cur-info").writes], before);
});

test("清單重寫後，焦點與開啟中的選單接到新按鈕", async () => {
  let ms = 10;
  const app = await boot({ check_servers: ({ servers }) => servers.map((s) => online(s, ms)) });
  const old = app.button("b", "more");
  await app.click(old);
  old.focus();
  ms = 20;
  await app.tick();
  const fresh = app.button("b", "more");
  assert.notEqual(fresh, old);
  assert.equal(app.doc.activeElement, fresh);
  assert.equal(fresh.attrs["aria-expanded"], "true");
});

test("只有延遲數字改變時，不更新螢幕閱讀器播報", async () => {
  let ms = 10;
  const app = await boot({ check_servers: ({ servers }) => servers.map((s) => online(s, ms)) });
  const spoken = app.$("cur-live").textContent;
  assert.ok(spoken.includes("a") && !spoken.includes("ms"));
  ms = 99;
  await app.tick();
  assert.ok(app.$("cur-info").innerHTML.includes("99 ms"));
  assert.equal(app.$("cur-live").textContent, spoken);
});

test("檢查進行中新增的伺服器，結束後會補查", async () => {
  let release;
  const app = await boot({
    check_servers: ({ servers }) =>
      release ? servers.map((s) => online(s)) : new Promise((resolve) => (release = () => resolve(servers.map((s) => online(s))))),
  });
  await app.setState({ profiles: [profile("a", "a.example:21116", { active: true }), profile("c", "c.example:21116")] });
  release();
  await flush();
  const checked = app.calls.filter(([c]) => c === "check_servers").map(([, a]) => [...a.servers]);
  assert.deepEqual(checked.at(-1), ["c.example:21116"]);
  assert.ok(!app.$("groups").innerHTML.includes("st-wait"));
});

test("較舊的狀態查詢較晚回來時，不會蓋掉較新的結果", async () => {
  const pending = [];
  let queue = false;
  const app = await boot({ get_state: () => (queue ? new Promise((resolve, reject) => pending.push({ resolve, reject })) : baseState()) });
  queue = true;
  for (let i = 0; i < 3; i++) app.events.changed();
  await flush();
  pending[2].resolve(baseState({ profiles: [profile("new", "n.example:21116")] }));
  await flush();
  pending[0].resolve(baseState({ profiles: [profile("old", "o.example:21116")] }));
  pending[1].reject(new Error("stale"));
  await flush();
  assert.ok(app.$("groups").innerHTML.includes('data-n="new"'));
  assert.ok(!app.$("groups").innerHTML.includes('data-n="old"'));
  assert.ok(!app.$("toast").textContent.includes("stale"));
});

const uses = (app) => app.calls.filter(([c]) => c === "use_profile").length;
/** 最近一次切換的操作編號。 */
const lastOp = (app) => app.calls.findLast(([c]) => c === "use_profile")[1].op;

test("切換完成前停用切換按鈕，其他操作的結果不會提早解除", async () => {
  const app = await boot();
  await app.click(app.button("b", "use"));
  const locked = () => app.$("groups").innerHTML.includes('data-act="use" aria-disabled="true"');
  assert.ok(locked());
  assert.equal(app.$("apply-btn").disabled, true);
  const op = lastOp(app);
  // 訊息內容含有同一個名稱也不算；失敗訊息同樣要看編號
  for (const other of [null, undefined, op + 1]) {
    app.events.toast({ payload: { ok: true, msg: "已切換到「b」", op: other } });
    app.events.toast({ payload: { ok: false, msg: "失敗", op: other } });
    assert.ok(locked(), String(other));
  }
  await app.click(app.button("b", "use"));
  assert.equal(uses(app), 1);
  app.events.toast({ payload: { ok: true, msg: "完成", op } });
  assert.ok(!locked());
  assert.equal(app.$("apply-btn").disabled, false);
  // 上一次切換的結果不可解除下一次切換
  await app.click(app.button("b", "use"));
  assert.notEqual(lastOp(app), op);
  app.events.toast({ payload: { ok: true, msg: "完成", op } });
  assert.ok(locked());
});

test("切換失敗訊息或指令本身失敗都會解除停用", async () => {
  const app = await boot();
  await app.click(app.button("b", "use"));
  app.events.toast({ payload: { ok: false, msg: "失敗", op: lastOp(app) } });
  assert.ok(!app.$("groups").innerHTML.includes("aria-disabled"));

  const broken = await boot({ use_profile: () => Promise.reject(new Error("ipc")) });
  await broken.click(broken.button("b", "use"));
  assert.ok(!broken.$("groups").innerHTML.includes("aria-disabled"));
  assert.ok(broken.$("toast").textContent.includes("ipc"));
});

const REASON = "登入帳號與執行帳號不同<b>";
const otherAccount = {
  account_warning: REASON,
  switch_blocked: true,
  autostart_blocked: true,
  current: "",
  current_unknown: true,
  profiles: [profile("Default", "", { builtin: true }), profile("b", "b.example:21116")],
};

test("帳號不同：說明原因、停用切換，按了也不會送出指令", async () => {
  const app = await boot();
  assert.equal(app.$("account-warn").hidden, true);
  await app.setState(otherAccount);
  assert.equal(app.$("account-warn").hidden, false);
  assert.equal(app.$("account-warn").textContent, REASON);
  assert.equal(app.$("account-warn").innerHTML, ""); // 不當成 HTML
  assert.equal(app.$("groups").innerHTML.match(/data-act="use" aria-disabled="true"/g).length, 2);
  assert.equal(app.$("apply-btn").disabled, true);
  await app.click(app.button("b", "use"));
  assert.equal(uses(app), 0);
  assert.equal(app.$("toast").textContent, REASON);
  assert.equal(app.$("toast").className, "toast err");
  await app.setState();
  assert.equal(app.$("account-warn").hidden, true);
  assert.equal(app.$("apply-btn").disabled, false);
  assert.ok(!app.$("groups").innerHTML.includes("aria-disabled"));
});

test("清單的 HTML 標籤，屬性之間都有空白", async () => {
  const app = await boot();
  const lists = [app.$("groups").innerHTML];
  await app.setState(otherAccount);
  lists.push(app.$("groups").innerHTML);
  for (const html of lists) {
    const tags = html.match(/<[a-z][^>]*>/g);
    assert.ok(tags.some((tag) => tag.includes('data-act="use"')));
    // 引號結束後只能接空白、「/」或「>」；瀏覽器會容忍缺少的空白，但那不是有效的 HTML
    for (const tag of tags) assert.match(tag, /^<[a-z][\w-]*(\s+[\w-]+(="[^"]*")?)*\s*\/?>$/, tag);
  }
});

test("無法得知目前的設定時，不顯示成官方預設或自訂伺服器", async () => {
  const app = await boot();
  await app.setState(otherAccount);
  const shown = app.$("cur-info").innerHTML;
  assert.ok(shown.includes("無法得知"), shown);
  assert.ok(!shown.includes("官方預設") && !shown.includes("自訂伺服器"), shown);
  assert.ok(!app.$("groups").innerHTML.includes("使用中"));
});

test("帳號不同但 RustDesk 是系統服務：只停用開機自動啟動，已開啟的仍可關閉", async () => {
  const app = await boot();
  const service = { account_warning: REASON, switch_blocked: false, autostart_blocked: true };
  await app.setState(service);
  assert.equal(app.$("account-warn").hidden, false);
  assert.equal(app.$("autostart").disabled, true);
  assert.equal(app.$("autostart-blocked").hidden, false);
  await app.click(app.button("b", "use"));
  assert.equal(uses(app), 1);
  await app.setState({ ...service, autostart: true });
  assert.equal(app.$("autostart").disabled, false);
  await app.setState();
  assert.equal(app.$("autostart").disabled, false);
  assert.equal(app.$("autostart-blocked").hidden, true);
});

test("變更開機自動啟動時停用核取方塊，完成後回到實際的狀態", async () => {
  let finish;
  const app = await boot({ set_autostart: () => new Promise((resolve, reject) => (finish = { resolve, reject })) });
  const box = app.$("autostart");
  const change = (checked) => {
    box.checked = checked;
    box.listeners.change({ target: box });
  };
  const requests = () => app.calls.filter(([c]) => c === "set_autostart").map(([, a]) => a.enabled);

  change(true);
  await flush();
  assert.equal(box.disabled, true);
  // 等待期間的更新還是舊狀態：不可重新啟用，也不可把使用者剛勾選的改回去
  await app.setState({ autostart: false });
  assert.equal(box.disabled, true);
  assert.equal(box.checked, true);
  await app.setState({ autostart: true });
  finish.resolve();
  await flush();
  assert.equal(box.disabled, false);
  assert.equal(box.checked, true);
  assert.deepEqual(requests(), [true]);

  // 失敗：說明原因，並回到實際的狀態
  change(false);
  await flush();
  finish.reject(new Error("denied"));
  await flush();
  assert.equal(box.disabled, false);
  assert.equal(box.checked, true);
  assert.ok(app.$("set-err").textContent.includes("denied"));
  assert.equal(app.$("set-err").hidden, false);
});

/** 開啟指定列的「更多」選單並按下其中一項。 */
async function chooseMenu(app, name, item) {
  const opener = app.button(name, "more");
  opener.focus();
  await app.click(opener);
  const choice = app.$("menu").querySelector(`[data-m="${item}"]`);
  choice.dataset.m = item;
  await app.$("menu").listeners.click({ target: { closest: () => choice } });
  await flush();
  return opener;
}

test("從選單開啟編輯前焦點先回到開啟按鈕，關閉對話框才回得去", async () => {
  const app = await boot();
  let focusedAtOpen = null;
  app.$("dlg").showModal = () => (focusedAtOpen = app.doc.activeElement);
  app.$("f-name").select = () => {};
  const opener = await chooseMenu(app, "b", "edit");
  assert.equal(focusedAtOpen, opener);
});

test("刪除後原本那一列不在了，焦點移到「新增」", async () => {
  const app = await boot();
  app.$("groups").writes = 0;
  const opener = app.button("b", "more");
  opener.focus();
  await app.click(opener);
  const del = app.$("menu").querySelector('[data-m="del"]');
  del.dataset.m = "del";
  const press = () => app.$("menu").listeners.click({ target: { closest: () => del } });
  await press(); // 第一次只進入確認狀態
  await app.setState({});
  await press();
  await app.setState({ profiles: [profile("a", "a.example:21116", { active: true })] });
  assert.equal(app.doc.activeElement, app.$("add"));
});

test("「檢查更新」停用期間焦點掉到 body，完成後接回按鈕", async () => {
  const app = await boot({
    check_update: () => {
      app.doc.activeElement = app.doc.body; // 模擬瀏覽器讓停用中的按鈕失焦
      return { state: "uptodate" };
    },
  });
  app.doc.body = {};
  await app.$("check-update").onclick();
  assert.equal(app.doc.activeElement, app.$("check-update"));
});

test("按「稍後」橫幅消失，焦點移到「新增」", async () => {
  const app = await boot();
  await app.setState({ update: { version: "9.9.9", current: "0.0.0", notes: null } });
  app.$("upd-later").onclick();
  assert.equal(app.$("update-bar").hidden, true);
  assert.equal(app.doc.activeElement, app.$("add"));
});

test("儲存失敗與設定失敗的錯誤訊息會捲到看得到的地方", async () => {
  const fail = () => Promise.reject(new Error("boom"));
  const app = await boot({ save_profile: fail, set_autostart: fail });
  const scrolled = [];
  for (const id of ["dlg-err", "set-err"]) app.$(id).scrollIntoView = () => scrolled.push(id);
  app.$("f-name").value = "x";
  await app.$("form").listeners.submit({ preventDefault() {}, submitter: null });
  await app.$("autostart").listeners.change({ target: { checked: true } });
  assert.deepEqual(scrolled, ["dlg-err", "set-err"]);
});

/** 回傳樣式表中某個選擇器第一次出現的宣告區塊。 */
function cssBlock(css, selector) {
  const at = css.indexOf(`\n${selector} {`);
  assert.ok(at >= 0, `找不到 ${selector}`);
  return css.slice(at, css.indexOf("}", at));
}

test("可點的控制項至少 44x44", () => {
  const css = read("src/style.css");
  const px = (selector, prop) => Number(new RegExp(`[^-]${prop}: (\\d+)px`).exec(cssBlock(css, selector))?.[1] ?? 0);
  for (const selector of [".btn", ".icon-btn", ".star", ".more, .more-ph"]) {
    assert.ok(px(selector, "min-width") >= 44, `${selector} 寬度不足`);
    assert.ok(px(selector, "min-height") >= 44, `${selector} 高度不足`);
  }
  for (const selector of [".menu button", ".select", ".field input, .field textarea", ".upd-notes summary"]) {
    assert.ok(px(selector, "min-height") >= 44, `${selector} 高度不足`);
  }
});

test("文字與輸入框邊框的對比（淺色與深色）", () => {
  const css = read("src/style.css");
  const luminance = (hex) => {
    const [r, g, b] = [1, 3, 5]
      .map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
      .map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const ratio = (a, b) => {
    const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (hi + 0.05) / (lo + 0.05);
  };
  const values = (name) => [...css.matchAll(new RegExp(`--${name}: (#[0-9a-f]{6})`, "g"))].map((m) => m[1]);
  const mix = (top, bottom, a) =>
    "#" + [1, 3, 5].map((i) => Math.round(parseInt(top.slice(i, i + 2), 16) * a + parseInt(bottom.slice(i, i + 2), 16) * (1 - a)).toString(16).padStart(2, "0")).join("");
  for (const i of [0, 1]) {
    const of = (name) => values(name)[i];
    // 使用中那一列的底色是 --ok-bg 以 38% 疊在 --card 上
    const inUseRow = mix(of("ok-bg"), of("card"), 0.38);
    assert.ok(ratio(of("mute"), inUseRow) >= 4.5, "使用中列的次要文字");
    assert.ok(ratio(of("danger"), of("hover")) >= 4.5, "選單「刪除」的滑過底色");
    assert.ok(ratio(of("mute"), of("bg")) >= 4.5, "停用的按鈕");
    for (const ground of ["card", "bg"]) assert.ok(ratio(of("field-line"), of(ground)) >= 3, `輸入框邊框對 --${ground}`);
  }
});

test("停用的按鈕不用半透明，文字維持 --mute 對 --bg 的對比", () => {
  const block = cssBlock(read("src/style.css"), '.btn:is(:disabled, [aria-disabled="true"]):hover');
  assert.match(block, /background: var\(--bg\);.* color: var\(--mute\);/);
  assert.doesNotMatch(block, /opacity/);
});

test("清單中被截斷的名稱與位址有完整內容的提示，並經過跳脫", async () => {
  const name = `${"很長的名稱".repeat(20)}"<b>`;
  const server = `${"a".repeat(60)}.example.com:21116`;
  const { $ } = await boot({ get_state: () => baseState({ profiles: [profile(name, server)] }) });
  const html = $("groups").innerHTML;
  const escaped = name.replace('"', "&quot;").replace("<", "&lt;").replace(">", "&gt;");
  assert.ok(html.includes(`<div class="name" title="${escaped}">${escaped}</div>`));
  assert.ok(html.includes(`<div class="srv" title="${server}">${server}</div>`));
});

test("開關關閉狀態的非文字對比至少 3:1（淺色與深色）", () => {
  const css = read("src/style.css");
  const luminance = (hex) => {
    const [r, g, b] = [1, 3, 5]
      .map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
      .map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const ratio = (a, b) => {
    const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (hi + 0.05) / (lo + 0.05);
  };
  const values = (name) => [...css.matchAll(new RegExp(`--${name}: (#[0-9a-f]{6})`, "g"))].map((m) => m[1]);
  const tracks = values("switch-off");
  const grounds = values("bg");
  assert.equal(tracks.length, 2);
  tracks.forEach((track, i) => {
    assert.ok(ratio(track, grounds[i]) >= 3, `軌道對底色不足：${track}`);
    assert.ok(ratio("#ffffff", track) >= 3, `圓鈕對軌道不足：${track}`);
  });
});

test("刪除確認中重新載入狀態，選單仍顯示確認文字", async () => {
  const app = await boot();
  await app.click(app.button("b", "more"));
  const del = app.$("menu").querySelector('[data-m="del"]');
  del.dataset.m = "del";
  await app.$("menu").listeners.click({ target: { closest: () => del } });
  const armed = del.textContent;
  del.textContent = "刪除"; // 模擬 applyStaticI18n 把文字蓋回去
  await app.setState({});
  assert.equal(del.textContent, armed);
  assert.notEqual(armed, "刪除");
});

test("選單支援方向鍵與 Home／End，Tab 離開時收起", async () => {
  const app = await boot();
  const menu = app.$("menu");
  const items = [app.el(), app.el()];
  menu.querySelectorAll = () => items;
  const press = (key) => menu.listeners.keydown({ key, preventDefault() {} });
  const opener = app.button("b", "more");
  await app.click(opener);
  items[0].focus();
  for (const [key, expected] of [["ArrowDown", 1], ["ArrowDown", 0], ["ArrowUp", 1], ["Home", 0], ["End", 1]]) {
    press(key);
    assert.equal(app.doc.activeElement, items[expected], key);
  }
  press("Tab");
  assert.equal(menu.hidden, true);
  assert.equal(app.doc.activeElement, opener);
  assert.equal(opener.attrs["aria-expanded"], "false");
});

// 伺服器切換服務（macOS）的前端測試（不引入任何相依）。
//
//   node --test scripts/passwordless.test.mjs
//
// 前半直接測 ViewModel；後半以最小的假 DOM 執行前端的全部 script，檢查畫面與命令的接線。
// 這不是真實瀏覽器：版面、顏色對比、焦點移動不在驗證範圍內。

import assert from "node:assert/strict";
import { test } from "node:test";
import vm from "node:vm";
import { runScripts, scripts } from "./frontend-lib.mjs";

const createVm = vm.runInNewContext(`${scripts.find((s) => s.name === "passwordless-vm.js").code}\ncreatePasswordlessVm`, { Map, String });
const plain = (value) => JSON.parse(JSON.stringify(value)); // 另一個環境的陣列與物件，原型不同
const settle = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setTimeout(r, 0));
};

const fields = (server, relay = "", api = "", key = "") => ({ server, relay, api, key });
const DEFAULT = { id: "d0", names: ["Default"], fields: fields(""), similar: null, approved: false, official: true };
const A = { id: "a0", names: ["a"], fields: fields("a.example.com"), similar: null, approved: false, official: false };
const B = { id: "b0", names: ["b"], fields: fields("b.example.com"), similar: null, approved: false, official: false };
const GONE = { id: "c0", names: [], fields: fields("c.example.com"), similar: null, approved: true, official: false };
/** 名稱與位址不變，但中繼與公鑰被改過的 b。 */
const TAMPERED = { ...B, id: "e0", fields: fields("b.example.com", "relay.evil.example", "", "NEWKEY"), similar: fields("b.example.com", "", "", "OLDKEY") };
const approved = (s) => ({ ...s, approved: true });

const absent = (over) => ({
  enabled: false,
  status: "absent",
  service: true,
  packaged: true,
  outdated: false,
  keeps_list: false,
  servers: [DEFAULT, A, B],
  ...over,
});
const installed = (over) => absent({ enabled: true, status: "ready", keeps_list: true, servers: [approved(DEFAULT), approved(A), B], ...over });

/** ViewModel 與假後端。`fail` 是下一個命令的錯誤，`after` 是命令執行後的狀態。 */
async function model(view, { fail, after, reset = false, offer = false } = {}) {
  const calls = [];
  const command = (name, result) =>
    async (...args) => {
      calls.push([name, ...plain(args)]);
      if (after) view = after;
      if (fail) throw fail;
      return result;
    };
  const busy = [];
  const m = createVm(
    {
      view: async () => view,
      install: command("install", reset),
      uninstall: command("uninstall"),
      change: command("change"),
      enable: command("enable"),
      offer: command("offer", offer),
    },
    () => busy.push(m?.snapshot().busy),
  );
  await m.refresh();
  return { m, calls, busy, rows: () => plain(m.snapshot().rows).map((r) => [r.id, r.checked, r.locked]) };
}

test("第一次安裝：官方預設固定勾選，其他由使用者選擇", async () => {
  const { m, calls, rows, busy } = await model(absent(), { after: installed() });
  assert.deepEqual(rows(), [["d0", true, true], ["a0", false, false], ["b0", false, false]]);
  assert.equal(m.snapshot().install, "install");
  assert.equal(m.snapshot().canApply, false);
  assert.equal(m.snapshot().canToggle, false, "還沒安裝不可開啟");
  m.toggle("a0", true);
  await m.install();
  assert.deepEqual(calls, [["install", ["a0"]]]); // 官方預設由小工具自己核准
  assert.equal(m.snapshot().done, "install");
  assert.equal(m.snapshot().install, null);
  assert.equal(m.snapshot().changed, false, "已核准的不再算是變更");
  assert.ok(busy.includes("install"));
});

test("不能安裝時不提供按鈕，也不顯示清單", async () => {
  for (const over of [{ service: false }, { packaged: false }]) {
    const { m, rows } = await model(absent(over));
    assert.equal(m.snapshot().install, null);
    assert.deepEqual(rows(), []);
  }
  // 沒有附帶小工具的版本也無法解除安裝
  assert.equal((await model(installed({ packaged: false }))).m.snapshot().canUninstall, false);
});

test("修復時沿用的清單不可取消；會重設時只固定官方預設", async () => {
  const kept = await model(installed({ status: "damaged" }));
  assert.deepEqual(kept.rows(), [["d0", true, true], ["a0", true, true], ["b0", false, false]]);
  assert.equal(kept.m.snapshot().install, "reinstall");
  const reset = await model(absent({ status: "other_user" }), { reset: true });
  assert.deepEqual(reset.rows(), [["d0", true, true], ["a0", false, false], ["b0", false, false]]);
  await reset.m.install();
  assert.equal(reset.m.snapshot().done, "reset");
});

test("套用變更只送出有改變的項目，孤立的項目也能取消", async () => {
  const { m, calls } = await model(installed({ servers: [approved(DEFAULT), approved(A), B, GONE] }));
  assert.equal(m.snapshot().changed, false);
  m.toggle("b0", true);
  m.toggle("c0", false);
  m.toggle("a0", false);
  m.toggle("a0", true); // 改回來就不算變更
  await m.apply();
  assert.deepEqual(calls, [["change", ["b0"], ["c0"]]]);
});

test("更新小工具不會順便套用還沒確認的勾選", async () => {
  const { m, calls } = await model(installed({ outdated: true }));
  assert.equal(m.snapshot().install, "update");
  m.toggle("b0", true);
  await m.install();
  assert.deepEqual(calls, [["install", []]]);
  assert.equal(m.snapshot().done, "update");
  assert.equal(m.snapshot().changed, true);
});

test("失敗時顯示原因、重新讀取狀態，並保留勾選", async () => {
  const { m, rows } = await model(installed(), { fail: "取消了", after: installed({ enabled: false }) });
  m.toggle("b0", true);
  await m.apply();
  const s = m.snapshot();
  assert.deepEqual([s.error, s.done, s.busy, s.enabled], ["取消了", null, null, false]);
  assert.deepEqual(rows()[2], ["b0", true, false]);
  m.reset();
  assert.equal(m.snapshot().error, "");
  assert.equal(m.snapshot().changed, false);
});

test("進行中不可再送出另一個動作", async () => {
  const { m, calls } = await model(installed());
  const first = m.uninstall();
  assert.equal(m.snapshot().canToggle, false);
  await m.apply();
  await first;
  assert.deepEqual(calls, [["uninstall"]]);
});

test("不能使用時仍可關閉，但不可開啟", async () => {
  assert.equal((await model(installed({ status: "damaged" }))).m.snapshot().canToggle, true);
  assert.equal((await model(installed({ status: "damaged", enabled: false }))).m.snapshot().canToggle, false);
});

test("切換到還沒核准的伺服器時標示它，但不替使用者勾選", async () => {
  const { m, rows } = await model(installed());
  assert.equal(await m.needsApproval("a"), false);
  assert.equal(await m.needsApproval("沒有這個"), false); // 由後端說明
  assert.equal(await m.needsApproval("b"), true);
  assert.equal(m.snapshot().asked, "b");
  assert.deepEqual(rows()[2], ["b0", false, false]);
  assert.equal(m.snapshot().changed, false, "沒有勾選就沒有可以套用的變更");
  assert.deepEqual(plain(m.snapshot().rows.map((r) => r.asked)), [false, false, true]);
  for (const over of [{ enabled: false }, { service: false }, { status: "damaged" }])
    assert.equal(await (await model(installed(over))).m.needsApproval("b"), false);
});

test("四個欄位全部交給畫面，並標出與已核准版本不同的", async () => {
  const { m } = await model(installed({ servers: [approved(DEFAULT), approved(A), TAMPERED] }));
  const [, same, changed] = plain(m.snapshot().rows);
  assert.deepEqual(same.fields.map((f) => [f.key, f.value, f.was]), [["server", "a.example.com", null], ["relay", "", null], ["api", "", null], ["key", "", null]]);
  assert.equal(same.changed, false);
  assert.deepEqual(changed.fields.map((f) => f.was), [null, "", null, "OLDKEY"], "原本空白的欄位也要標示");
  assert.equal(changed.changed, true);
});

test("主動顯示時不多勾選也不自動安裝；安裝或關閉之後恢復一般的畫面", async () => {
  const { m, calls, rows } = await model(absent(), { offer: true });
  assert.equal(m.snapshot().offering, false);
  assert.equal(await m.offer(), true);
  assert.equal(m.snapshot().offering, true);
  assert.deepEqual(rows(), [["d0", true, true], ["a0", false, false], ["b0", false, false]]);
  assert.deepEqual(calls, [["offer"]]);
  m.reset();
  assert.equal(m.snapshot().offering, false);

  const done = await model(absent(), { offer: true, after: installed() });
  await done.m.offer();
  await done.m.install();
  assert.equal(done.m.snapshot().offering, false);
  assert.equal(done.m.snapshot().done, "install");
});

test("後端說不必或無法判斷時不主動顯示", async () => {
  assert.equal(await (await model(absent())).m.offer(), false);
  const broken = await model(absent(), { offer: true, fail: "settings.json" });
  assert.equal(await broken.m.offer(), false);
  assert.equal(broken.m.snapshot().offering, false);
});

// ---------- 畫面 ----------

function fakeEl() {
  const el = { hidden: false, textContent: "", innerHTML: "", value: "", dataset: {}, style: {}, listeners: {}, open: false, children: new Map() };
  let boxes = null;
  let from = "";
  return Object.assign(el, {
    classList: { add() {}, remove() {}, toggle() {} },
    addEventListener: (type, fn) => (el.listeners[type] = fn),
    setAttribute() {},
    removeAttribute() {},
    contains: () => false,
    focus() {},
    scrollIntoView() {},
    showModal: () => (el.open = true),
    close: () => {
      el.open = false;
      el.listeners.close?.();
    },
    querySelector(sel) {
      if (!el.children.has(sel)) el.children.set(sel, fakeEl());
      return el.children.get(sel);
    },
    querySelectorAll() {
      if (from !== el.innerHTML || !boxes) {
        from = el.innerHTML;
        boxes = [...from.matchAll(/data-id="(\w+)"/g)].map(([, id]) => ({ dataset: { id } }));
      }
      return boxes;
    },
  });
}

async function boot(view, over = {}, commands = {}, visibilityState = "hidden") {
  const els = new Map();
  const $ = (id) => {
    if (!els.has(id)) els.set(id, fakeEl());
    return els.get(id);
  };
  const calls = [];
  const backend = {
    get_state: () => ({
      platform: "macos",
      service_unsupported: false,
      passwordless: true,
      lang: "zh-TW",
      lang_setting: "auto",
      version: "0.0.0",
      current: "",
      profiles: ["a", "b"].map((name) => ({ name, server: `${name}.example.com`, active: false })),
      ...over,
    }),
    check_servers: () => [],
    get_passwordless: () => view,
    offer_passwordless: () => false,
    ...commands,
  };
  const listeners = {};
  const document = { documentElement: {}, body: {}, getElementById: $, querySelectorAll: () => [], addEventListener: (type, fn) => (listeners[type] = fn), visibilityState };
  const ctx = {
    navigator: { language: "zh-TW" },
    document,
    setInterval: () => 0,
    setTimeout: () => 0,
    clearTimeout() {},
    addEventListener() {},
  };
  ctx.window = ctx;
  ctx.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        calls.push([cmd, args && plain(args)]);
        return backend[cmd]?.(args);
      },
    },
    event: { listen() {} },
  };
  runScripts(ctx);
  await settle();
  const sent = () => calls.filter(([cmd]) => !["get_state", "check_servers", "get_passwordless"].includes(cmd));
  const use = async (name) => {
    const button = { dataset: { act: "use" }, closest: (sel) => (sel === ".row" ? { dataset: { n: name } } : button) };
    $("groups").listeners.click({ target: button });
    await settle();
  };
  const click = async (id) => {
    $(id).listeners.click({ target: $(id) });
    await settle();
  };
  const show = async () => {
    document.visibilityState = "visible";
    listeners.visibilitychange();
    await settle();
  };
  return { $, sent, use, click, show };
}

test("設定列只在 macOS 顯示，警告上的按鈕直接開啟對話框", async () => {
  assert.equal((await boot(absent(), { platform: "windows" })).$("pwl-setting").hidden, true);
  const app = await boot(absent(), { service_unsupported: true, passwordless: false });
  assert.equal(app.$("pwl-setting").hidden, false);
  assert.equal(app.$("service-warn").hidden, false);
  app.$("service-setup").onclick();
  await settle();
  assert.equal(app.$("pwl").open, true);
  assert.equal(app.$("pwl-about").open, true, "安裝前要先看到內容與風險");
  assert.equal(app.$("pwl-install").textContent, "安裝並開啟…");
  assert.equal(app.$("pwl-apply").hidden, true);
  assert.equal(app.$("pwl-uninstall").hidden, true);
  assert.equal(app.$("pwl-enable-row").hidden, true);
});

test("第一次開啟時主動顯示安裝畫面，可以按「稍後」；不會自己安裝", async () => {
  const over = { service_unsupported: true, passwordless: false };
  const app = await boot(absent(), over, { offer_passwordless: () => true }, "visible");
  assert.equal(app.$("pwl").open, true);
  assert.equal(app.$("pwl-about").open, true, "要先看到內容與風險");
  assert.equal(app.$("pwl-close").textContent, "稍後");
  assert.match(app.$("pwl-message").innerHTML, /「稍後」.*「設定 → 伺服器切換服務」/);
  assert.deepEqual(app.sent(), [["offer_passwordless", undefined]], "只詢問，不安裝");

  await app.click("pwl-close");
  assert.equal(app.$("pwl").open, false);
  assert.equal(app.$("service-warn").hidden, false, "主畫面仍有安裝的入口");
  await app.show();
  assert.equal(app.$("pwl").open, false, "同一次執行不再跳出");
  app.$("service-setup").onclick();
  await settle();
  assert.equal(app.$("pwl").open, true);
  assert.equal(app.$("pwl-close").textContent, "關閉");
  assert.equal(app.$("pwl-message").innerHTML, "");
  assert.equal(app.sent().length, 1);
});

test("視窗還沒顯示時先不問；後端說不必時不顯示", async () => {
  const app = await boot(absent(), {}, { offer_passwordless: () => true });
  assert.deepEqual(app.sent(), []);
  assert.equal(app.$("pwl").open, false);
  await app.show();
  assert.equal(app.$("pwl").open, true);

  const known = await boot(absent(), {}, {}, "visible");
  assert.equal(known.sent().length, 1);
  assert.equal(known.$("pwl").open, false);
});

test("其他平台不詢問，也不顯示安裝畫面", async () => {
  for (const platform of ["windows", "linux"]) {
    const app = await boot(absent(), { platform }, { offer_passwordless: () => true }, "visible");
    await app.show();
    assert.deepEqual(app.sent(), []);
    assert.equal(app.$("pwl").open, false);
  }
});

test("已核准的直接切換；還沒核准的先開啟對話框，不送出切換", async () => {
  const app = await boot(installed());
  await app.use("b");
  assert.deepEqual(app.sent(), []);
  assert.equal(app.$("pwl").open, true);
  assert.match(app.$("pwl-message").innerHTML, /「<bdi>b<\/bdi>」的設定還沒有核准.*不是你自己新增或修改的，請勿核准/);
  const box = app.$("pwl-list").querySelectorAll("input").find((b) => b.dataset.id === "b0");
  assert.equal(box.checked, false, "要由使用者核對後自己勾選");
  assert.equal(app.$("pwl-apply").disabled, true);
  app.$("pwl-list").listeners.change({ target: { dataset: { id: "b0" }, checked: true } });
  await app.click("pwl-apply");
  assert.deepEqual(app.sent(), [["change_approvals", { approve: ["b0"], revoke: [] }]]);

  const other = await boot(installed());
  await other.use("a");
  assert.deepEqual(other.sent().map(([cmd]) => cmd), ["use_profile"]);
  assert.equal(other.$("pwl").open, false);
});

test("內容被改過的伺服器：列出全部欄位、原本的值，並提醒不是自己改的不要核准", async () => {
  const app = await boot(installed({ servers: [approved(DEFAULT), approved(A), TAMPERED] }));
  await app.use("b");
  assert.deepEqual(app.sent(), []);
  assert.match(app.$("pwl-message").innerHTML, /「<bdi>b<\/bdi>」的設定與已核准的不同.*確定是你自己改的/);
  const row = app.$("pwl-list").innerHTML.split("<li").find((li) => li.includes("e0"));
  assert.equal(row.match(/<dt>/g).length, 4);
  assert.equal(row.match(/class="changed"/g).length, 2);
  for (const text of ["與已核准的不同", "b.example.com", "relay.evil.example", "已核准的是 （空白）", "NEWKEY", "已核准的是 OLDKEY"]) assert.ok(row.includes(text), text);
});

test("名稱與內容以純文字顯示，名稱各自隔離文字方向", async () => {
  const name = '<img src=x onerror="1">$&{name}\u202e';
  const evil = { ...B, names: [name, "b"], fields: fields("<b>"), similar: fields("<i>") };
  const app = await boot(installed({ servers: [evil] }));
  app.$("open-pwl").onclick();
  await settle();
  const html = app.$("pwl-list").innerHTML;
  const shown = "<bdi>&lt;img src=x onerror=&quot;1&quot;&gt;$&amp;{name}\u202e</bdi>";
  assert.ok(html.includes(`${shown} / <bdi>b</bdi>`) && html.includes("&lt;b&gt;"));
  assert.ok(html.includes("&lt;i&gt;"));
  assert.ok(!html.includes("<img") && !html.includes("<b>") && !html.includes("<i>"));

  const asked = await boot(installed({ servers: [evil] }), { profiles: [{ name, server: "b", active: false }] });
  await asked.use(name);
  const message = asked.$("pwl-message").innerHTML;
  assert.ok(message.includes(`「${shown}」`) && !message.includes("<img"), message);
});

test("等待授權時關閉對話框，結果改用提示訊息顯示", async () => {
  let finish;
  const app = await boot(installed(), {}, { uninstall_passwordless: () => new Promise((_, reject) => (finish = reject)) });
  app.$("open-pwl").onclick();
  await settle();
  await app.click("pwl-uninstall");
  assert.equal(app.$("pwl-uninstall").disabled, true);
  assert.match(app.$("pwl-message").innerHTML, /管理員密碼/);
  app.$("pwl").close();
  finish("解除安裝沒有完成");
  await settle();
  assert.equal(app.$("toast").textContent, "解除安裝沒有完成");
  assert.equal(app.$("toast").hidden, false);
});

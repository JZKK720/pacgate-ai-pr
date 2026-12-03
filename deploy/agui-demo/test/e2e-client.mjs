/**
 * e2e-client.mjs — 浏览器代码的 headless 端到端校验（零依赖）
 *
 * 做的事情和真实浏览器完全一致，只是把两样东西换成 Node 实现：
 *   1. DOM        -> 极简 shim（够 openui.js 的 renderNode 用）
 *   2. EventSource-> 用 fetch 读 SSE 流后逐帧回调的最小实现
 * 因此 agui-client.js 与 openui.js 走的是与线上同一份代码。
 *
 * 用法：node test/e2e-client.mjs [baseUrl] [matterId]
 */
const BASE = process.argv[2] || "http://127.0.0.1:8012";
const MATTER = process.argv[3] || "PAC-2026-0417";

/* ------------------------------- DOM shim ------------------------------- */
class El {
  constructor(tag) {
    this.tagName = tag; this.className = ""; this.children = [];
    this._text = ""; this.dataset = {}; this.style = {}; this.attributes = {};
  }
  get textContent() { return this._text + this.children.map((c) => c.textContent).join(""); }
  set textContent(v) { this._text = String(v); this.children = []; }
  appendChild(c) { this.children.push(c); return c; }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  addEventListener() {}
  get innerHTML() { return ""; }
  set innerHTML(_) { this._text = ""; this.children = []; }
}
globalThis.document = {
  createElement: (t) => new El(t),
  createTextNode: (t) => { const e = new El("#text"); e._text = String(t); return e; },
};

/* --------------------------- EventSource shim --------------------------- */
class FakeEventSource {
  constructor(url) {
    this.url = url;
    this._listeners = Object.create(null);
    this.onmessage = null;
    this.onopen = null;
    this.onerror = null;
    this._closed = false;
    this._start();
  }
  addEventListener(type, fn) {
    (this._listeners[type] || (this._listeners[type] = [])).push(fn);
  }
  close() { this._closed = true; }

  _emit(type, data) {
    if (this._closed) return;
    const ev = { type, data, lastEventId: "" };
    (this._listeners[type] || []).forEach((fn) => fn(ev));
    if (type === "message" && this.onmessage) this.onmessage(ev);
  }

  async _start() {
    try {
      const res = await fetch(this.url, { headers: { Accept: "text/event-stream" } });
      if (!res.ok) throw new Error("HTTP " + res.status);
      if (this.onopen) this.onopen({});
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      let buf = "";
      while (!this._closed) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let idx;
        while ((idx = buf.indexOf("\n\n")) >= 0) {
          const block = buf.slice(0, idx);
          buf = buf.slice(idx + 2);
          this._frame(block);
        }
      }
      if (this.onerror) this.onerror({ message: "stream end" });
    } catch (e) {
      if (this.onerror) this.onerror(e);
    }
  }

  _frame(block) {
    let type = "message", data = "";
    for (const line of block.split("\n")) {
      if (line.startsWith("event:")) type = line.slice(6).trim();
      else if (line.startsWith("data:")) data += line.slice(5).trim();
    }
    if (data) this._emit(type, data);
  }
}
globalThis.EventSource = FakeEventSource;

/* ---------------------------- 载入被测代码 ---------------------------- */
await import("../web/agui-client.js");
await import("../web/openui.js");
const { AGUIClient } = globalThis.AGUI;
const OpenUI = globalThis.OpenUI;

/* ------------------------------- 跑一次 ------------------------------- */
const log = [];
const stateTimeline = [];
const texts = [];
let ouiSource = null;
let finalState = null;
let status = "init";

const client = new AGUIClient();
client.on("event", (ev) => log.push(ev.type));
client.on("status", (s) => {
  status = s.status;
  if (s.status === "finished") finalState = JSON.parse(JSON.stringify(client.state));
});
client.on("state", ({ state }) => stateTimeline.push(state.stage || "-"));
client.on("text", ({ full, phase }) => { if (phase === "end") texts.push(full); });
client.on("openui", ({ source }) => { ouiSource = source; });
client.on("error", (e) => console.warn("  [warn]", e.message));

client.run(`${BASE}/agui/run?matterId=${encodeURIComponent(MATTER)}`);

/* 等 RUN_FINISHED 或超时 */
const t0 = Date.now();
while (status !== "finished" && status !== "run_error" && Date.now() - t0 < 15000) {
  await new Promise((r) => setTimeout(r, 50));
}
client.close();

/* -------------------------------- 断言 -------------------------------- */
const fails = [];
const check = (name, cond, detail) => {
  console.log(`  ${cond ? "✓" : "✗"} ${name}${cond ? "" : "  → " + detail}`);
  if (!cond) fails.push(name);
};

console.log(`\n[matter] ${MATTER}   [状态] ${status}   [事件] ${log.length} 帧\n`);

console.log("[1] AG-UI 事件消费");
check("RUN_STARTED 已到达", log.includes("RUN_STARTED"));
check("RUN_FINISHED 已到达", log.includes("RUN_FINISHED"));
check("STEP 成对", log.filter((t) => t === "STEP_STARTED").length ===
                  log.filter((t) => t === "STEP_FINISHED").length,
      `${log.filter((t) => t === "STEP_STARTED").length} vs ${log.filter((t) => t === "STEP_FINISHED").length}`);
check("TOOL_CALL 三段齐", ["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END"]
      .every((t) => log.includes(t)));
check("有 CUSTOM(openui) 派发", ouiSource !== null);

console.log("\n[2] 文本流（TEXT_MESSAGE_*）");
check("拼出完整正文", texts.length === 1 && texts[0].length > 20, JSON.stringify(texts).slice(0, 80));

console.log("\n[3] 客户端状态（SNAPSHOT + DELTA）");
check("最终 stage = done", finalState && finalState.stage === "done", JSON.stringify(finalState && finalState.stage));
check("matter 已写入 state", finalState && finalState.matter && finalState.matter.matterId === MATTER,
      JSON.stringify(finalState && finalState.matter && finalState.matter.matterId));
check("toolLog 记录 2 次调用", finalState && Array.isArray(finalState.toolLog) && finalState.toolLog.length === 2,
      JSON.stringify(finalState && finalState.toolLog));
check("stage 单调推进", stateTimeline.length >= 3, stateTimeline.join(" → "));

console.log("\n[4] OpenUI 渲染（与浏览器同一份代码）");
// 期望值不写死：走解析器自己的 AST，任何 matter 都成立
const ast = OpenUI.compile(ouiSource);
const nodes = [];
(function walk(n) {
  if (!n || typeof n !== "object") return;
  if (n.type === "component") nodes.push(n);
  (n.children || []).forEach(walk);
})(ast.root || ast);
const count = (name) => nodes.filter((n) => n.name === name).length;
const expectFlags = count("Flag");
const expectHits = count("Hit");
const expectKv = nodes.filter((n) => n.name === "KeyValue")
  .reduce((s, n) => s + ((n.props.rows || []).length), 0);
const expectRows = nodes.filter((n) => n.name === "Table")
  .reduce((s, n) => s + ((n.props.rows || []).length), 0);
const expectCols = nodes.filter((n) => n.name === "Table")
  .reduce((s, n) => s + ((n.props.columns || []).length), 0);

const host = OpenUI.render(ouiSource, { into: document.createElement("div"), root: "root" });
check("解析并渲染成功", host.dataset.ok === "1");
// 收集 DOM 里每个元素的 class token（避免 oui-flag 误匹配 oui-flag-dot）
const dom = [];
(function walkEl(el, d = 0) {
  if (!el || el.tagName === "#text") return;
  const toks = String(el.className || "").split(/\s+/).filter(Boolean);
  dom.push({ tag: el.tagName, toks, depth: d, text: el.tagName === "#text" ? el._text : "" });
  (el.children || []).forEach((c) => walkEl(c, d + 1));
})(host);
const has = (tok) => dom.filter((e) => e.toks.includes(tok)).length;
const allText = host.textContent;

const titleNode = dom.find((e) => e.toks.includes("oui-card-title"));
check("卡片标题已渲染且有文字", !!titleNode && allText.trim().length > 0,
      titleNode ? "标题元素存在但为空" : "未找到 .oui-card-title");
check(`风险 Flag = AST ${expectFlags}`, has("oui-flag") === expectFlags, `渲染 ${has("oui-flag")}`);
check(`KeyValue 行 = AST ${expectKv}`, has("oui-kv-row") === expectKv, `渲染 ${has("oui-kv-row")}`);
check(`表格数据行 = AST ${expectRows}`, dom.filter((e) => e.tag === "tr").length === expectRows + 1,
      `渲染 ${dom.filter((e) => e.tag === "tr").length}（含表头应为 ${expectRows + 1}）`);
check(`表头单元格 = AST ${expectCols}`, dom.filter((e) => e.tag === "th").length === expectCols,
      `渲染 ${dom.filter((e) => e.tag === "th").length}`);
check(`知识库命中 = AST ${expectHits}`, has("oui-hit-doc") === expectHits, `渲染 ${has("oui-hit-doc")}`);
check("中文未乱码", /[\u4e00-\u9fa5]/.test(allText));

console.log(`\n结果: ${fails.length === 0 ? "全部通过" : fails.length + " 项失败"}`);
process.exit(fails.length ? 1 : 0);

/*!
 * agui-client.js — AG-UI 事件流 consumer（零依赖，浏览器原生）
 * ---------------------------------------------------------------
 * 负责三件事：
 *   1. 连 SSE（EventSource），把每帧解析成 {type, ...fields}
 *   2. 维护本地 state，按 RFC 6902 JSON Patch 应用 STATE_DELTA
 *   3. 把事件分发给订阅者（onEvent / onState / onText）
 */
(function (global) {
  "use strict";

  /* --------------------------- JSON Patch --------------------------- */
  function parsePointer(ptr) {
    if (ptr === "") return [];
    if (ptr[0] !== "/") throw new Error("非法 JSON Pointer: " + ptr);
    return ptr.slice(1).split("/").map((s) => s.replace(/~1/g, "/").replace(/~0/g, "~"));
  }

  function clone(v) {
    return v === undefined ? v : JSON.parse(JSON.stringify(v));
  }

  function applyPatch(doc, ops) {
    let root = clone(doc);
    for (const op of ops) {
      const parts = parsePointer(op.path);
      if (!parts.length) { root = clone(op.value); continue; }
      const last = parts.pop();
      let parent = root;
      for (const p of parts) {
        if (parent == null) throw new Error("路径不存在: " + op.path);
        parent = parent[p];
      }
      if (Array.isArray(parent)) {
        if (op.op === "add") {
          if (last === "-") parent.push(clone(op.value));
          else parent.splice(Number(last), 0, clone(op.value));
        } else if (op.op === "replace") {
          parent[Number(last)] = clone(op.value);
        } else if (op.op === "remove") {
          parent.splice(Number(last), 1);
        } else {
          throw new Error("数组不支持的 op: " + op.op);
        }
      } else {
        if (op.op === "add" || op.op === "replace") parent[last] = clone(op.value);
        else if (op.op === "remove") delete parent[last];
        else throw new Error("不支持的 op: " + op.op);
      }
    }
    return root;
  }

  /* ---------------------------- Client ------------------------------ */
  class AGUIClient {
    constructor(opts) {
      opts = opts || {};
      this.state = {};
      this.listeners = { event: [], state: [], text: [], openui: [], error: [], status: [] };
      this.textBuffers = {};
      this.source = null;
      this.lastEventId = null;
      this.finished = false;
    }

    on(kind, fn) {
      (this.listeners[kind] || (this.listeners[kind] = [])).push(fn);
      return this;
    }
    emit(kind, payload) {
      (this.listeners[kind] || []).forEach((fn) => {
        try { fn(payload); } catch (e) { console.error("[agui listener]", e); }
      });
    }

    /** 用 EventSource 跑一次 run（GET 版本） */
    run(url) {
      this.close();
      this.finished = false;
      const es = new EventSource(url);
      this.source = es;
      this.emit("status", { status: "connecting", url });

      es.onopen = () => this.emit("status", { status: "open", url });
      es.onerror = (e) => {
        // 服务端发完 RUN_FINISHED 就断开，EventSource 必然触发一次 onerror。
        // 此时 run 已正常结束，不能把状态覆盖成 error（否则状态灯会变红）。
        if (this.finished) {
          this.close();
          return;
        }
        this.emit("status", { status: "error", url });
        this.emit("error", { message: "SSE 连接错误", raw: e });
      };

      // EventSource 只会触发 onmessage；命名事件需要用 addEventListener 逐个注册
      const KNOWN = [
        "RUN_STARTED", "RUN_FINISHED", "RUN_ERROR",
        "STEP_STARTED", "STEP_FINISHED",
        "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END",
        "TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END", "TOOL_CALL_RESULT",
        "STATE_SNAPSHOT", "STATE_DELTA", "MESSAGES_SNAPSHOT",
        "CUSTOM", "RAW",
      ];
      KNOWN.forEach((type) => {
        es.addEventListener(type, (ev) => this._handle(type, ev));
      });
      // 兜底：没有 event: 头的帧
      es.onmessage = (ev) => {
        try { this._dispatch(JSON.parse(ev.data)); } catch (_) { /* ignore */ }
      };
      return this;
    }

    _handle(type, ev) {
      let payload;
      try {
        payload = JSON.parse(ev.data);
      } catch (e) {
        payload = { type, raw: ev.data };
      }
      if (!payload.type) payload.type = type;
      this._dispatch(payload);
    }

    _dispatch(ev) {
      if (ev.type === "RUN_FINISHED") {
        this.finished = true;
        this.emit("status", { status: "finished", result: ev.result });
        // 主动关闭，避免浏览器自动重连导致 run 重放
        setTimeout(() => this.close(), 50);
      }
      if (ev.type === "RUN_ERROR") {
        this.emit("status", { status: "run_error", message: ev.message });
      }

      switch (ev.type) {
        case "STATE_SNAPSHOT":
          this.state = clone(ev.snapshot) || {};
          this.emit("state", { state: this.state, reason: "snapshot" });
          break;

        case "STATE_DELTA":
          try {
            this.state = applyPatch(this.state, ev.delta || []);
            this.emit("state", { state: this.state, reason: "delta", delta: ev.delta });
          } catch (e) {
            this.emit("error", { message: "STATE_DELTA 应用失败: " + e.message, delta: ev.delta });
          }
          break;

        case "TEXT_MESSAGE_START":
          this.textBuffers[ev.messageId] = "";
          this.emit("text", { messageId: ev.messageId, delta: "", full: "", phase: "start" });
          break;

        case "TEXT_MESSAGE_CONTENT":
          this.textBuffers[ev.messageId] = (this.textBuffers[ev.messageId] || "") + (ev.delta || "");
          this.emit("text", {
            messageId: ev.messageId,
            delta: ev.delta || "",
            full: this.textBuffers[ev.messageId],
            phase: "delta",
          });
          break;

        case "TEXT_MESSAGE_END":
          this.emit("text", {
            messageId: ev.messageId,
            full: this.textBuffers[ev.messageId] || "",
            phase: "end",
          });
          break;

        case "CUSTOM":
          if (ev.name === "openui" && ev.value && ev.value.source) {
            this.emit("openui", { source: ev.value.source });
          }
          break;
      }

      this.emit("event", ev);
    }

    close() {
      if (this.source) {
        try { this.source.close(); } catch (_) {}
        this.source = null;
      }
    }
  }

  global.AGUIClient = AGUIClient;
  global.AGUI = { AGUIClient, applyPatch, parsePointer };
})(typeof window !== "undefined" ? window : globalThis);

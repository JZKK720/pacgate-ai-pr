/*!
 * openui.js — 最小可用的 OpenUI Lang 解析器 + 组件注册表（零依赖）
 * ------------------------------------------------------------------
 * 目标不是实现完整 OpenUI 规范，而是把 "DSL 文本 -> 组件树 -> DOM"
 * 这条链路跑通，并保留错误定位能力。
 *
 * 语法子集：
 *   stmt   := IDENT '=' value
 *   value  := call | array | STRING | NUMBER | IDENT(true|false|null) | IDENT(引用)
 *   call   := IDENT '(' [arg (',' arg)*] ')'
 *   arg    := (IDENT '=' value) | value
 *   array  := '[' [value (',' value)*] ']'
 */
(function (global) {
  "use strict";

  /* ----------------------------- Tokenizer ----------------------------- */
  const T = { STRING: "STRING", NUMBER: "NUMBER", IDENT: "IDENT", PUNC: "PUNC", EOF: "EOF" };

  function tokenize(src) {
    const out = [];
    let i = 0, line = 1, col = 1;
    const n = src.length;

    const push = (type, value, l, c) => out.push({ type, value, line: l, col: c });
    const adv = (k = 1) => {
      for (let j = 0; j < k; j++) {
        if (src[i] === "\n") { line++; col = 1; } else { col++; }
        i++;
      }
    };

    while (i < n) {
      const ch = src[i];

      // 空白
      if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") { adv(); continue; }

      // 注释
      if (ch === "#" || (ch === "/" && src[i + 1] === "/")) {
        while (i < n && src[i] !== "\n") adv();
        continue;
      }

      // 字符串
      if (ch === "'" || ch === '"') {
        const quote = ch, sl = line, sc = col;
        adv();
        let buf = "";
        while (i < n && src[i] !== quote) {
          if (src[i] === "\\") {
            const nx = src[i + 1];
            const map = { n: "\n", t: "\t", r: "\r", "\\": "\\", "'": "'", '"': '"' };
            buf += map[nx] !== undefined ? map[nx] : nx;
            adv(2);
          } else {
            buf += src[i];
            adv();
          }
        }
        if (i >= n) throw err("未闭合的字符串", sl, sc);
        adv(); // 收尾引号
        push(T.STRING, buf, sl, sc);
        continue;
      }

      // 数字
      if (/[0-9]/.test(ch) || (ch === "-" && /[0-9]/.test(src[i + 1] || ""))) {
        const sl = line, sc = col;
        let buf = "";
        while (i < n && /[0-9.\-eE+]/.test(src[i])) { buf += src[i]; adv(); }
        const num = Number(buf);
        if (Number.isNaN(num)) throw err("非法数字: " + buf, sl, sc);
        push(T.NUMBER, num, sl, sc);
        continue;
      }

      // 标识符
      if (/[A-Za-z_$]/.test(ch)) {
        const sl = line, sc = col;
        let buf = "";
        while (i < n && /[A-Za-z0-9_$.\-]/.test(src[i])) { buf += src[i]; adv(); }
        push(T.IDENT, buf, sl, sc);
        continue;
      }

      // 标点
      if ("()[],=".includes(ch)) {
        push(T.PUNC, ch, line, col);
        adv();
        continue;
      }

      throw err("无法识别的字符: " + JSON.stringify(ch), line, col);
    }

    push(T.EOF, null, line, col);
    return out;
  }

  function err(msg, line, col) {
    const e = new Error(`${msg} (行 ${line}, 列 ${col})`);
    e.line = line; e.col = col;
    return e;
  }

  /* ------------------------------ Parser ------------------------------ */
  function parse(src) {
    const toks = tokenize(src);
    let p = 0;
    const peek = () => toks[p];
    const next = () => toks[p++];
    const isPunc = (v) => peek().type === T.PUNC && peek().value === v;
    const expectPunc = (v) => {
      const t = next();
      if (t.type !== T.PUNC || t.value !== v) {
        throw err(`期望 '${v}'，实际 ${t.type} ${JSON.stringify(t.value)}`, t.line, t.col);
      }
      return t;
    };

    const scope = Object.create(null); // 变量表
    const roots = [];

    while (peek().type !== T.EOF) {
      // 允许空语句（例如多余逗号/换行）
      if (isPunc(",")) { next(); continue; }
      const nameTok = next();
      if (nameTok.type !== T.IDENT) {
        throw err(`语句应以变量名开头，实际 ${nameTok.type}`, nameTok.line, nameTok.col);
      }
      expectPunc("=");
      const node = parseValue();
      scope[nameTok.value] = node;
      roots.push({ name: nameTok.value, node });
      if (isPunc(",")) next();
    }

    return { roots, scope };

    function parseValue() {
      const t = peek();
      if (t.type === T.STRING) { next(); return { kind: "string", value: t.value }; }
      if (t.type === T.NUMBER) { next(); return { kind: "number", value: t.value }; }
      if (isPunc("[")) return parseArray();
      if (t.type === T.IDENT) {
        const id = t.value;
        if (id === "true" || id === "false") { next(); return { kind: "bool", value: id === "true" }; }
        if (id === "null" || id === "undefined") { next(); return { kind: "null", value: null }; }
        next();
        if (isPunc("(")) return parseCall(id, t);
        return { kind: "ref", name: id };
      }
      throw err(`无法解析的值: ${t.type} ${JSON.stringify(t.value)}`, t.line, t.col);
    }

    function parseArray() {
      const open = expectPunc("[");
      const items = [];
      while (!isPunc("]")) {
        items.push(parseValue());
        if (isPunc(",")) next();
        else if (!isPunc("]")) {
          const t = peek();
          throw err("数组元素之间缺少 ','", t.line, t.col);
        }
      }
      expectPunc("]");
      return { kind: "array", items, line: open.line, col: open.col };
    }

    function parseCall(name, nameTok) {
      expectPunc("(");
      const args = [], kwargs = {};
      while (!isPunc(")")) {
        // 关键字参数: IDENT '=' value
        if (peek().type === T.IDENT && toks[p + 1] &&
            toks[p + 1].type === T.PUNC && toks[p + 1].value === "=") {
          const key = next().value;
          next(); // '='
          kwargs[key] = parseValue();
        } else {
          args.push(parseValue());
        }
        if (isPunc(",")) next();
        else if (!isPunc(")")) {
          const t = peek();
          throw err("参数之间缺少 ','", t.line, t.col);
        }
      }
      expectPunc(")");
      return { kind: "call", name, args, kwargs, line: nameTok.line, col: nameTok.col };
    }
  }

  /* ----------------------------- Evaluator ---------------------------- */
  // 把 AST 求值成纯数据树（call -> {type:'component', name, props, children}）
  function evaluate(ast) {
    const scope = ast.scope;
    const seen = new Set();

    function ev(node, depth) {
      if (depth > 64) throw new Error("求值深度超限，可能存在循环引用");
      switch (node.kind) {
        case "string": case "number": case "bool": case "null":
          return node.value;
        case "ref": {
          if (!(node.name in scope)) throw new Error("未定义的引用: " + node.name);
          if (seen.has(node.name)) throw new Error("循环引用: " + node.name);
          seen.add(node.name);
          const v = ev(scope[node.name], depth + 1);
          seen.delete(node.name);
          return v;
        }
        case "array":
          return node.items.map((x) => ev(x, depth + 1));
        case "call": {
          const props = {};
          for (const k in node.kwargs) props[k] = ev(node.kwargs[k], depth + 1);
          const pos = node.args.map((a) => ev(a, depth + 1));
          // 约定：第一个位置参数是 title/label，第二个若是数组则是 children
          let title = null, children = [];
          for (const a of pos) {
            if (Array.isArray(a) && children.length === 0 && a.length &&
                a[0] && typeof a[0] === "object" && a[0].type === "component") {
              children = a;
            } else if (title === null && (typeof a === "string" || typeof a === "number")) {
              title = a;
            } else if (Array.isArray(a) && (props.rows === undefined)) {
              props.rows = a;
            } else if (title === null) {
              title = a;
            }
          }
          return { type: "component", name: node.name, props, title, children };
        }
        default:
          throw new Error("未知节点: " + node.kind);
      }
    }

    const result = {};
    for (const r of ast.roots) result[r.name] = ev(r.node, 0);
    return result;
  }

  /* ------------------------- Component registry ----------------------- */
  const registry = Object.create(null);

  function h(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = String(text);
    return el;
  }

  function mountChildren(node, container, depth) {
    (node.children || []).forEach((c) => {
      if (c && c.type === "component") container.appendChild(renderNode(c, depth + 1));
      else if (c !== null && c !== undefined) container.appendChild(h("span", "oui-text", String(c)));
    });
  }

  function register(name, fn) { registry[name] = fn; }

  register("Card", (node, depth) => {
    const el = h("div", "oui-card");
    if (node.title) el.appendChild(h("div", "oui-card-title", node.title));
    mountChildren(node, el, depth);
    return el;
  });

  register("Header", (node) => h("div", "oui-header", node.title));

  register("Badge", (node) => {
    const tone = node.props.tone || "neutral";
    const el = h("span", "oui-badge oui-tone-" + tone, node.title);
    return el;
  });

  register("KeyValue", (node) => {
    const wrap = h("div", "oui-kv");
    const rows = node.props.rows || [];
    rows.forEach((r) => {
      const row = h("div", "oui-kv-row");
      row.appendChild(h("span", "oui-kv-k", r[0]));
      row.appendChild(h("span", "oui-kv-v", r[1]));
      wrap.appendChild(row);
    });
    return wrap;
  });

  register("Section", (node, depth) => {
    const el = h("section", "oui-section");
    if (node.title) el.appendChild(h("div", "oui-section-title", node.title));
    mountChildren(node, el, depth);
    return el;
  });

  register("Flag", (node) => {
    const sev = node.props.severity || "medium";
    const el = h("div", "oui-flag oui-sev-" + sev);
    el.appendChild(h("span", "oui-flag-dot"));
    el.appendChild(h("span", "oui-flag-label", node.title));
    el.appendChild(h("span", "oui-flag-sev", sev));
    return el;
  });

  register("Table", (node) => {
    const cols = node.props.columns || [];
    const rows = node.props.rows || [];
    const table = h("table", "oui-table");
    if (cols.length) {
      const thead = h("thead");
      const tr = h("tr");
      cols.forEach((c) => tr.appendChild(h("th", null, c)));
      thead.appendChild(tr);
      table.appendChild(thead);
    }
    const tbody = h("tbody");
    rows.forEach((r) => {
      const tr = h("tr");
      (Array.isArray(r) ? r : [r]).forEach((c) => tr.appendChild(h("td", null, c)));
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    return table;
  });

  register("Hit", (node) => {
    const el = h("div", "oui-hit");
    el.appendChild(h("span", "oui-hit-doc", node.title));
    if (node.props.score !== undefined) {
      const bar = h("span", "oui-hit-bar");
      const fill = h("span", "oui-hit-fill");
      fill.style.width = Math.max(0, Math.min(1, Number(node.props.score))) * 100 + "%";
      bar.appendChild(fill);
      el.appendChild(bar);
      el.appendChild(h("span", "oui-hit-score", Number(node.props.score).toFixed(2)));
    }
    if (node.props.note) el.appendChild(h("span", "oui-hit-note", node.props.note));
    return el;
  });

  register("Text", (node) => h("p", "oui-text", node.title));
  register("Divider", () => h("hr", "oui-divider"));

  function renderNode(node, depth) {
    const fn = registry[node.name];
    if (fn) return fn(node, depth || 0);
    // 未知组件：降级为可见的占位块，而不是静默失败
    const el = h("div", "oui-unknown");
    el.appendChild(h("div", "oui-unknown-name", "<" + node.name + "> 未注册组件"));
    const pre = h("pre", "oui-unknown-props",
      JSON.stringify({ title: node.title, props: node.props }, null, 2));
    el.appendChild(pre);
    if (node.children && node.children.length) mountChildren(node, el, depth || 0);
    return el;
  }

  /* ------------------------------ Public API -------------------------- */
  const OpenUI = {
    tokenize,
    parse,
    evaluate,
    renderNode,
    register,
    /** 一步到位：源码 -> DOM（失败时返回带错误信息的节点） */
    render(src, opts) {
      const host = (opts && opts.into) || document.createElement("div");
      try {
        const ast = parse(src);
        const tree = evaluate(ast);
        const rootName = (opts && opts.root) || "root";
        const root = tree[rootName];
        if (!root) throw new Error(`找不到根变量 '${rootName}'`);
        host.innerHTML = "";
        host.appendChild(renderNode(root));
        host.dataset.ok = "1";
      } catch (e) {
        host.dataset.ok = "0";
        host.innerHTML = "";
        const box = h("div", "oui-error");
        box.appendChild(h("div", "oui-error-title", "OpenUI 解析失败"));
        box.appendChild(h("pre", null, String(e.message || e)));
        host.appendChild(box);
        if (opts && opts.throwOnError) throw e;
      }
      return host;
    },
    /** 只编译不渲染，返回组件树（方便测试） */
    compile(src) {
      return evaluate(parse(src));
    },
  };

  global.OpenUI = OpenUI;
})(typeof window !== "undefined" ? window : globalThis);

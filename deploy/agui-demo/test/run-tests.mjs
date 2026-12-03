/**
 * 无浏览器环境下的逻辑测试：parser / evaluator / JSON Patch
 * 运行: node test/run-tests.mjs
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import vm from "node:vm";

const here = dirname(fileURLToPath(import.meta.url));
const web = join(here, "..", "web");

// 在共享上下文里执行两个 UMD 文件，模拟浏览器全局
const ctx = vm.createContext({ console, JSON, Math, Number, String, Array, Object });
vm.runInContext(readFileSync(join(web, "openui.js"), "utf8"), ctx);
vm.runInContext(readFileSync(join(web, "agui-client.js"), "utf8"), ctx);

const { OpenUI, AGUI } = ctx;
let pass = 0, fail = 0;
const ok = (name, cond, extra) => {
  if (cond) { pass++; console.log("  ✓ " + name); }
  else { fail++; console.log("  ✗ " + name + (extra ? "  → " + extra : "")); }
};

console.log("\n[1] tokenizer");
{
  const t = OpenUI.tokenize(`root = Card('标题', [Badge('ok', tone='success')])`);
  ok("产出 token", t.length > 10, "len=" + t.length);
  ok("字符串解码", t.some(x => x.type === "STRING" && x.value === "标题"));
  ok("结尾 EOF", t[t.length - 1].type === "EOF");
}
{
  let threw = false;
  try { OpenUI.tokenize("root = '未闭合"); } catch (e) { threw = /未闭合/.test(e.message); }
  ok("未闭合字符串报错并带位置", threw);
}

console.log("\n[2] parser + evaluator");
{
  const tree = OpenUI.compile(`
    badge = Badge('sanitized', tone='success')
    kv = KeyValue(rows=[['客户','某某科技'],['标的额','¥ 12,400,000']])
    root = Card('Matter 卡片', [badge, kv])
  `);
  ok("根节点是组件", tree.root && tree.root.type === "component");
  ok("根组件名 Card", tree.root.name === "Card");
  ok("title 抽取", tree.root.title === "Matter 卡片", tree.root.title);
  ok("children 数量 2", tree.root.children.length === 2, tree.root.children.length);
  ok("引用解析 (badge)", tree.root.children[0].name === "Badge");
  ok("kwargs tone", tree.root.children[0].props.tone === "success");
  ok("嵌套数组 rows", Array.isArray(tree.root.children[1].props.rows));
  ok("rows 值正确", tree.root.children[1].props.rows[0][1] === "某某科技");
}
{
  const tree = OpenUI.compile(`root = Table(columns=['日期','事件'], rows=[['2026-09-18','立案受理']])`);
  ok("Table columns", tree.root.props.columns.length === 2);
  ok("Table rows 归入 props", tree.root.props.rows[0][1] === "立案受理");
}
{
  let threw = "";
  try { OpenUI.compile("root = Card("); } catch (e) { threw = e.message; }
  ok("括号不闭合报错并带行列", threw.length > 0 && /行 \d+, 列 \d+/.test(threw), threw);
}
{
  let threw = "";
  try { OpenUI.compile("root = Badge('x', tone="); } catch (e) { threw = e.message; }
  ok("参数截断报错", threw.length > 0, threw);
}
{
  let threw = "";
  try { OpenUI.compile("a = b\nroot = a"); } catch (e) { threw = e.message; }
  ok("未定义引用报错", /未定义/.test(threw), threw);
}

console.log("\n[3] JSON Patch (RFC 6902 子集)");
{
  const base = { matter: null, stage: "idle", toolLog: [] };
  const out = AGUI.applyPatch(base, [
    { op: "replace", path: "/matter", value: { id: "PAC-1" } },
    { op: "replace", path: "/stage", value: "resolved" },
    { op: "add", path: "/toolLog/-", value: { tool: "read_memory" } },
    { op: "add", path: "/toolLog/-", value: { tool: "kb_search" } },
    { op: "add", path: "/matter/documents", value: 47 },
  ]);
  ok("replace 对象字段", out.matter.id === "PAC-1");
  ok("replace 字符串", out.stage === "resolved");
  ok("add 数组尾部 /-", out.toolLog.length === 2, out.toolLog.length);
  ok("add 深层字段", out.matter.documents === 47);
  ok("原对象未被修改", base.matter === null);
}
{
  const out = AGUI.applyPatch({ a: [1, 2, 3] }, [{ op: "remove", path: "/a/1" }]);
  ok("remove 数组元素", JSON.stringify(out.a) === "[1,3]", JSON.stringify(out.a));
}
{
  const out = AGUI.applyPatch({ "a/b": 1 }, [{ op: "replace", path: "/a~1b", value: 2 }]);
  ok("JSON Pointer 转义 ~1", out["a/b"] === 2);
}

console.log("\n[4] 端到端：真实 OpenUI 源（来自服务端渲染器）");
{
  const src = `root = Card('某某科技 诉 前员工 竞业限制纠纷', [
  Header('PAC-2026-0417 · Litigation · L5'),
  Badge('sanitized', tone='success'),
  KeyValue(rows=[['客户','某某科技有限公司'],['标的额','¥ 12,400,000']]),
  Section('风险', [
    Flag('R-07 管辖异议风险', severity='medium'),
    Flag('R-12 证据链缺环', severity='high'),
  ]),
  Table(columns=['日期','事件'], rows=[['2026-09-18','立案受理']]),
  Section('知识库命中', [
    Hit('竞业限制协议_2024.pdf', score=0.91, note='第 7 条 违约金'),
  ]),
])`;
  const tree = OpenUI.compile(src);
  ok("复杂嵌套可解析", tree.root.name === "Card");
  ok("Section 内 Flag 数量", tree.root.children[3].children.length === 2);
  ok("Hit 浮点 score", tree.root.children[5].children[0].props.score === 0.91);
  ok("中文与标点保真", tree.root.title.includes("竞业限制纠纷"));
}

console.log(`\n结果: ${pass} 通过, ${fail} 失败\n`);
process.exit(fail ? 1 : 0);

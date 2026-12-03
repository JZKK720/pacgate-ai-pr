require("../web/openui.js");
const O = globalThis.OpenUI;
console.log("API:", Object.keys(O).join(", "));
const cases = {
  "未知组件": 'root = Card("t", [Mystery("x")])',
  "未知属性": 'root = Card("t", [Badge("ok", tone="success", zzz=1)])',
  "缺右括号": 'root = Card("t", [',
  "空数组": 'root = Card("t", [])',
  "转义引号": 'root = Card("a\\"b", [])',
  "裸字符串参数": 'root = Card(t, [])',
  "空源码": '',
};
for (const [k, src] of Object.entries(cases)) {
  try {
    const ast = O.parse(src);
    console.log(`  ${k}: OK  root=${ast.name || ast.type}`);
  } catch (e) {
    console.log(`  ${k}: THROW ${String(e.message).slice(0, 70)}`);
  }
}

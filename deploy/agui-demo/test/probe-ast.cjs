require("../web/openui.js");
const O = globalThis.OpenUI;
const src = 'root = Card("标题", [Badge("ok", tone="success"), Mystery("x")])';
const ast = O.parse(src);
console.log("AST:", JSON.stringify(ast, null, 2).slice(0, 900));
console.log("\n--- evaluate 未知组件 ---");
try {
  const tree = O.evaluate(ast);
  console.log("OK", JSON.stringify(tree).slice(0, 300));
} catch (e) {
  console.log("THROW:", String(e.message).slice(0, 200));
}
console.log("\n--- render 到假 DOM ---");
const host = { innerHTML: "", appendChild() {}, dataset: {}, setAttribute() {}, classList: { add() {} } };
try {
  O.render(host, src);
  console.log("OK dataset.ok =", host.dataset.ok);
  console.log("innerHTML 片段:", String(host.innerHTML).slice(0, 200));
} catch (e) {
  console.log("THROW:", String(e.message).slice(0, 160));
}

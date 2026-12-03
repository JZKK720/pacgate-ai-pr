/**
 * OpenUI Lang subset used by pacgate AG-UI demos: `name = Call(arg, key=val, ...)`
 * statements producing a single component at the `root` binding. No eval, no
 * imports, no network. Unknown components render a visible placeholder rather
 * than failing the whole tree, so a typo in a spec is debuggable in the UI.
 */

export type OpenUiNode =
  | { kind: "string"; value: string }
  | { kind: "number"; value: number }
  | { kind: "bool"; value: boolean }
  | { kind: "null"; value: null }
  | { kind: "ref"; name: string }
  | { kind: "array"; items: OpenUiNode[] }
  | { kind: "call"; name: string; args: OpenUiNode[]; kwargs: Record<string, OpenUiNode>; line: number };

export interface OpenUiComponent {
  type: "component";
  name: string;
  props: Record<string, unknown>;
  title?: string | number;
  children: OpenUiComponent[];
}

export type OpenUiValue = string | number | boolean | null | OpenUiValue[] | OpenUiComponent;

export interface ParseResult {
  root: OpenUiComponent;
  warnings: string[];
}

export class OpenUiSyntaxError extends Error {
  line: number;
  constructor(message: string, line: number) {
    super(`${message} (line ${line})`);
    this.name = "OpenUiSyntaxError";
    this.line = line;
  }
}

type Token =
  | { type: "string" | "number" | "ident" | "punct" | "eof"; value: string; line: number };

const PUNCT = new Set(["(", ")", "[", "]", ",", "="]);

function tokenize(source: string): Token[] {
  const tokens: Token[] = [];
  let i = 0;
  let line = 1;
  const push = (type: Token["type"], value: string) => tokens.push({ type, value, line });

  while (i < source.length) {
    const ch = source[i]!;
    if (ch === "\n") { line += 1; i += 1; continue; }
    if (ch === " " || ch === "\t" || ch === "\r") { i += 1; continue; }
    if (ch === "#" || (ch === "/" && source[i + 1] === "/")) {
      while (i < source.length && source[i] !== "\n") i += 1;
      continue;
    }
    if (ch === "'" || ch === '"') {
      const quote = ch;
      const startLine = line;
      i += 1;
      let buf = "";
      while (i < source.length && source[i] !== quote) {
        const c = source[i]!;
        if (c === "\\") {
          const next = source[i + 1];
          if (next === undefined) break;
          const map: Record<string, string> = { n: "\n", t: "\t", r: "\r", "\\": "\\", "'": "'", '"': '"' };
          buf += map[next] ?? next;
          i += 2;
          continue;
        }
        if (c === "\n") line += 1;
        buf += c;
        i += 1;
      }
      if (i >= source.length) throw new OpenUiSyntaxError("unterminated string", startLine);
      i += 1;
      push("string", buf);
      continue;
    }
    if (/[0-9]/.test(ch) || (ch === "-" && /[0-9]/.test(source[i + 1] ?? ""))) {
      const start = i;
      if (ch === "-") i += 1;
      while (i < source.length && /[0-9._eE+-]/.test(source[i]!)) i += 1;
      const raw = source.slice(start, i);
      const value = Number(raw);
      if (Number.isNaN(value)) throw new OpenUiSyntaxError(`invalid number ${raw}`, line);
      push("number", raw);
      continue;
    }
    if (/[A-Za-z_$]/.test(ch)) {
      const start = i;
      while (i < source.length && /[A-Za-z0-9_$.\-]/.test(source[i]!)) i += 1;
      push("ident", source.slice(start, i));
      continue;
    }
    if (PUNCT.has(ch)) { push("punct", ch); i += 1; continue; }
    throw new OpenUiSyntaxError(`unexpected character ${JSON.stringify(ch)}`, line);
  }
  tokens.push({ type: "eof", value: "", line });
  return tokens;
}

export function parseOpenUi(source: string): OpenUiNode {
  const tokens = tokenize(source);
  let pos = 0;
  const peek = () => tokens[pos]!;
  const next = () => tokens[pos++]!;
  const expectPunct = (value: string): Token => {
    const token = next();
    if (token.type !== "punct" || token.value !== value) {
      throw new OpenUiSyntaxError(`expected '${value}', got ${token.type} ${JSON.stringify(token.value)}`, token.line);
    }
    return token;
  };
  const isPunct = (value: string) => peek().type === "punct" && peek().value === value;

  const scope = new Map<string, OpenUiNode>();
  let root: OpenUiNode | null = null;

  const parseValue = (): OpenUiNode => {
    const token = peek();
    if (token.type === "string") { next(); return { kind: "string", value: token.value }; }
    if (token.type === "number") { next(); return { kind: "number", value: Number(token.value) }; }
    if (token.type === "ident") {
      const name = token.value;
      if (name === "true" || name === "false") { next(); return { kind: "bool", value: name === "true" }; }
      if (name === "null" || name === "undefined") { next(); return { kind: "null", value: null }; }
      const start = token.line;
      next();
      if (isPunct("(")) return parseCall(name, start);
      return { kind: "ref", name };
    }
    if (isPunct("[")) return parseArray();
    throw new OpenUiSyntaxError(`cannot parse value starting with ${token.type} ${JSON.stringify(token.value)}`, token.line);
  };

  const parseArray = (): OpenUiNode => {
    const start = next(); // [
    const items: OpenUiNode[] = [];
    while (!isPunct("]")) {
      if (peek().type === "eof") throw new OpenUiSyntaxError("unterminated array literal", start.line);
      items.push(parseValue());
      if (isPunct(",")) { next(); continue; }
      if (!isPunct("]")) {
        const bad = peek();
        throw new OpenUiSyntaxError("expected ',' or ']' in array", bad.line);
      }
    }
    next(); // ]
    return { kind: "array", items };
  };

  const parseCall = (name: string, line: number): OpenUiNode => {
    expectPunct("(");
    const args: OpenUiNode[] = [];
    const kwargs: Record<string, OpenUiNode> = {};
    while (!isPunct(")")) {
      if (peek().type === "eof") throw new OpenUiSyntaxError("unterminated call arguments", line);
      const maybeName = peek();
      if (maybeName.type === "ident" && tokens[pos + 1]?.type === "punct" && tokens[pos + 1]?.value === "=") {
        const key = next().value;
        next(); // =
        kwargs[key] = parseValue();
      } else {
        args.push(parseValue());
      }
      if (isPunct(",")) { next(); continue; }
      if (!isPunct(")")) {
        const bad = peek();
        throw new OpenUiSyntaxError("expected ',' or ')' in call arguments", bad.line);
      }
    }
    next(); // )
    return { kind: "call", name, args, kwargs, line };
  };

  while (peek().type !== "eof") {
    if (isPunct(",")) { next(); continue; }
    const nameToken = next();
    if (nameToken.type !== "ident") {
      throw new OpenUiSyntaxError(`expected a binding name, got ${nameToken.type}`, nameToken.line);
    }
    expectPunct("=");
    const value = parseValue();
    scope.set(nameToken.value, value);
    if (nameToken.value === "root") root = value;
    if (isPunct(",")) next();
  }

  if (!root) throw new OpenUiSyntaxError("no `root = ...` binding found", 1);
  return evaluate(root, scope, []);
}

function evaluate(node: OpenUiNode, scope: Map<string, OpenUiNode>, stack: string[]): OpenUiNode {
  switch (node.kind) {
    case "array":
      return { kind: "array", items: node.items.map((item) => evaluate(item, scope, stack)) };
    case "call": {
      const args = node.args.map((arg) => evaluate(arg, scope, stack));
      const kwargs: Record<string, OpenUiNode> = {};
      for (const [key, value] of Object.entries(node.kwargs)) {
        kwargs[key] = evaluate(value, scope, stack);
      }
      return { ...node, args, kwargs };
    }
    case "ref": {
      if (stack.includes(node.name)) throw new OpenUiSyntaxError(`cyclic reference to ${node.name}`, 0);
      const target = scope.get(node.name);
      if (!target) return { kind: "string", value: `<${node.name}?>` };
      return evaluate(target, scope, [...stack, node.name]);
    }
    default:
      return node;
  }
}

function isComponentArray(node: OpenUiNode): node is Extract<OpenUiNode, { kind: "array" }> {
  return node.kind === "array" && node.items.every((item) => item.kind === "call");
}

function toValue(node: OpenUiNode): OpenUiValue {
  switch (node.kind) {
    case "string": return node.value;
    case "number": return node.value;
    case "bool": return node.value;
    case "null": return null;
    case "ref": return node.name;
    case "array": return node.items.map(toValue);
    case "call": return toComponent(node);
  }
}

export function toComponent(node: Extract<OpenUiNode, { kind: "call" }>): OpenUiComponent {
  const props: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(node.kwargs)) {
    props[key] = toValue(value);
  }
  let title: string | number | undefined;
  const children: OpenUiComponent[] = [];
  for (const arg of node.args) {
    if (isComponentArray(arg)) {
      for (const item of arg.items) {
        if (item.kind === "call") children.push(toComponent(item));
      }
      continue;
    }
    if (title === undefined && (arg.kind === "string" || arg.kind === "number")) {
      title = arg.value;
      continue;
    }
    if (title === undefined && arg.kind === "number") {
      title = arg.value;
      continue;
    }
    if (arg.kind === "ref") {
      children.push({ type: "component", name: arg.name, props: {}, children: [] });
      continue;
    }
    // Unassigned positional argument: expose it as `value` for simple components.
    if (props.value === undefined) props.value = toValue(arg);
  }
  return { type: "component", name: node.name, props, ...(title !== undefined ? { title } : {}), children };
}

export function evaluateOpenUi(source: string): ParseResult {
  const rootNode = parseOpenUi(source);
  if (rootNode.kind !== "call") {
    return { root: { type: "component", name: "Text", props: { value: nodeToPlainString(rootNode) }, children: [] }, warnings: ["root binding was not a component call"] };
  }
  return { root: toComponent(rootNode), warnings: [] };
}

function nodeToPlainString(node: OpenUiNode): string {
  if (node.kind === "string") return node.value;
  if (node.kind === "number" || node.kind === "bool") return String(node.value);
  return "";
}

/**
 * Minimal RFC 6902 JSON Patch implementation covering the subset AG-UI
 * STATE_DELTA emits: add/replace/remove on objects and arrays, including
 * the "-" array append sentinel. `move`, `copy` and `test` are implemented
 * because the spec permits them and a server that sends one should not
 * silently corrupt state.
 *
 * Paths are JSON Pointers (RFC 6901). `~0` -> `~`, `~1` -> `/`.
 */

import type { JsonPatchOperation } from "./types";

export function parseJsonPointer(pointer: string): string[] {
  if (pointer === "") return [];
  if (pointer[0] !== "/") {
    throw new Error(`invalid JSON Pointer (must start with /): ${pointer}`);
  }
  return pointer
    .slice(1)
    .split("/")
    .map((segment) => segment.replace(/~1/g, "/").replace(/~0/g, "~"));
}

function clone<T>(value: T): T {
  return value === undefined ? value : (JSON.parse(JSON.stringify(value)) as T);
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  try {
    return JSON.stringify(a) === JSON.stringify(b);
  } catch {
    return false;
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function applyOne(
  root: unknown,
  op: JsonPatchOperation,
): unknown {
  const parts = parseJsonPointer(op.path);

  if (parts.length === 0) {
    if (op.op === "remove") return undefined;
    if (op.op === "add" || op.op === "replace" || op.op === "test") {
      if (op.op === "test") {
        if (!deepEqual(root, op.value)) {
          throw new Error("JSON Patch test failed at document root");
        }
        return root;
      }
      return clone(op.value);
    }
    if (op.op === "move" || op.op === "copy") {
      const from = parseJsonPointer(op.from ?? "");
      const value = readPath(root, from);
      if (value === undefined && op.op === "move") {
        throw new Error("JSON Patch move source does not exist");
      }
      const next = applyOne(root, { op: "add", path: op.path, value: clone(value) });
      return op.op === "move"
        ? applyOne(next, { op: "remove", path: op.from ?? "" })
        : next;
    }
    throw new Error(`unsupported JSON Patch op: ${op.op as string}`);
  }

  const parentParts = parts.slice(0, -1);
  const key = parts[parts.length - 1]!;
  const parent = readPath(root, parentParts);

  if (Array.isArray(parent)) {
    if (op.op === "add") {
      if (key === "-") {
        parent.push(clone(op.value));
        return root;
      }
      const index = Number(key);
      if (!Number.isInteger(index) || index < 0 || index > parent.length) {
        throw new Error(`invalid array index in JSON Pointer: ${op.path}`);
      }
      parent.splice(index, 0, clone(op.value));
      return root;
    }
    const index = Number(key);
    if (!Number.isInteger(index) || index < 0 || index >= parent.length) {
      throw new Error(`invalid array index in JSON Pointer: ${op.path}`);
    }
    if (op.op === "replace") {
      parent[index] = clone(op.value);
      return root;
    }
    if (op.op === "remove") {
      parent.splice(index, 1);
      return root;
    }
    if (op.op === "test") {
      if (!deepEqual(parent[index], op.value)) {
        throw new Error(`JSON Patch test failed at ${op.path}`);
      }
      return root;
    }
    if (op.op === "move" || op.op === "copy") {
      const from = parseJsonPointer(op.from ?? "");
      const value = readPath(root, from);
      if (value === undefined && op.op === "move") {
        throw new Error("JSON Patch move source does not exist");
      }
      let next = applyOne(root, {
        op: "add",
        path: op.path,
        value: clone(value),
      });
      if (op.op === "move") {
        next = applyOne(next, { op: "remove", path: op.from ?? "" });
      }
      return next;
    }
    throw new Error(`unsupported JSON Patch op: ${op.op as string}`);
  }

  if (isObject(parent)) {
    if (op.op === "add" || op.op === "replace") {
      parent[key] = clone(op.value);
      return root;
    }
    if (op.op === "remove") {
      delete parent[key];
      return root;
    }
    if (op.op === "test") {
      if (!deepEqual(parent[key], op.value)) {
        throw new Error(`JSON Patch test failed at ${op.path}`);
      }
      return root;
    }
    if (op.op === "move" || op.op === "copy") {
      const from = parseJsonPointer(op.from ?? "");
      const value = readPath(root, from);
      if (value === undefined && op.op === "move") {
        throw new Error("JSON Patch move source does not exist");
      }
      let next = applyOne(root, {
        op: "add",
        path: op.path,
        value: clone(value),
      });
      if (op.op === "move") {
        next = applyOne(next, { op: "remove", path: op.from ?? "" });
      }
      return next;
    }
    throw new Error(`unsupported JSON Patch op: ${op.op as string}`);
  }

  throw new Error(`JSON Pointer path does not resolve to an object/array: ${op.path}`);
}

function readPath(root: unknown, parts: string[]): unknown {
  let current = root;
  for (const part of parts) {
    if (current === null || current === undefined) return undefined;
    if (Array.isArray(current)) {
      const index = part === "-" ? current.length : Number(part);
      if (!Number.isInteger(index)) return undefined;
      current = current[index];
      continue;
    }
    if (typeof current === "object") {
      current = (current as Record<string, unknown>)[part];
      continue;
    }
    return undefined;
  }
  return current;
}

export function applyJsonPatch(
  base: unknown,
  operations: readonly JsonPatchOperation[],
): unknown {
  let document = clone(base);
  for (const op of operations) {
    if (!op || typeof op !== "object" || typeof op.op !== "string") {
      throw new Error("each JSON Patch operation must be an object with an op");
    }
    if (typeof op.path !== "string") {
      throw new Error("each JSON Patch operation requires a string path");
    }
    document = applyOne(document, op);
  }
  return document;
}

export function applyStateDelta(
  base: unknown,
  delta: unknown,
): unknown {
  if (!Array.isArray(delta)) {
    throw new Error("STATE_DELTA delta must be a JSON Patch array");
  }
  return applyJsonPatch(base, delta as JsonPatchOperation[]);
}

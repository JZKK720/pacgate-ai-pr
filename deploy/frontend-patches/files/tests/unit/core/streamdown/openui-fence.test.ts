import { describe, expect, it } from "@rstest/core";

import {
  hasOpenUiFence,
  splitOpenUiFences,
} from "@/core/streamdown/openui-fence";

describe("splitOpenUiFences", () => {
  it("returns a single markdown segment when no fence is present", () => {
    expect(splitOpenUiFences("## Title\n\nbody")).toEqual([
      { type: "markdown", source: "## Title\n\nbody" },
    ]);
  });

  it("extracts a closed openui fence with surrounding markdown", () => {
    const input = [
      "Intro paragraph.",
      "",
      "```openui",
      "root = Card([hdr])",
      'hdr = CardHeader("A", "B")',
      "```",
      "",
      "Trailing note.",
    ].join("\n");

    const segments = splitOpenUiFences(input);
    expect(segments.map((s) => s.type)).toEqual(["markdown", "openui", "markdown"]);
    expect(segments[1]).toMatchObject({
      type: "openui",
      source: 'root = Card([hdr])\nhdr = CardHeader("A", "B")',
      incomplete: false,
    });
    expect(segments[0]).toMatchObject({ type: "markdown", source: "Intro paragraph.\n\n" });
    expect(segments[2]).toMatchObject({ type: "markdown", source: "\nTrailing note." });
  });

  it("treats an unterminated fence as an incomplete openui segment that runs to EOF", () => {
    const input = "before\n\n```openui\nroot = Card(";
    const segments = splitOpenUiFences(input);
    expect(segments).toHaveLength(2);
    expect(segments[1]).toMatchObject({
      type: "openui",
      source: "root = Card(",
      incomplete: true,
    });
  });

  it("does not match non-openui fences", () => {
    const input = "```ts\nconst x = 1;\n```\n";
    expect(splitOpenUiFences(input)).toEqual([{ type: "markdown", source: input }]);
    expect(hasOpenUiFence(input)).toBe(false);
  });

  it("handles multiple openui fences independently", () => {
    const input = [
      "```openui",
      "root = A",
      "```",
      "middle",
      "```openui",
      "root = B",
      "```",
    ].join("\n");
    const segments = splitOpenUiFences(input);
    expect(segments.map((s) => s.type)).toEqual([
      "openui",
      "markdown",
      "openui",
    ]);
    expect(segments[0]).toMatchObject({ source: "root = A" });
    expect(segments[2]).toMatchObject({ source: "root = B" });
  });

  it("ignores an openui fence marker indented four spaces or more", () => {
    const input = "    ```openui\n    root = X\n    ```\n";
    expect(splitOpenUiFences(input)).toEqual([{ type: "markdown", source: input }]);
  });

  it("supports an info string after the language tag", () => {
    const input = "```openui title=\"Matter\"\nroot = A\n```\n";
    const segments = splitOpenUiFences(input);
    expect(segments[0]).toMatchObject({ type: "openui", source: "root = A" });
  });
});

import { describe, expect, it } from "vitest";
import { activeFilters, type Filter } from "./filters";

describe("filters in words (pattern 8b)", () => {
  const filters: Filter[] = [
    { kind: "select", name: "project", label: "Project", all: "All projects", options: [{ value: "shop", label: "shop" }] },
    { kind: "select", name: "state", label: "State", all: "Any state", options: [{ value: "failed", label: "Failed" }] },
    { kind: "search", name: "by", label: "By", apply: "enter" },
  ];
  it("names each set filter with its value's words", () => {
    expect(activeFilters(filters, { state: "failed", by: "lee-m" })).toBe("State: Failed · By: lee-m");
    expect(activeFilters(filters, { project: "gone" })).toBe("Project: gone");
    expect(activeFilters(filters, {})).toBe("");
  });
});

export type Filter =
  | { kind: "select"; name: string; label: string; options: readonly { value: string; label: string }[]; all: string }
  /**
   * `apply`: "pause" filters 300 ms after typing stops (a search the list matches as you type);
   * "enter" on Enter or when the field loses focus, for an exact value such as a login.
   */
  | { kind: "search"; name: string; label: string; apply: "pause" | "enter"; placeholder?: string };

export type Values = Readonly<Record<string, string | undefined>>;

/** The filters that are set, in words: "State: Failed · By: lee-m" (pattern 8b). */
export function activeFilters(filters: readonly Filter[], values: Values): string {
  return filters
    .flatMap((f) => {
      const v = values[f.name];
      if (!v) return [];
      const label = f.kind === "select" ? (f.options.find((o) => o.value === v)?.label ?? v) : v;
      return [`${f.label}: ${label}`];
    })
    .join(" · ");
}

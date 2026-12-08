"use client";

import { Button } from "@halite/ui";
import { usePathname } from "next/navigation";
import { useEffect, useRef, useState } from "react";
import { activeFilters, type Filter, type Values } from "@/lib/filters";
import { usePending } from "./pending";

export type { Filter };
import styles from "./filter-bar.module.css";

/**
 * Filters for a list (pattern 8b): each applies as it's chosen, and all of them live in the URL,
 * so a filtered view can be shared and is kept on Back. Changing a filter starts the list again
 * from the newest (drops the `before` cursor). Below 600 px the bar is one [Filter] button,
 * with the count when set, that opens a sheet, and the active values in words beside it.
 */
export function FilterBar({ filters, values }: { filters: readonly Filter[]; values: Values }) {
  const pathname = usePathname();
  const { replace } = usePending();
  const sheet = useRef<HTMLDialogElement>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  useEffect(() => {
    if (sheetOpen && !sheet.current?.open) sheet.current?.showModal();
  }, [sheetOpen]);
  const set = (name: string, value: string) => {
    const next = new URLSearchParams();
    for (const [k, v] of Object.entries(values)) if (v && k !== "before" && k !== name) next.set(k, v);
    if (value) next.set(name, value);
    const query = next.toString();
    replace(query ? `${pathname}?${query}` : pathname);
  };
  const clear = () => replace(pathname);
  const count = filters.filter((f) => values[f.name]).length;
  const fields = () =>
    filters.map((f) =>
      f.kind === "select" ? (
        <label key={f.name} className={styles.field}>
          <span className={styles.label}>{f.label}</span>
          <select className={styles.control} value={values[f.name] ?? ""} onChange={(e) => set(f.name, e.target.value)}>
            <option value="">{f.all}</option>
            {f.options.map((o) => (
              <option key={o.value} value={o.value}>
                {o.label}
              </option>
            ))}
          </select>
        </label>
      ) : (
        <Search key={f.name} filter={f} value={values[f.name] ?? ""} onChange={(v) => set(f.name, v)} />
      ),
    );
  const clearButton = count ? (
    <Button variant="quiet" size="compact" onPress={clear}>
      Clear filters
    </Button>
  ) : null;
  const summary = activeFilters(filters, values);
  return (
    <div className={styles.wrap}>
      <div className={styles.bar} role="search" aria-label="Filters">
        {fields()}
        {clearButton ? <div className={styles.clear}>{clearButton}</div> : null}
      </div>
      <div className={styles.compact}>
        <Button variant="secondary" size="compact" onPress={() => setSheetOpen(true)} aria-haspopup="dialog">
          {count ? `Filter (${count})` : "Filter"}
        </Button>
        {summary ? <span className={`${styles.summary} detail`}>{summary}</span> : null}
      </div>
      <dialog ref={sheet} className={styles.sheet} aria-labelledby="filter-sheet-title" onClose={() => setSheetOpen(false)}>
        {sheetOpen ? (
          <>
        <div className={styles.sheetHead}>
          <h2 id="filter-sheet-title" className="title-section">
            Filters
          </h2>
          <Button variant="quiet" size="compact" onPress={() => sheet.current?.close()}>
            Done
          </Button>
        </div>
        <div className={styles.sheetFields} role="search" aria-label="Filters">
          {fields()}
        </div>
        {clearButton}
          </>
        ) : null}
      </dialog>
    </div>
  );
}

function Search({ filter, value, onChange }: { filter: Extract<Filter, { kind: "search" }>; value: string; onChange: (v: string) => void }) {
  const [text, setText] = useState(value);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => setText(value), [value]);
  useEffect(() => () => clearTimeout(timer.current), []);
  const apply = (v: string) => {
    if (v.trim() !== value) onChange(v.trim());
  };
  return (
    <label className={`${styles.field} ${styles.search}`}>
      <span className={styles.label}>{filter.label}</span>
      <input
        className={styles.control}
        type="search"
        value={text}
        {...(filter.placeholder ? { placeholder: filter.placeholder } : {})}
        onChange={(e) => {
          const v = e.target.value;
          setText(v);
          if (filter.apply === "pause") {
            clearTimeout(timer.current);
            timer.current = setTimeout(() => apply(v), 300);
          } else if (v === "" && value) {
            // Clearing the field (its × button) shows everything again at once.
            apply(v);
          }
        }}
        onKeyDown={(e) => {
          if (filter.apply === "enter" && e.key === "Enter") apply(text);
        }}
        onBlur={() => {
          if (filter.apply === "enter") apply(text);
        }}
      />
    </label>
  );
}

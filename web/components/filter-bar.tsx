"use client";

import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { useEffect, useRef, useState } from "react";
import styles from "./filter-bar.module.css";

export type Filter =
  | { kind: "select"; name: string; label: string; options: readonly { value: string; label: string }[]; all: string }
  | { kind: "search"; name: string; label: string };

/**
 * Filters for a list (pattern 8b): each applies as it's chosen, the search after a 300 ms pause,
 * and all of them live in the URL, so a filtered view can be shared and is kept on Back. Changing a
 * filter starts the list again from the newest (drops the `before` cursor).
 */
export function FilterBar({ filters }: { filters: readonly Filter[] }) {
  const router = useRouter();
  const pathname = usePathname();
  const params = useSearchParams();
  const set = (name: string, value: string) => {
    const next = new URLSearchParams(params.toString());
    if (value) next.set(name, value);
    else next.delete(name);
    next.delete("before");
    const query = next.toString();
    router.replace(query ? `${pathname}?${query}` : pathname, { scroll: false });
  };
  const any = filters.some((f) => params.get(f.name));
  return (
    <div className={styles.bar} role="search" aria-label="Filters">
      {filters.map((f) =>
        f.kind === "select" ? (
          <label key={f.name} className={styles.field}>
            <span className={styles.label}>{f.label}</span>
            <select className={styles.control} value={params.get(f.name) ?? ""} onChange={(e) => set(f.name, e.target.value)}>
              <option value="">{f.all}</option>
              {f.options.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label}
                </option>
              ))}
            </select>
          </label>
        ) : (
          <Search key={f.name} label={f.label} value={params.get(f.name) ?? ""} onChange={(v) => set(f.name, v)} />
        ),
      )}
      {any ? (
        <button
          type="button"
          className={styles.clear}
          onClick={() => router.replace(pathname, { scroll: false })}
        >
          Clear filters
        </button>
      ) : null}
    </div>
  );
}

function Search({ label, value, onChange }: { label: string; value: string; onChange: (v: string) => void }) {
  const [text, setText] = useState(value);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => setText(value), [value]);
  useEffect(() => () => clearTimeout(timer.current), []);
  return (
    <label className={styles.field}>
      <span className={styles.label}>{label}</span>
      <input
        className={styles.control}
        type="search"
        value={text}
        onChange={(e) => {
          const v = e.target.value;
          setText(v);
          clearTimeout(timer.current);
          timer.current = setTimeout(() => onChange(v.trim()), 300);
        }}
      />
    </label>
  );
}

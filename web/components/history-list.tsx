"use client";

import { Button } from "@halite/ui";
import { Status } from "@/components/status";
import { useEffect, useRef, useState } from "react";
import { AppLink, TextLink } from "@/components/app-link";
import { JobTitle } from "@/components/job-title";
import { Busy } from "@/components/pending";
import table from "@/components/table.module.css";
import { When } from "@/components/when";
import type { Api } from "@/lib/api";
import type { HistoryQuery } from "@/lib/history";
import { duration, jobStatus } from "@/lib/jobs";
import { olderJobs } from "@/lib/refresh";
import styles from "./history-list.module.css";

type Column = "project" | "by" | "took";
const OPTIONAL: readonly { id: Column; label: string }[] = [
  { id: "project", label: "Project" },
  { id: "by", label: "By" },
  { id: "took", label: "Took" },
];

/**
 * CD-6's list (pattern 8): the table from 600 px, with What, State and When always and Project,
 * By and Took behind [Columns] until 840 px; the compact list below 600 px. "Show older jobs"
 * appends the next page below and keeps its cursor in the URL, so Back and a reload come back to
 * the same place. Focus stays on the button; the list growing below it is the change.
 */
export function HistoryList({ initial, next: firstNext, query, now }: { initial: Api["Job"][]; next: string | null; query: HistoryQuery; now: number }) {
  const [items, setItems] = useState(initial);
  const [next, setNext] = useState(firstNext);
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const [ended, setEnded] = useState(false);
  const [shown, setShown] = useState<ReadonlySet<Column>>(new Set());
  const endRef = useRef<HTMLParagraphElement>(null);
  const firstNew = useRef<number | null>(null);
  const moveFocus = useRef(false);

  const older = async () => {
    if (!next) return;
    setLoading(true);
    setFailed(false);
    const r = await olderJobs(query, next).catch(() => null);
    setLoading(false);
    if (!r || "problem" in r) {
      setFailed(true);
      return;
    }
    firstNew.current = r.data.items[0]?.id ?? null;
    const url = new URL(window.location.href);
    url.searchParams.set("before", next);
    window.history.replaceState(window.history.state, "", url);
    setItems((old) => [...old, ...r.data.items]);
    setNext(r.data.next);
    if (!r.data.next) {
      // The button goes away: focus moves on to what replaced it.
      setEnded(r.data.items.length === 0);
      moveFocus.current = true;
    }
  };

  // After the new rows are on the page (not before React has committed them).
  useEffect(() => {
    if (!moveFocus.current) return;
    moveFocus.current = false;
    // The table or the list, whichever is shown at this width.
    const link = [...document.querySelectorAll<HTMLElement>(`[data-job="${firstNew.current}"] a`)].find((a) => a.offsetParent !== null);
    (link ?? endRef.current)?.focus();
  }, [items, next, ended]);

  const hidden = OPTIONAL.filter((c) => !shown.has(c.id)).map((c) => styles[`hide-${c.id}`] ?? "");
  const newest = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) if (v && k !== "before") newest.set(k, v);

  return (
    <Busy busyClassName={styles.busy ?? ""}>
      <div className={`${table.medium} ${styles.list} ${hidden.join(" ")}`}>
        <details className={styles.columns}>
          <summary className={styles.columnsButton}>Columns</summary>
          <fieldset className={styles.columnsMenu}>
            <legend className={styles.hidden}>Columns to show</legend>
            {OPTIONAL.map((c) => (
              <label key={c.id} className={`${styles.columnChoice} body`}>
                <input
                  type="checkbox"
                  checked={shown.has(c.id)}
                  onChange={(e) => {
                    const s = new Set(shown);
                    if (e.target.checked) s.add(c.id);
                    else s.delete(c.id);
                    setShown(s);
                  }}
                />
                {c.label}
              </label>
            ))}
          </fieldset>
        </details>
        <div className={`${table.panel} ${table.tableOnly}`}>
          <table className={`${table.table} ${styles.dense}`}>
            <thead>
              <tr>
                <th scope="col">What</th>
                <th scope="col" className={styles.project}>
                  Project
                </th>
                <th scope="col">State</th>
                <th scope="col" className={styles.by}>
                  By
                </th>
                <th scope="col">When</th>
                <th scope="col" className={styles.took}>
                  Took
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((j) => {
                const s = jobStatus(j.state, j.abandoned_by);
                return (
                  <tr key={j.id} data-job={j.id}>
                    <td className={table.fill}>
                      <AppLink className={table.key} href={`/jobs/${j.id}`}>
                        <JobTitle job={j} />
                      </AppLink>
                    </td>
                    <td className={styles.project}>
                      <span className={`${table.truncate} ${styles.projectName}`} title={j.project}>
                        {j.project}
                      </span>
                    </td>
                    <td className={table.nowrap}>
                      <Status kind={s.kind} word={s.word} />
                    </td>
                    <td className={`${table.nowrap} ${styles.by}`}>{j.by}</td>
                    <td className={table.nowrap}>
                      <When at={j.started_at} now={now} />
                    </td>
                    <td className={`${table.nowrap} ${styles.took}`}>{j.duration_ms === null ? <span className={table.muted}>—</span> : duration(j.duration_ms)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        <div className={`${table.panel} ${table.listOnly}`}>
          <ul className={table.list}>
            {items.map((j) => {
              const s = jobStatus(j.state, j.abandoned_by);
              return (
                <li key={j.id} className={table.item} data-job={j.id}>
                  <AppLink className={table.key} href={`/jobs/${j.id}`} aria-describedby={`job-${j.id}-detail`}>
                    <JobTitle job={j} />
                  </AppLink>
                  <span id={`job-${j.id}-detail`} className={`${table.muted} detail`}>
                    {s.word} · {j.by} · <When at={j.started_at} now={now} />
                    {j.duration_ms === null ? null : ` · ${duration(j.duration_ms)}`}
                  </span>
                </li>
              );
            })}
          </ul>
        </div>
      </div>
      {next ? (
        <div className={table.more}>
          <Button variant="secondary" pending={loading} pendingLabel="Loading…" onPress={() => void older()}>
            Show older jobs
          </Button>
          {failed ? <p className={`${styles.failed} detail`}>Couldn&apos;t load older jobs. Try again in a moment.</p> : null}
        </div>
      ) : ended ? (
        <p ref={endRef} tabIndex={-1} className={`${table.more} body`}>
          No older jobs. <TextLink href={newest.size ? `/history?${newest}` : "/history"}>Back to the newest</TextLink>
        </p>
      ) : null}
    </Busy>
  );
}

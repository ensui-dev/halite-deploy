"use client";

import { Button } from "@halite/ui";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Api } from "@/lib/api";
import styles from "./output.module.css";

/** Quiet time before the tail says "Waiting for output…" (pattern 7). */
const SILENT_MS = 10_000;

type Props = {
  lines: Api["LogLine"][];
  /** The log's first seq: line numbers count from it, so they stay true in a window. */
  base: number;
  /** Lines before the first one shown exist (the page holds the last 2,000 at first, L-1). */
  hasEarlier: boolean;
  /** Loads 2,000 earlier lines; resolves false if it couldn't. */
  onEarlier: () => Promise<boolean>;
  /** The job may still change (waiting, running or lost): Follow and the quiet tail apply. */
  inProgress: boolean;
  /** Lost: the quiet tail waits for the server to reconnect (L-6). */
  lost: boolean;
  project: string;
  /** The whole output as a file, from the server (not the lines held here). */
  fileHref: string;
};

/**
 * A job's output (pattern 7). The header has the "Output" heading, then [Follow] (on by default,
 * only while the job may still change), Jump to first error and Copy, and Wrap lines last.
 * Scrolling up turns Follow off and new lines arrive below without moving the view. The output is
 * a `log` that's never announced: state changes are said by the page's status text only.
 */
export function Output({ lines, base, hasEarlier, onEarlier, inProgress, lost, project, fileHref }: Props) {
  const box = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(true);
  const [unseen, setUnseen] = useState(0);
  const [wrap, setWrap] = useState(true);
  const [copy, setCopy] = useState<"idle" | "copied" | "failed">("idle");
  const [copiedCount, setCopiedCount] = useState(0);
  const [silent, setSilent] = useState(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const [earlierFailed, setEarlierFailed] = useState(false);
  const seen = useRef({ count: lines.length, first: lines[0]?.seq });
  const keep = useRef<number | null>(null);

  // New lines: keep the end in view when following, otherwise count them. Earlier lines added at
  // the top keep the view where it was.
  useLayoutEffect(() => {
    const el = box.current;
    const prev = seen.current;
    seen.current = { count: lines.length, first: lines[0]?.seq };
    if (!el) return;
    if (keep.current !== null && prev.first !== lines[0]?.seq) {
      el.scrollTop += el.scrollHeight - keep.current;
      keep.current = null;
      return;
    }
    const added = lines.length - prev.count;
    if (follow && inProgress) el.scrollTop = el.scrollHeight;
    else if (added > 0 && inProgress) setUnseen((n) => n + added);
  }, [lines, follow, inProgress]);

  // Open at the newest line.
  useLayoutEffect(() => {
    const el = box.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, []);

  useEffect(() => {
    setSilent(false);
    if (!inProgress) return;
    const t = setTimeout(() => setSilent(true), SILENT_MS);
    return () => clearTimeout(t);
  }, [lines.length, inProgress]);

  const onScroll = () => {
    const el = box.current;
    if (!el || !inProgress) return;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 4;
    setFollow(atEnd);
    if (atEnd) setUnseen(0);
  };

  const toggleFollow = () => {
    if (follow) {
      setFollow(false);
      return;
    }
    setUnseen(0);
    setFollow(true);
  };

  const firstError = lines.findIndex((l) => l.stream === "stderr");
  const jumpToError = () => {
    const el = box.current;
    const line = el?.querySelector<HTMLElement>(`[data-seq="${lines[firstError]?.seq}"]`);
    if (!el || !line) return;
    setFollow(false);
    el.scrollTop = line.offsetTop - el.offsetTop - el.clientHeight / 3;
    el.focus();
  };

  const doCopy = async () => {
    const text = lines.map((l) => l.text).join("\n") + (lines.length ? "\n" : "");
    let done: "copied" | "failed" = "copied";
    try {
      await navigator.clipboard.writeText(text);
      setCopiedCount(lines.length);
    } catch {
      done = "failed";
    }
    setCopy(done);
    setTimeout(() => setCopy("idle"), done === "failed" ? 4_000 : 2_000);
  };

  const showEarlier = async () => {
    setLoadingEarlier(true);
    setEarlierFailed(false);
    keep.current = box.current?.scrollHeight ?? null;
    const ok = await onEarlier();
    if (!ok) {
      keep.current = null;
      setEarlierFailed(true);
    }
    setLoadingEarlier(false);
  };

  const count = (n: number) => `${n.toLocaleString("en-GB")} ${n === 1 ? "line" : "lines"}`;
  const tail = lost ? `Waiting for ${project} to reconnect…` : "Waiting for output…";

  return (
    <section className={styles.section} aria-labelledby="output-heading">
      <div className={styles.header}>
        <h2 id="output-heading" className={`${styles.heading} title-section`}>
          Output
        </h2>
        {lines.length ? (
          <div className={styles.bar}>
            {inProgress ? (
              <Button variant="quiet" size="compact" className={styles.follow ?? ""} aria-pressed={follow} onPress={toggleFollow}>
                {!follow && unseen ? `${unseen.toLocaleString("en-GB")} new ${unseen === 1 ? "line" : "lines"} · Follow` : "Follow"}
              </Button>
            ) : null}
            <span className={styles.textActions}>
              {firstError >= 0 ? (
                <>
                  <button type="button" className={styles.textButton} onClick={jumpToError}>
                    Jump to first error
                  </button>
                  <span aria-hidden="true">·</span>
                </>
              ) : null}
              <button type="button" className={styles.textButton} onClick={() => void doCopy()}>
                <span aria-live="polite">{copy === "copied" ? `Copied ${count(copiedCount)}` : copy === "failed" ? "Couldn't copy. Select the text instead." : "Copy"}</span>
              </button>
            </span>
            <label className={`${styles.wrap} detail`}>
              <input type="checkbox" checked={wrap} onChange={(e) => setWrap(e.target.checked)} />
              Wrap lines
            </label>
          </div>
        ) : null}
      </div>
      {lines.length === 0 ? (
        <div className={`${styles.box} ${styles.empty}`}>
          <p className={`${styles.none} detail`}>{inProgress ? (silent ? tail : "No output yet.") : "No output."}</p>
        </div>
      ) : (
        <div className={styles.frame}>
          {hasEarlier ? (
            <p className={`${styles.window} detail`}>
              {`Showing the last ${count(lines.length)}. `}
              <button type="button" className={styles.textButton} onClick={() => void showEarlier()} disabled={loadingEarlier}>
                {loadingEarlier ? "Loading…" : "Show earlier lines"}
              </button>
              <span aria-hidden="true"> · </span>
              <a className={styles.textButton} href={fileHref} download>
                Download output
              </a>
              {earlierFailed ? <span> Couldn&apos;t load them. Try again in a moment.</span> : null}
            </p>
          ) : null}
          <div
            ref={box}
            className={`${styles.box} ${wrap ? styles.wrapped : ""} mono`}
            role="log"
            aria-live="off"
            aria-label="Output"
            tabIndex={0}
            onScroll={onScroll}
          >
            {lines.map((l) => (
              <div key={l.seq} data-seq={l.seq} className={`${styles.line} ${l.stream === "stderr" ? styles.stderr : ""}`}>
                <span className={styles.number} aria-hidden="true">
                  {l.seq - base + 1}
                </span>
                <span className={styles.text}>
                  {l.stream === "stderr" ? <span className={styles.hidden}>error: </span> : null}
                  {l.text}
                </span>
              </div>
            ))}
            {inProgress && silent ? <div className={`${styles.tail} detail`}>{tail}</div> : null}
          </div>
        </div>
      )}
    </section>
  );
}

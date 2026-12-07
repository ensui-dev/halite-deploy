"use client";

import { Button } from "@halite/ui";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Api } from "@/lib/api";
import styles from "./output.module.css";

/** Quiet time before the tail says "Waiting for output…" (pattern 7). */
const SILENT_MS = 10_000;

/**
 * A job's output (pattern 7). Follow keeps the newest line in view; scrolling up turns it off and
 * new lines arrive below without moving the view. The output is a `log` that's never announced:
 * state changes are said by the page's status text only.
 */
export function Output({ lines, running, fileName }: { lines: Api["LogLine"][]; running: boolean; fileName: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(true);
  const [unseen, setUnseen] = useState(0);
  const [wrap, setWrap] = useState(true);
  const [copied, setCopied] = useState(false);
  const [silent, setSilent] = useState(false);
  const seen = useRef(lines.length);

  // New lines: keep the end in view when following, otherwise count them.
  useLayoutEffect(() => {
    const added = lines.length - seen.current;
    seen.current = lines.length;
    const el = box.current;
    if (!el) return;
    if (follow) el.scrollTop = el.scrollHeight;
    else if (added > 0) setUnseen((n) => n + added);
  }, [lines.length, follow]);

  useEffect(() => {
    setSilent(false);
    if (!running) return;
    const t = setTimeout(() => setSilent(true), SILENT_MS);
    return () => clearTimeout(t);
  }, [lines.length, running]);

  const onScroll = () => {
    const el = box.current;
    if (!el) return;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 4;
    setFollow(atEnd);
    if (atEnd) setUnseen(0);
  };

  const backToEnd = () => {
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

  const text = () => lines.map((l) => l.text).join("\n") + (lines.length ? "\n" : "");
  const download = () => {
    const url = URL.createObjectURL(new Blob([text()], { type: "text/plain;charset=utf-8" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = fileName;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  };
  const copy = async () => {
    await navigator.clipboard.writeText(text());
    setCopied(true);
    setTimeout(() => setCopied(false), 2_000);
  };

  if (lines.length === 0) {
    return <p className={`${styles.none} detail`}>{running ? (silent ? "Waiting for output…" : "No output yet.") : "No output."}</p>;
  }

  return (
    <div className={styles.output}>
      <div className={styles.bar}>
        {firstError >= 0 ? (
          <Button variant="quiet" size="compact" onPress={jumpToError}>
            Jump to first error
          </Button>
        ) : null}
        <Button variant="quiet" size="compact" onPress={download}>
          Download output
        </Button>
        <Button variant="quiet" size="compact" onPress={() => void copy()}>
          {copied ? "Copied" : "Copy"}
        </Button>
        <label className={`${styles.wrap} detail`}>
          <input type="checkbox" checked={wrap} onChange={(e) => setWrap(e.target.checked)} />
          Wrap lines
        </label>
      </div>
      <div
        ref={box}
        className={`${styles.box} ${wrap ? styles.wrapped : ""} mono`}
        role="log"
        aria-live="off"
        aria-label="Output"
        tabIndex={0}
        onScroll={onScroll}
      >
        {lines.map((l, i) => (
          <div key={l.seq} data-seq={l.seq} className={`${styles.line} ${l.stream === "stderr" ? styles.stderr : ""}`}>
            <span className={styles.number} aria-hidden="true">
              {i + 1}
            </span>
            <span className={styles.text}>
              {l.stream === "stderr" ? <span className={styles.hidden}>error: </span> : null}
              {l.text}
            </span>
          </div>
        ))}
        {running && silent ? <div className={`${styles.tail} detail`}>Waiting for output…</div> : null}
      </div>
      {!follow ? (
        <div className={styles.follow}>
          <Button variant="secondary" size="compact" onPress={backToEnd}>
            {unseen ? `${unseen} new ${unseen === 1 ? "line" : "lines"} · Follow` : "Follow"}
          </Button>
        </div>
      ) : null}
    </div>
  );
}

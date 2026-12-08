import { Status as SharedStatus, StatusGlyph as SharedGlyph, type StatusKind } from "@halite/ui";
import type { ReactNode } from "react";
import styles from "./status.module.css";

/*
 * halite-common's status glyph and status, with room for the running glyph's turning arc (R-4).
 * The arc is drawn 0.15em outside the glyph, so without it "Running" sat closer to its glyph than
 * the other words do. Shared: the same gap belongs in @halite/ui's own status styles.
 */

/** The glyph alone, beside its word. */
export function StatusGlyph({ kind }: { kind: StatusKind }) {
  return kind === "running" ? (
    <span className={styles.running}>
      <SharedGlyph kind="running" />
    </span>
  ) : (
    <SharedGlyph kind={kind} />
  );
}

/** Glyph and word, with an optional detail line (pattern 6). */
export function Status({ kind, word, detail }: { kind: StatusKind; word: string; detail?: ReactNode }) {
  const status = <SharedStatus kind={kind} word={word} {...(detail === undefined ? {} : { detail })} />;
  return kind === "running" ? <span className={styles.runningStatus}>{status}</span> : status;
}

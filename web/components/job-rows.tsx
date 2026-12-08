import type { StatusKind } from "@halite/ui";
import { StatusGlyph } from "@/components/status";
import { useId, type ReactNode } from "react";
import { AppLink } from "@/components/app-link";
import { JobTitle } from "@/components/job-title";
import { When } from "@/components/when";
import type { Api } from "@/lib/api";
import { duration, jobStatus } from "@/lib/jobs";
import styles from "./job-rows.module.css";

/**
 * One row (CD-2, pattern 6): the glyph, the title linking to its target, one detail line, and an
 * optional quiet action at the end. The link is described by the detail line, so it reads as one
 * sentence: "Deploy v1.5.0 to vclubroom-prod, link, Succeeded, by lee-m, 3 min ago".
 */
export function Row({ glyph, href, title, detail, action }: { glyph: StatusKind; href: string; title: ReactNode; detail: ReactNode; action?: { href: string; label: string } }) {
  const id = useId();
  return (
    <li className={styles.row}>
      <span className={styles.glyph}>
        <StatusGlyph kind={glyph} />
      </span>
      <AppLink className={`${styles.title} title-row`} href={href} aria-describedby={id}>
        {title}
      </AppLink>
      <p id={id} className={`${styles.detail} detail`}>
        {detail}
      </p>
      {action ? (
        <AppLink className={styles.action} href={action.href}>
          {action.label}
        </AppLink>
      ) : null}
    </li>
  );
}

export function Rows({ children }: { children: ReactNode }) {
  return <ul className={styles.rows}>{children}</ul>;
}

/** Jobs as rows: the title (its action), then the word, who started it, when, and how long it took. */
export function JobRows({ jobs, now }: { jobs: readonly Api["Job"][]; now: number }) {
  return (
    <Rows>
      {jobs.map((j) => {
        const s = jobStatus(j.state, j.abandoned_by);
        return (
          <Row
            key={j.id}
            glyph={s.kind}
            href={`/jobs/${j.id}`}
            title={<JobTitle job={j} />}
            detail={
              <>
                {s.word} · by {j.by} · <When at={j.started_at} now={now} />
                {j.duration_ms === null ? null : ` · took ${duration(j.duration_ms)}`}
              </>
            }
          />
        );
      })}
    </Rows>
  );
}

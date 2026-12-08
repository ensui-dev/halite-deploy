import { Status } from "@halite/ui";
import { When } from "@/components/when";
import type { Api } from "@/lib/api";
import { duration, jobStatus, jobTitle } from "@/lib/jobs";
import styles from "./job-rows.module.css";
import { AppLink } from "@/components/app-link";

/**
 * Jobs as pattern 6 rows: the title (its action) links to the job, then glyph and word, who
 * started it, when, and how long it took.
 */
export function JobRows({ jobs, now }: { jobs: readonly Api["Job"][]; now: number }) {
  return (
    <ul className={styles.rows}>
      {jobs.map((j) => {
        const s = jobStatus(j.state, j.abandoned_by);
        return (
          <li key={j.id} className={styles.row}>
            <AppLink className={styles.title} href={`/jobs/${j.id}`}>
              {jobTitle(j)}
            </AppLink>
            <span className="detail">
              <Status kind={s.kind} word={s.word} /> · by {j.by} · <When at={j.started_at} now={now} />
              {j.duration_ms === null ? null : ` · took ${duration(j.duration_ms)}`}
            </span>
          </li>
        );
      })}
    </ul>
  );
}

import type { Api } from "@/lib/api";
import { titleParts } from "@/lib/jobs";
import styles from "./job-title.module.css";

/**
 * A job's title as its action (pattern 6), "Deploy v1.5.0 to vclubroom-prod", with the version and
 * the project each kept whole where they fit, so lines break at the spaces first.
 */
export function JobTitle({ job, suffix }: { job: Pick<Api["Job"], "kind" | "version" | "project">; suffix?: string }) {
  return (
    <span className={styles.title}>
      {titleParts(job).map((p, i) =>
        p.name ? (
          <span key={i} className={styles.part}>
            {p.text}
          </span>
        ) : (
          <span key={i}>{p.text}</span>
        ),
      )}
      {suffix ? ` ${suffix}` : null}
    </span>
  );
}

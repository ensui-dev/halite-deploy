import { ErrorPanel, PageHeader, Section, Skeleton } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { OverviewLive } from "@/components/overview";
import styles from "@/components/overview.module.css";
import { loadOverview } from "@/lib/overview";

export const metadata: Metadata = { title: "Overview" };

/**
 * CD-2: in five seconds, is anything wrong, and what needs me? Summary before detail. Promotions
 * waiting for approval ("Waiting for you") come with the approvals API.
 */
export default function OverviewPage() {
  return (
    <>
      <PageHeader title="Overview" />
      <Suspense fallback={<OverviewShell />}>
        <Overview />
      </Suspense>
    </>
  );
}

/** CD-2's shell: the section headings, each with a panel of row skeletons at the real row height. */
function OverviewShell() {
  return (
    <>
      {(
        [
          ["Needs attention", "attention", 2],
          ["Running now", "running", 1],
          ["Projects", "projects", 4],
        ] as const
      ).map(([heading, id, rows]) => (
        <Section key={id} heading={heading} id={`${id}-loading`}>
          <div className={styles.shellPanel}>
            <Skeleton rows={rows} label={`Loading ${heading.toLowerCase()}`} />
          </div>
        </Section>
      ))}
    </>
  );
}

async function Overview() {
  const r = await loadOverview();
  if ("problem" in r) {
    return <ErrorPanel title="Couldn't load the overview" {...(r.problem.detail ? { message: r.problem.detail } : {})} />;
  }
  return <OverviewLive initial={r.data} />;
}

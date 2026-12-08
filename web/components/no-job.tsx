import { PageHeader } from "@halite/ui";
import { TextLink } from "@/components/app-link";
import styles from "./no-job.module.css";

/** Not found (pattern 5, CD-13), inside the frame, with the number as typed (E-2). */
export function NoJob({ id }: { id: string }) {
  return (
    <>
      <PageHeader title={`There's no job ${id}.`} />
      <p className={`${styles.text} body`}>
        <TextLink href="/history">See the history</TextLink>
      </p>
    </>
  );
}

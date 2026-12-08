"use client";

import { ActionDialog } from "@/components/action-dialog";
import { TextLink } from "@/components/app-link";
import { abandonJob, deployVersion, rollBack } from "@/lib/actions";
import type { Api } from "@/lib/api";
import { notStarted } from "@/lib/jobs";

/**
 * What the person can do about a finished or lost job (pattern 6), the main one primary: after a
 * failure, roll back only when the job left a different version live, otherwise deploy again;
 * deploy again when nothing started (off while another job holds the project); abandon a lost
 * job (admins, a danger confirmation).
 */
export function JobActions({ job, admin }: { job: Api["JobDetail"]; admin: boolean }) {
  const changed = job.live_after && job.live_before && job.live_after !== job.live_before;
  if (job.state === "lost") {
    return admin ? (
      <ActionDialog
        trigger="Abandon job…"
        triggerVariant="secondary"
        title={`Abandon job ${job.id} on ${job.project}?`}
        confirmLabel="Abandon job"
        pendingLabel="Abandoning…"
        variant="danger"
        run={(key) => abandonJob(job.id, key)}
      >
        <p>{job.project} is freed for new jobs. If the server reports later, its result is kept.</p>
      </ActionDialog>
    ) : null;
  }
  if (job.state === "failed" && changed && job.live_before) {
    const back = job.live_before;
    return (
      <ActionDialog
        trigger={`Roll back to ${back}…`}
        triggerVariant="primary"
        title={`Roll back ${job.project} from ${job.live_after ?? job.version} to ${back}?`}
        confirmLabel={`Roll back to ${back}`}
        pendingLabel="Rolling back…"
        rollbackOf={job.project}
        rollbackAfter={job.live_after ?? job.version}
        run={(key) => rollBack(job.project, back, key)}
      >
        <p>
          The server restarts {job.project} with {back}. You can deploy {job.live_after ?? job.version} again afterwards.
        </p>
      </ActionDialog>
    );
  }
  if ((job.state === "failed" || notStarted(job.state)) && job.kind === "deploy" && job.version) {
    const blocking = job.running_job;
    return (
      <ActionDialog
        trigger="Deploy again…"
        triggerVariant="primary"
        unavailable={
          blocking === null
            ? undefined
            : {
                text: `Deploy is off while job ${blocking} is running.`,
                node: (
                  <>
                    Deploy is off while <TextLink href={`/jobs/${blocking}`}>job {blocking}</TextLink> is running.
                  </>
                ),
              }
        }
        title={`Deploy ${job.version} to ${job.project} again?`}
        confirmLabel={`Deploy ${job.version}`}
        pendingLabel={`Deploying ${job.version}…`}
        version={job.version}
        project={job.project}
        run={(key, ack) => deployVersion(job.project, job.version, key, ack)}
      >
        <p>
          {job.project} restarts with {job.version}. Requests may fail for a few seconds.
          {(job.live_after ?? job.live_before) ? ` You can roll back to ${job.live_after ?? job.live_before} afterwards.` : ""}
        </p>
      </ActionDialog>
    );
  }
  return null;
}

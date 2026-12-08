import { Banner, Button, PageHeader, Section, Skeleton, Status, StatusGlyph } from "@halite/ui";
import type { Metadata } from "next";
import { notFound } from "next/navigation";
import { Suspense } from "react";
import { ActionDialog } from "@/components/action-dialog";
import { TextLink } from "@/components/app-link";
import { JobRows } from "@/components/job-rows";
import styles from "@/components/table.module.css";
import { When } from "@/components/when";
import { deployVersion, rollBack } from "@/lib/actions";
import { me, read, type Api } from "@/lib/api";
import { chainLine, inProgress, majorAcknowledgement, versionStatus } from "@/lib/jobs";
import { exact } from "@/lib/time";
import page from "./project.module.css";
import { HoleError } from "@/components/hole-error";
import { problemOf } from "@/lib/overview";

export const metadata: Metadata = { title: "Project" };

type Params = Promise<{ name: string }>;

/**
 * CD-4: what's live, what can be deployed and the recent jobs. Deployers get Deploy… on each
 * version and Roll back… in the header (pattern 2). Accepting registry repositories comes later.
 */
export default function ProjectPage({ params }: { params: Params }) {
  return (
    <Suspense fallback={<Skeleton lines={3} label="Loading the project" />}>
      <ProjectView params={params} />
    </Suspense>
  );
}

async function ProjectView({ params }: { params: Params }) {
  const { name } = await params;
  const decoded = decodeURIComponent(name);
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/.test(decoded)) notFound();
  const [r, servers, viewer] = await Promise.all([
    read<Api["Project"]>(`/api/v1/projects/${decoded}`),
    read<Api["Server"][]>("/api/v1/servers"),
    me(),
  ]);
  if ("problem" in r) {
    if (r.problem.code === "not_found") notFound();
    return (
      <>
        <PageHeader title={decoded} back={{ href: "/projects", label: "Projects", reload: true }} />
        <HoleError problem={problemOf(r.problem)} />
      </>
    );
  }
  const p = r.data;
  const now = Date.now();
  const server = "data" in servers ? servers.data.find((s) => s.name === p.server) : undefined;
  const chain = chainLine(p);
  // Actions above the person's role are hidden; ones blocked by the state say why (pattern 5).
  const deployer = "data" in viewer && viewer.data.role !== "viewer";
  const running = p.history.find((j) => inProgress(j.state));
  const unavailable =
    server && !server.online
      ? `${p.server} is offline.`
      : running
        ? `Deploy and roll back are off while job ${running.id} is running.`
        : undefined;
  const live = p.current_version;
  const target = p.rollback_target;
  const released = p.versions.some((v) => v.published_at !== null);
  return (
    <>
      <PageHeader
        title={p.display_name ?? p.name}
        back={{ href: "/projects", label: "Projects", reload: true }}
        {...(deployer
          ? {
              actions: target ? (
                <ActionDialog
                  trigger={`Roll back to ${target}…`}
                  unavailable={unavailable}
                  title={`Roll back ${p.name} from ${live ?? "the live version"} to ${target}?`}
                  confirmLabel={`Roll back to ${target}`}
                  pendingLabel="Rolling back…"
                  rollbackOf={p.name}
                  rollbackAfter={live}
                  run={rollBack.bind(null, p.name, target)}
                >
                  <p>
                    The server restarts {p.name} with {target}.{live ? ` You can deploy ${live} again afterwards.` : ""}
                  </p>
                </ActionDialog>
              ) : (
                <Button disabledReason="No earlier version to roll back to.">Roll back…</Button>
              ),
            }
          : {})}
      />
      <div className={page.summary}>
        <p className="body">
          {p.current_version ? `Live: ${p.current_version} on ${p.server}` : `Nothing deployed yet on ${p.server}`}
          {server ? (
            <>
              {" · "}
              <Status kind={server.online ? "online" : "offline"} word={server.online ? "online" : "offline"} />
            </>
          ) : null}
        </p>
        {p.display_name ? <p className="detail">{p.name}</p> : null}
        {p.description ? <p className="detail">{p.description}</p> : null}
        {chain ? <p className="detail">{chain}</p> : null}
      </div>

      <Section heading="Versions" id="versions">
        {p.pending_images ? (
          <Banner tone="warning">
            {p.server} names other registry repositories. Deploy keeps reading the current ones until an admin accepts them.
          </Banner>
        ) : null}
        {p.versions_error ? (
          <Banner tone="warning">
            Couldn't read the registry.{" "}
            {p.versions_read_at ? `Showing the list from ${exact(p.versions_read_at, "UTC")}.` : "There's no earlier list to show."}
          </Banner>
        ) : null}
        {p.versions.length === 0 ? (
          <p className="detail">No versions in the registry yet.</p>
        ) : (
          <table className={`${styles.table} ${page.always}`}>
            <thead>
              <tr>
                <th scope="col">Version</th>
                {released ? <th scope="col">Released</th> : null}
                <th scope="col">Status</th>
                {deployer ? <th scope="col"><span className={page.hidden}>Action</span></th> : null}
              </tr>
            </thead>
            <tbody>
              {p.versions.map((v, i) => {
                const s = versionStatus(v, i, p.versions, p.current_version, p.rollback_target);
                return (
                  <tr key={v.version}>
                    <td className="mono">{v.version}</td>
                    {released ? <td>{v.published_at === null ? null : <When at={v.published_at} now={now} />}</td> : null}
                    <td>
                      {s?.major ? (
                        <span className={page.major}>
                          <StatusGlyph kind="warning" /> {s.word}
                        </span>
                      ) : s ? (
                        <span {...(s.hint ? { title: s.hint } : {})}>{s.word}</span>
                      ) : null}
                    </td>
                    {deployer ? (
                      <td>
                        {v.version === live ? null : (
                          <ActionDialog
                            trigger="Deploy…"
                            triggerVariant="quiet"
                            unavailable={unavailable}
                            title={`Deploy ${v.version} to ${p.name}?`}
                            confirmLabel={`Deploy ${v.version}`}
                            pendingLabel={`Deploying ${v.version}…`}
                            version={v.version}
                            project={p.name}
                            acknowledgement={v.major_from_current ? majorAcknowledgement(v.version) : undefined}
                            run={deployVersion.bind(null, p.name, v.version)}
                          >
                            <p>
                              {p.name} restarts with {v.version}. Requests may fail for a few seconds.
                              {live ? ` You can roll back to ${live} afterwards.` : ""}
                            </p>
                            {s?.word === "Older" || s?.word === "Previous" ? <p>{`${v.version} is older than the live ${live}.`}</p> : null}
                          </ActionDialog>
                        )}
                      </td>
                    ) : null}
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
        {p.versions_read_at ? (
          <p className={`${page.footer} detail`}>
            Read from the registry <When at={p.versions_read_at} now={now} />
          </p>
        ) : null}
      </Section>

      <Section heading="Recent jobs" id="jobs">
        {p.history.length === 0 ? (
          <p className="detail">No jobs yet. Deploys and rollbacks of {p.name} appear here.</p>
        ) : (
          <>
            <JobRows jobs={p.history.slice(0, 10)} now={now} />
            <p className={styles.more}>
              <TextLink href={`/history?project=${encodeURIComponent(p.name)}`}>See all in History</TextLink>
            </p>
          </>
        )}
      </Section>
    </>
  );
}

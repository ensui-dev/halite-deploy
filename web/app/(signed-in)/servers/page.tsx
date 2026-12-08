import { EmptyState, PageHeader, Skeleton, Status } from "@halite/ui";
import type { Metadata } from "next";
import { Suspense } from "react";
import { read, type Api } from "@/lib/api";
import styles from "./servers.module.css";
import { AppLink } from "@/components/app-link";
import { HoleError } from "@/components/hole-error";
import { problemOf } from "@/lib/overview";

export const metadata: Metadata = { title: "Servers" };

type Server = Api["Server"];

export default function ServersPage() {
  return (
    <>
      <PageHeader title="Servers" />
      <Suspense fallback={<Skeleton rows={3} label="Loading servers" />}>
        <ServerList />
      </Suspense>
    </>
  );
}

async function ServerList() {
  const r = await read<Server[]>("/api/v1/servers");
  if ("problem" in r) {
    return <HoleError problem={problemOf(r.problem)} />;
  }
  if (r.data.length === 0) {
    return <EmptyState title="No servers yet">An admin adds one from the Halite app or the command line.</EmptyState>;
  }
  return (
    <ul className={styles.list}>
      {r.data.map((s) => (
        <li key={s.name} className={styles.row}>
          <AppLink className={styles.name} href={`/servers/${encodeURIComponent(s.name)}`}>
            {s.name}
          </AppLink>
          <Status kind={s.online ? "online" : "offline"} word={s.online ? "Online" : "Offline"} {...(s.online ? {} : { detail: lastSeen(s.last_seen) })} />
          <span className={`${styles.version} detail`}>{s.host_version ? `Host ${s.host_version}` : "Host version unknown"}</span>
        </li>
      ))}
    </ul>
  );
}

function lastSeen(at: number | null): string {
  if (at === null) return "Never connected";
  return `Last seen ${new Date(at * 1000).toISOString().replace("T", " ").slice(0, 16)} UTC`;
}

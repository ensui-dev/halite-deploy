import { AccountSkeleton, AccountSlot } from "@halite/chrome";
import { connection } from "next/server";
import { Suspense, type ReactNode } from "react";
import { DeployAdminNav, DeployFrame } from "@/components/frame";
import { me } from "@/lib/api";

/**
 * Signed-in pages render per request (option B): waiting for the request here makes every page
 * below dynamic, so Next.js puts this request's nonce on every script it streams. The holes
 * still stream in with their skeletons.
 */
export default function SignedInLayout({ children }: { children: ReactNode }) {
  return (
    <Suspense fallback={null}>
      <PerRequest>{children}</PerRequest>
    </Suspense>
  );
}

async function PerRequest({ children }: { children: ReactNode }) {
  await connection();
  return (
    <DeployFrame
      account={
        <Suspense fallback={<AccountSkeleton />}>
          <Account />
        </Suspense>
      }
      admin={
        <Suspense fallback={null}>
          <Admin />
        </Suspense>
      }
    >
      {children}
    </DeployFrame>
  );
}

async function Account() {
  const who = await me();
  if ("problem" in who) return null;
  // Sign out still opens Your account: the Rust app signs out only on a form POST with the
  // session's CSRF token, which this app never sees, and the API has no way to end a session yet.
  return <AccountSlot name={who.data.login} role={`Your role: ${who.data.role}`} accountHref="/account" signOutHref="/account" />;
}

async function Admin() {
  const who = await me();
  if ("problem" in who || who.data.role !== "admin") return null;
  return <DeployAdminNav />;
}

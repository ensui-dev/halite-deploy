import { AccountSlot } from "@halite/chrome";
import { connection } from "next/server";
import { Suspense, type ReactNode } from "react";
import { DeployAdminNav, DeployFrame } from "@/components/frame";
import { signOut } from "@/lib/actions";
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
  // Who's viewing first (one call on this machine, shared with the page through the request's
  // cache), so the frame arrives whole: the loading shells below show the full rail, Admin
  // included (R-3). `/me` has 2 s (lib/api); past that, or if it fails, the slot shows that the
  // account didn't load (S-1) and the Admin section stays out until the role is known.
  const who = await me();
  const known = "data" in who ? who.data : null;
  return (
    <DeployFrame
      account={
        known ? (
          <AccountSlot name={known.login} role={`Your role: ${known.role}`} accountHref="/account" onSignOut={signOut} />
        ) : (
          <AccountSlot state="failed" accountHref="/account" onSignOut={signOut} />
        )
      }
      admin={known?.role === "admin" ? <DeployAdminNav /> : null}
    >
      {children}
    </DeployFrame>
  );
}

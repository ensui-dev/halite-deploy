import { AccountSkeleton, AccountSlot, AdminNav, AppFrame, type NavItem } from "@halite/chrome";
import {
  ClockIcon,
  DesktopIcon,
  DiamondIcon,
  ShieldCheckIcon,
  SquaresFourIcon,
  UserCircleIcon,
} from "@halite/icons";
import { headers } from "next/headers";
import { connection } from "next/server";
import { Suspense, type ReactNode } from "react";
import { me } from "@/lib/api";

const NAV: readonly NavItem[] = [
  { href: "/", label: "Overview", icon: { regular: <SquaresFourIcon />, fill: <SquaresFourIcon weight="fill" /> } },
  { href: "/projects", label: "Projects", icon: { regular: <DiamondIcon />, fill: <DiamondIcon weight="fill" /> } },
  { href: "/servers", label: "Servers", icon: { regular: <DesktopIcon />, fill: <DesktopIcon weight="fill" /> } },
  { href: "/history", label: "History", icon: { regular: <ClockIcon />, fill: <ClockIcon weight="fill" /> } },
];

const ADMIN: readonly NavItem[] = [
  { href: "/audit", label: "Audit log", short: "Audit", icon: { regular: <ShieldCheckIcon />, fill: <ShieldCheckIcon weight="fill" /> } },
  { href: "/users", label: "Users", icon: { regular: <UserCircleIcon />, fill: <UserCircleIcon weight="fill" /> } },
];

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
  const current = (await headers()).get("x-halite-path") ?? undefined;
  return (
    <AppFrame
      app="deploy"
      {...(current ? { current } : {})}
      mark={<DiamondIcon weight="fill" />}
      nav={NAV}
      account={
        <Suspense fallback={<AccountSkeleton />}>
          <Account />
        </Suspense>
      }
      admin={
        <Suspense fallback={null}>
          <Admin {...(current ? { current } : {})} />
        </Suspense>
      }
    >
      {children}
    </AppFrame>
  );
}

async function Account() {
  const who = await me();
  if ("problem" in who) return null;
  return <AccountSlot name={who.data.login} role={`Your role: ${who.data.role}`} accountHref="/account" signOutHref="/account" />;
}

async function Admin({ current }: { current?: string }) {
  const who = await me();
  if ("problem" in who || who.data.role !== "admin") return null;
  return <AdminNav items={ADMIN} {...(current ? { current } : {})} />;
}

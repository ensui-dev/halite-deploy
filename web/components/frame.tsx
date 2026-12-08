"use client";

import { AdminNav, AppFrame, type NavItem } from "@halite/chrome";
import { ClockIcon, DesktopIcon, DiamondIcon, ShieldCheckIcon, SquaresFourIcon, UserCircleIcon } from "@halite/icons";
import { usePathname } from "next/navigation";
import type { ReactNode } from "react";
import { DeployMark } from "./deploy-mark";
import { Links } from "./links";

/**
 * The sections. In production the tunnel sends only /, /history and /jobs/… to this app, so
 * Projects, Servers and the Admin pages are the Rust app's server-rendered pages: plain links,
 * a full page load (`reload`).
 */
const NAV: readonly NavItem[] = [
  { href: "/", label: "Overview", icon: { regular: <SquaresFourIcon />, fill: <SquaresFourIcon weight="fill" /> } },
  { href: "/projects", label: "Projects", reload: true, icon: { regular: <DiamondIcon />, fill: <DiamondIcon weight="fill" /> } },
  { href: "/servers", label: "Servers", reload: true, icon: { regular: <DesktopIcon />, fill: <DesktopIcon weight="fill" /> } },
  { href: "/history", label: "History", icon: { regular: <ClockIcon />, fill: <ClockIcon weight="fill" /> } },
];

const ADMIN: readonly NavItem[] = [
  { href: "/audit", label: "Audit log", short: "Audit", reload: true, icon: { regular: <ShieldCheckIcon />, fill: <ShieldCheckIcon weight="fill" /> } },
  { href: "/users", label: "Users", reload: true, icon: { regular: <UserCircleIcon />, fill: <UserCircleIcon weight="fill" /> } },
];

/**
 * Halite Deploy's frame (pattern 12) with its mark. Links move without a page load, so where you
 * are comes from the router, not the request.
 */
export function DeployFrame({ account, admin, children }: { account: ReactNode; admin: ReactNode; children: ReactNode }) {
  const current = usePathname();
  return (
    <Links>
      <AppFrame app="deploy" current={current} mark={<DeployMark />} nav={NAV} account={account} admin={admin}>
        {children}
      </AppFrame>
    </Links>
  );
}

/** The Admin group, for admins (the server decides whether it's rendered at all). */
export function DeployAdminNav() {
  return <AdminNav items={ADMIN} current={usePathname()} />;
}

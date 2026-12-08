"use client";

import NextLink from "next/link";
import { LinkComponentProvider } from "@halite/ui";
import type { ReactNode } from "react";

/**
 * Every Halite link (`Link`, `RouteLink`, `PageHeader`'s back link, the frame's navigation and home
 * link) renders with `next/link`, so moving between these pages doesn't reload the frame (F-5).
 * Links to pages this app doesn't serve take `reload` and stay plain `<a>`s.
 */
export function Links({ children }: { children: ReactNode }) {
  return <LinkComponentProvider component={NextLink}>{children}</LinkComponentProvider>;
}

import { Link, RouteLink, type LinkComponentProps } from "@halite/ui";
import type { ReactNode } from "react";
import { servedHere } from "@/lib/routes";

/**
 * An unstyled in-app link: `next/link` to pages this app serves, a plain `<a>` (a full page load)
 * to the Rust app's pages.
 */
export function AppLink(props: LinkComponentProps) {
  return <RouteLink {...props} reload={!servedHere(props.href)} />;
}

/** `@halite/ui`'s `Link`, with `reload` set the same way. */
export function TextLink({ href, children, quiet }: { href: string; children: ReactNode; quiet?: boolean }) {
  return (
    <Link href={href} reload={!servedHere(href)} {...(quiet ? { quiet } : {})}>
      {children}
    </Link>
  );
}

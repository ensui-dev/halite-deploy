import { NextResponse, type NextRequest } from "next/server";
import { signedInCsp } from "./lib/csp";

const COOKIE = process.env.HALITE_SESSION_COOKIE ?? "";
// The dashboard's public address (as the Rust app's web.public_url). Behind the tunnel the
// request's own scheme and Host aren't to be trusted for redirects or for the CSP.
const PUBLIC_URL = process.env.HALITE_PUBLIC_URL ?? "";

/**
 * Every page here is a signed-in page (sign-in itself is the Rust app's): each view gets a
 * fresh nonce, which Next.js reads from the request's CSP header and puts on the scripts it
 * renders. Someone without a session cookie goes straight to sign-in; an expired one is caught
 * when the page asks the API (it answers 401).
 */
export function proxy(request: NextRequest) {
  // The Rust app's pages boost their links with htmx: a link from one of them to a page here
  // arrives as an in-page request, whose answer htmx would paste into that page, where these
  // scripts can't run (a blank page). Ask htmx for a full page load instead. Its preload
  // requests ignore the header and just get an empty answer.
  if (request.headers.get("hx-request") === "true") {
    return new NextResponse(null, {
      status: 200,
      headers: {
        "HX-Redirect": request.nextUrl.pathname + request.nextUrl.search,
        "Cache-Control": "private, no-store",
        Vary: "HX-Request",
      },
    });
  }
  if (!COOKIE || !request.cookies.has(COOKIE)) {
    return NextResponse.redirect(new URL("/login", PUBLIC_URL || request.url), 303);
  }
  const { nonce, policy } = signedInCsp(PUBLIC_URL.startsWith("https://"));
  const headers = new Headers(request.headers);
  headers.set("Content-Security-Policy", policy);
  headers.set("x-nonce", nonce);
  // For the navigation to mark where you are (the layout renders per request anyway).
  headers.set("x-halite-path", request.nextUrl.pathname);
  const response = NextResponse.next({ request: { headers } });
  response.headers.set("Content-Security-Policy", policy);
  response.headers.set("Cache-Control", "private, no-store");
  return response;
}

export const config = {
  // Pages only: not the build's static files, which carry no data and are cached forever.
  matcher: [{ source: "/((?!_next/static|_next/image|favicon.ico|icon.svg).*)" }],
};

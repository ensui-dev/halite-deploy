/**
 * The paths this app serves in production. The tunnel sends only / (exact), /history, /jobs/{id}
 * and /jobs/{id}/live here; everything else (Projects, Servers, the Admin pages, Your account,
 * sign-in) is the Rust app's server-rendered pages, so a link there must be a full page load.
 */
export function servedHere(href: string): boolean {
  const path = href.split(/[?#]/)[0] ?? "";
  return path === "/" || path === "/history" || /^\/jobs\/\d+$/.test(path);
}

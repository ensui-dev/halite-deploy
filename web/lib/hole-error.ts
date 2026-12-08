import type { HoleProblem } from "./overview";

/** Pattern 4's automatic retries of a failed hole, while the page is visible. */
export const HOLE_RETRY_MS = [5_000, 10_000, 30_000, 60_000] as const;

export type HoleErrorCopy = { title: string; message: string; tone: "danger" | "calm"; retry: boolean };

/** Pattern 4's words for a hole that failed (E-1), by the problem's kind. */
export function holeError(problem: HoleProblem | { kind: "offline" }): HoleErrorCopy {
  if (problem.kind === "offline") {
    return {
      title: "You're offline",
      message: "Halite Deploy needs a connection to load this. It loads as soon as you're back online.",
      tone: "calm",
      retry: false,
    };
  }
  if (problem.kind === "unreachable") {
    return { title: "Couldn't reach Halite Deploy", message: "It didn't answer in 20 s. Check that it's running, then try again.", tone: "calm", retry: true };
  }
  const detail = "detail" in problem && problem.detail ? `${problem.detail.replace(/\.?$/, ".")} ` : "";
  return { title: "Halite Deploy had a problem", message: `${detail}Try again in a moment.`, tone: "danger", retry: true };
}

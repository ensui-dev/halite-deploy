import "server-only";
import { api } from "@halite/session/next";
import type { ApiCallOptions } from "@halite/session";
import type { ApiProblem } from "@halite/session";
import { redirect } from "next/navigation";
import { cache } from "react";

import type { components } from "./schema";

/**
 * The API's answers, generated from its OpenAPI document (`openapi.json`, written by the Rust
 * app's tests): `pnpm api` regenerates `schema.d.ts`, and CI fails if either is stale.
 */
export type Api = components["schemas"];
export type Me = Api["Me"];

/**
 * A GET from the API as the person viewing the page. Signed out (an expired session) goes to
 * sign-in; any other problem is returned for the page's own error panel.
 */
export async function read<T>(path: string, options: ApiCallOptions = {}): Promise<{ data: T } | { problem: ApiProblem }> {
  const r = await api<T>("GET", path, options);
  if (r.ok) return { data: r.data };
  if (r.problem.kind === "signed-out") redirect("/login");
  return { problem: r.problem };
}

/**
 * Who's viewing, asked once per request however many holes need it. The frame waits for it, so it
 * gets 2 s, not the shared 20 s (R-3): `/me` is local and answers in milliseconds, and past 2 s
 * the frame draws with the failed account slot while the sections show their own states.
 */
export const ME_TIMEOUT_MS = 2_000;
export const me = cache(() => read<Me>("/api/v1/me", { timeoutMs: ME_TIMEOUT_MS }));

/** A job, asked once per request: the page and its title both need it. */
export const jobDetail = cache((id: string) => read<Api["JobDetail"]>(`/api/v1/jobs/${id}`));

"use server";

import { apiRequest } from "@halite/session";
import { api, apiSettings } from "@halite/session/next";
import { cookies } from "next/headers";
import { redirect } from "next/navigation";

/**
 * What an action's dialog gets back: the job it started, or the API's problem in words. A
 * `conflict` with another unfinished job of the project carries that job (`jobId`).
 */
export type ActionResult = { ok: true; jobId?: number } | { ok: false; code: string; detail: string; jobId?: number };

const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const VERSION = /^[A-Za-z0-9][A-Za-z0-9._+-]{0,99}$/;
const KEY = /^[0-9a-f-]{36}$/;

const refused = (detail = "That didn't work. Check what you entered."): ActionResult => ({ ok: false, code: "validation", detail });

/**
 * Sends a signed action as the person viewing (the web stands in a recent second factor for a
 * phone's signature, the owner 2026-12-07). The idempotency key comes from the dialog, made when
 * it opened, so a retry never starts a second job.
 */
async function send(path: string, body: unknown, key: string): Promise<ActionResult> {
  if (!KEY.test(key)) return refused();
  // The shared client keeps a problem's code, detail and field errors; the conflict's job_id is
  // read from the same answer here.
  const s = apiSettings();
  const jar = await cookies();
  let problem: Promise<unknown> | undefined;
  const r = await apiRequest<{ id?: number }>(s, jar.get(s.cookieName)?.value, "POST", path, {
    body,
    idempotencyKey: key,
    fetch: async (url, init) => {
      const res = await fetch(url, init);
      if (!res.ok) problem = res.clone().json().catch(() => undefined);
      return res;
    },
  });
  if (r.ok) return r.data.id === undefined ? { ok: true } : { ok: true, jobId: r.data.id };
  const blocking = (await problem) as { job_id?: unknown } | undefined;
  const jobId = typeof blocking?.job_id === "number" ? { jobId: blocking.job_id } : {};
  if (r.problem.kind === "signed-out" && r.problem.code !== "reauthentication_required") redirect("/login");
  if (r.problem.kind === "unreachable") return { ok: false, code: "unreachable", detail: "Halite Deploy didn't answer. Try again in a moment." };
  return { ok: false, code: r.problem.code ?? r.problem.kind, detail: r.problem.detail ?? "That didn't work. Try again.", ...jobId };
}

/** Deploy a version (CD-4's Deploy…; CD-5's Deploy again…). */
export async function deployVersion(project: string, version: string, key: string, confirmMajor: boolean): Promise<ActionResult> {
  if (!NAME.test(project) || !VERSION.test(version)) return refused();
  return send(`/api/v1/projects/${project}/deploy`, { version, confirm_major: confirmMajor === true }, key);
}

/** Roll back to the version before the live one; `version` is the one the person saw. */
export async function rollBack(project: string, version: string, key: string): Promise<ActionResult> {
  if (!NAME.test(project) || !VERSION.test(version)) return refused();
  return send(`/api/v1/projects/${project}/rollback`, { version }, key);
}

/** Abandon a lost job (admins). */
export async function abandonJob(id: number, key: string): Promise<ActionResult> {
  if (!Number.isSafeInteger(id) || id <= 0) return refused();
  return send(`/api/v1/jobs/${id}/abandon`, {}, key);
}

/** "Confirm it's you": a fresh authenticator code confirms the session for 5 minutes. */
export async function confirmCode(code: string): Promise<ActionResult> {
  const c = String(code).replace(/\s+/g, "");
  if (!/^\d{6,8}$/.test(c)) return refused("Enter the 6-digit code from your authenticator app.");
  const r = await api("POST", "/api/v1/session/confirm", { body: { code: c } });
  if (r.ok) return { ok: true };
  if (r.problem.kind === "signed-out") redirect("/login");
  const detail = r.problem.errors?.[0]?.message ?? r.problem.detail ?? "That didn't work. Try again.";
  return { ok: false, code: r.problem.code ?? r.problem.kind, detail };
}

/** The project's rollback target now, after `rollback_target_changed` (pattern 2): refetched before retrying. */
export async function rollbackTarget(project: string): Promise<string | null> {
  if (!NAME.test(project)) return null;
  const r = await api<{ rollback_target: string | null }>("GET", `/api/v1/projects/${project}`);
  if (!r.ok && r.problem.kind === "signed-out") redirect("/login");
  return r.ok ? r.data.rollback_target : null;
}

/**
 * Sign out (the account menu's): ends the session in the Rust app (`POST /api/v1/session/end`),
 * clears the session cookie as the Rust app's own sign-out does, and goes to sign-in, the page
 * the Rust app sends a signed-out person to. The cookie goes and the person reaches sign-in even
 * if the API didn't answer; an already-ended session has nothing left to end.
 */
export async function signOut(): Promise<void> {
  await api("POST", "/api/v1/session/end");
  const name = apiSettings().cookieName;
  const secure = name.startsWith("__Host-") || (process.env.HALITE_PUBLIC_URL ?? "").startsWith("https://");
  (await cookies()).set(name, "", { path: "/", httpOnly: true, sameSite: "strict", secure, maxAge: 0 });
  redirect("/login");
}

// A stand-in for the Rust app's API, for the end-to-end tests: it answers only with the right
// frontend secret and session cookie, as the real one does.
import { createServer } from "node:http";
import { setTimeout } from "node:timers";
import { richDetail, richJobs, richLog, richProjects } from "./mock-rich.mjs";

const secret = process.env.HALITE_FRONTEND_SECRET;
const cookie = `${process.env.HALITE_SESSION_COOKIE}=e2e-session`;
const answers = {
  "/api/v1/me": { login: "lee-m", role: "admin" },
  "/api/v1/servers": [
    { name: "prod", online: true, revoked: false, host_version: "0.9.0", agent_version: null, last_seen: 1796636000 },
    { name: "edge", online: false, revoked: false, host_version: null, agent_version: null, last_seen: null },
  ],
  "/api/v1/servers?include_revoked=true": [
    { name: "prod", online: true, revoked: false, host_version: "0.9.0", agent_version: null, last_seen: 1796636000 },
    { name: "edge", online: false, revoked: false, host_version: null, agent_version: null, last_seen: null },
    { name: "old-box", online: false, revoked: true, host_version: "0.8.0", agent_version: null, last_seen: 1795536000 },
  ],
  "/api/v1/projects": [
    {
      name: "shop", server: "prod", display_name: null, description: null, timeout: null, pending_images: null,
      current_version: "v1.4.2", last_deploy: { job_id: 42, at: 1796636000, outcome: "succeeded" },
    },
    {
      name: "blog", server: "edge", display_name: "The blog", description: null, timeout: null, pending_images: null,
      current_version: null, last_deploy: null,
    },
  ],
  "/api/v1/jobs": {
    items: [
      { id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "ana-r", started_at: 1796635958, finished_at: 1796636000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null },
      { id: 41, project: "shop", kind: "rollback", version: "", state: "busy", by: "ana-r", started_at: 1796626000, finished_at: 1796626001, duration_ms: null, message: "Another job was running.", abandoned_by: null, abandoned_at: null },
    ],
    next: "41",
  },
  "/api/v1/jobs?state=failed%2Clost": {
    items: [
      { id: 45, project: "shop", kind: "deploy", version: "v2.0.0", state: "failed", by: "ana-r", started_at: Math.floor(Date.now() / 1000) - 7200, finished_at: null, duration_ms: 60000, message: "Health check timed out", abandoned_by: null, abandoned_at: null },
      { id: 30, project: "shop", kind: "deploy", version: "v1.0.0", state: "failed", by: "ana-r", started_at: 1768000000, finished_at: 1768000060, duration_ms: 60000, message: null, abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/jobs?state=sent%2Crunning": {
    items: [
      { id: 46, project: "blog", kind: "deploy", version: "v0.3.0", state: "running", by: "ana-r", started_at: Math.floor(Date.now() / 1000) - 30, finished_at: null, duration_ms: null, message: null, abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/jobs?before=41": { items: [], next: null },
  "/api/v1/jobs?state=failed": { items: [], next: null },
  "/api/v1/jobs?state=rejected%2Cbusy": {
    items: [
      { id: 41, project: "shop", kind: "rollback", version: "", state: "busy", by: "ana-r", started_at: 1796626000, finished_at: 1796626001, duration_ms: null, message: "Another job was running.", abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/projects/shop": {
    name: "shop", server: "prod", display_name: null, description: "The shop's storefront.", timeout: null,
    pending_images: ["registry.example/shop-new"], current_version: "v1.4.2",
    last_deploy: { job_id: 42, at: 1796636000, outcome: "succeeded" },
    versions: [
      { version: "v2.0.0", candidate: false, published_at: 1796536000, major_from_current: true },
      { version: "v1.5.0", candidate: false, published_at: 1796436000, major_from_current: false },
      { version: "v1.4.2", candidate: false, published_at: 1796336000, major_from_current: false },
      { version: "v1.4.1", candidate: false, published_at: 1796236000, major_from_current: false },
    ],
    versions_error: null, versions_read_at: 1796636000, rollback_unavailable: null, rollback_target: "v1.4.1",
    history: [
      { id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "ana-r", started_at: 1796635958, finished_at: 1796636000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null },
    ],
    promoted_from: "shop-qa", promotion: null,
  },
  "/api/v1/jobs/42": {
    id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "ana-r", started_at: 1796635958, finished_at: 1796636000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null,
    live_before: "v1.4.1", live_after: "v1.4.2", server: "prod", running_job: null,
  },
  "/api/v1/jobs/42/log/lines?after_seq=-1": {
    lines: [
      { seq: 1, stream: "stdout", text: "pulling images" },
      { seq: 2, stream: "stderr", text: "warning: slow registry" },
      { seq: 3, stream: "stdout", text: "started v1.4.2" },
    ],
    next_seq: 3,
    done: true,
  },
  // Job 44 runs on the first read and has failed by the next: the job page's live updates.
  "/api/v1/jobs/44": (n) => ({
    id: 44, project: "shop", kind: "deploy", version: "v2.0.0", by: "ana-r", started_at: 1796636100, abandoned_by: null, abandoned_at: null, live_before: "v1.4.2", server: "prod", running_job: null,
    ...(n === 0
      ? { state: "running", finished_at: null, duration_ms: null, message: null, live_after: null }
      : { state: "failed", finished_at: 1796636160, duration_ms: 60000, message: "Health check timed out after 60 s", live_after: "v1.4.2" }),
  }),
  "/api/v1/jobs/44/log/lines?after_seq=-1": { lines: [{ seq: 1, stream: "stdout", text: "pulling images" }], next_seq: 1, done: false },
  "/api/v1/jobs/44/log/lines?after_seq=1": { lines: [{ seq: 2, stream: "stderr", text: "health check timed out" }], next_seq: 2, done: true },
};
const calls = {};
// Sessions the web ended (Sign out), read by the tests at /__ended.
let ended = 0;

// Switches a test flips through /__control/<name>/<on|off> (no secret: the port is local to the run).
// slow: every answer but /me (which the frame waits for) takes 4 s, so the pages show their
// loading shells; slowMe: only /me takes 3 s, past the frame's 2 s limit for it (R-3); empty: no
// projects or servers yet.
const control = { finished: false, down: false, rich: false, idAccount: false, confirmed: false, slow: false, slowMe: false, empty: false };
const blogFailed = { id: 46, project: "blog", kind: "deploy", version: "v0.3.0", state: "failed", by: "ana-r", started_at: Math.floor(Date.now() / 1000) - 30, finished_at: Math.floor(Date.now() / 1000), duration_ms: 30000, message: "The container exited", abandoned_by: null, abandoned_at: null };
function controlled(url, body) {
  if (!control.finished) return body;
  if (url === "/api/v1/jobs?state=sent%2Crunning") return { items: [], next: null };
  if (url === "/api/v1/jobs?state=failed%2Clost") return { ...body, items: [blogFailed, ...body.items] };
  return body;
}

// Writes: the web needs a recent second factor ("Confirm it's you"), then the action starts job 42.
function post(url, req, send) {
  let raw = "";
  req.on("data", (c) => (raw += c));
  req.on("end", () => {
    const body = raw ? JSON.parse(raw) : {};
    if (url === "/api/v1/session/end") {
      ended += 1;
      return send(204, null);
    }
    if (url === "/api/v1/session/confirm") {
      if (control.idAccount) return send(409, { code: "confirm_with_halite_id", detail: "Your account signs in with Halite ID: confirm it's you there." });
      if (body.code === "123456") {
        control.confirmed = true;
        return send(204, null);
      }
      return send(400, { code: "validation", detail: "Check the field.", errors: [{ field: "code", message: "That code didn't work. Enter the current one from your authenticator app." }] });
    }
    if (!req.headers["idempotency-key"]) return send(400, { code: "idempotency_key_required", detail: "Send an Idempotency-Key." });
    if (!control.confirmed) return send(401, { code: "reauthentication_required", detail: "Confirm it's you." });
    // The design review's confirmation states: another job holds the project; the rollback target moved.
    if (url === "/api/v1/projects/vclubroom-prod/deploy") {
      return send(409, { code: "conflict", detail: "Another job for vclubroom-prod hasn't finished yet.", job_id: 61 });
    }
    if (url === "/api/v1/projects/vclubroom-prod/rollback") {
      if (body.version === "v1.4.0") return send(202, { id: 58 });
      return send(409, { code: "rollback_target_changed", detail: "The version before the live one is now v1.4.0." });
    }
    if (url === "/api/v1/projects/shop/deploy" || url === "/api/v1/projects/shop/rollback") return send(202, { id: 42 });
    return send(404, { code: "not_found", detail: "There's nothing here." });
  });
}

/** Answers from the rich data (mock-rich.mjs), errors on purpose, and empty job lists for other filters. */
function richAnswer(url, res) {
  const u = new URL(url, "http://mock");
  const detail = /^\/api\/v1\/jobs\/(\d+)$/.exec(u.pathname);
  if (detail && richDetail(Number(detail[1]))) return richDetail(Number(detail[1]));
  const lines = /^\/api\/v1\/jobs\/(\d+)\/log\/lines$/.exec(u.pathname);
  if (lines && richDetail(Number(lines[1]))) {
    const id = Number(lines[1]);
    const after = Number(u.searchParams.get("after_seq") ?? -1);
    const page = richLog(id).filter((l) => l.seq > after).slice(0, 1000);
    const state = richDetail(id).state;
    const running = state === "sent" || state === "running" || state === "lost";
    return { lines: page, next_seq: page.at(-1)?.seq ?? after, done: !running && page.length < 1000 };
  }
  const file = /^\/api\/v1\/jobs\/(\d+)\/log\.txt$/.exec(u.pathname);
  if (file) {
    const id = Number(file[1]);
    const all = richDetail(id) ? richLog(id) : (answers[`/api/v1/jobs/${id}/log/lines?after_seq=-1`]?.lines ?? null);
    if (!all) return undefined;
    const j = richDetail(id) ?? answers[`/api/v1/jobs/${id}`];
    const name = j.kind === "rollback" ? ["rollback", j.version, j.project, id] : ["deploy", j.version, j.project, id];
    res.writeHead(200, { "content-type": "text/plain; charset=utf-8", "content-disposition": `attachment; filename="${name.filter(Boolean).join("-")}.log"` });
    res.end(all.map((l) => l.text).join("\n") + "\n");
    return "handled";
  }
  if (u.pathname === "/api/v1/jobs") {
    const project = u.searchParams.get("project");
    if (project === "broken") return undefined; // answered 500 below
    if (project === "unreachable") {
      res.socket?.destroy();
      return "handled";
    }
    if (control.rich) {
      const states = u.searchParams.get("state")?.split(",");
      const by = u.searchParams.get("requested_by");
      const before = Number(u.searchParams.get("before") ?? Infinity);
      const items = richJobs.filter((j) => (!project || j.project === project) && (!states || states.includes(j.state)) && (!by || j.by === by) && j.id < before);
      const page = items.slice(0, 6);
      return { items: page, next: items.length > 6 ? String(page.at(-1).id) : null };
    }
    if (!(url in answers)) return { items: [], next: null };
  }
  if (control.rich && u.pathname === "/api/v1/projects") return richProjects;
  if (u.pathname === "/api/v1/projects/vclubroom-prod") return { ...richProjects[0], versions: [], versions_error: null, versions_read_at: null, rollback_unavailable: null, rollback_target: "v1.4.0", history: [], promoted_from: null, promotion: null };
  return undefined;
}

function handle(req, res, waited = false) {
  const send = (status, body) => {
    if (status === 204) {
      res.writeHead(204);
      return res.end();
    }
    res.writeHead(status, { "content-type": status < 400 ? "application/json" : "application/problem+json" });
    res.end(JSON.stringify(body));
  };
  const switched = /^\/__control\/(\w+)\/(on|off)$/.exec(req.url ?? "");
  if (switched) {
    control[switched[1]] = switched[2] === "on";
    return send(200, control);
  }
  if (req.url === "/__ended") return send(200, { ended });
  if (control.slowMe && !waited && req.url === "/api/v1/me") {
    setTimeout(() => handle(req, res, true), 3_000);
    return;
  }
  if (control.slow && !waited && !(req.url ?? "").includes("/session/") && req.url !== "/api/v1/me") {
    setTimeout(() => handle(req, res, true), 4_000);
    return;
  }
  if (control.empty && (req.url === "/api/v1/projects" || req.url?.startsWith("/api/v1/servers"))) return send(200, []);
  if (control.down || /[?&]project=broken(&|$)/.test(req.url ?? "")) return send(503, { code: "unavailable", detail: "Halite Deploy is restarting." });
  if (req.headers["halite-frontend-secret"] !== secret) return send(401, { code: "invalid_frontend" });
  if (!(req.headers.cookie ?? "").split("; ").includes(cookie)) return send(401, { code: "invalid_token" });
  const url = req.url ?? "";
  if (req.method === "POST") return post(url, req, send);
  const rich = richAnswer(url, res);
  if (rich === "handled") return;
  if (rich !== undefined) return send(200, rich);
  const answer = answers[url];
  calls[url] = (calls[url] ?? 0) + 1;
  const body = controlled(url, typeof answer === "function" ? answer(calls[url] - 1) : answer);
  return body ? send(200, body) : send(404, { code: "not_found" });
}

createServer((req, res) => handle(req, res)).listen(Number(process.env.MOCK_API_PORT), "127.0.0.1");

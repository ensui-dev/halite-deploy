// A stand-in for the Rust app's API, for the end-to-end tests: it answers only with the right
// frontend secret and session cookie, as the real one does.
import { createServer } from "node:http";

const secret = process.env.HALITE_FRONTEND_SECRET;
const cookie = `${process.env.HALITE_SESSION_COOKIE}=e2e-session`;
const answers = {
  "/api/v1/me": { login: "dee", role: "admin" },
  "/api/v1/servers": [
    { name: "prod", online: true, revoked: false, host_version: "0.9.0", agent_version: null, last_seen: 1765100000 },
    { name: "edge", online: false, revoked: false, host_version: null, agent_version: null, last_seen: null },
  ],
  "/api/v1/servers?include_revoked=true": [
    { name: "prod", online: true, revoked: false, host_version: "0.9.0", agent_version: null, last_seen: 1765100000 },
    { name: "edge", online: false, revoked: false, host_version: null, agent_version: null, last_seen: null },
    { name: "old-box", online: false, revoked: true, host_version: "0.8.0", agent_version: null, last_seen: 1764000000 },
  ],
  "/api/v1/projects": [
    {
      name: "shop", server: "prod", display_name: null, description: null, timeout: null, pending_images: null,
      current_version: "v1.4.2", last_deploy: { job_id: 42, at: 1765100000, outcome: "succeeded" },
    },
    {
      name: "blog", server: "edge", display_name: "The blog", description: null, timeout: null, pending_images: null,
      current_version: null, last_deploy: null,
    },
  ],
  "/api/v1/jobs": {
    items: [
      { id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "dee", started_at: 1765099958, finished_at: 1765100000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null },
      { id: 41, project: "shop", kind: "rollback", version: "", state: "busy", by: "dee", started_at: 1765090000, finished_at: 1765090001, duration_ms: null, message: "Another job was running.", abandoned_by: null, abandoned_at: null },
    ],
    next: "41",
  },
  "/api/v1/jobs?state=failed%2Clost": {
    items: [
      { id: 45, project: "shop", kind: "deploy", version: "v2.0.0", state: "failed", by: "dee", started_at: Math.floor(Date.now() / 1000) - 7200, finished_at: null, duration_ms: 60000, message: "Health check timed out", abandoned_by: null, abandoned_at: null },
      { id: 30, project: "shop", kind: "deploy", version: "v1.0.0", state: "failed", by: "dee", started_at: 1700000000, finished_at: 1700000060, duration_ms: 60000, message: null, abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/jobs?state=sent%2Crunning": {
    items: [
      { id: 46, project: "blog", kind: "deploy", version: "v0.3.0", state: "running", by: "dee", started_at: Math.floor(Date.now() / 1000) - 30, finished_at: null, duration_ms: null, message: null, abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/jobs?before=41": { items: [], next: null },
  "/api/v1/jobs?state=failed": { items: [], next: null },
  "/api/v1/jobs?state=rejected%2Cbusy": {
    items: [
      { id: 41, project: "shop", kind: "rollback", version: "", state: "busy", by: "dee", started_at: 1765090000, finished_at: 1765090001, duration_ms: null, message: "Another job was running.", abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
  "/api/v1/projects/shop": {
    name: "shop", server: "prod", display_name: null, description: "The shop's storefront.", timeout: null,
    pending_images: ["registry.example/shop-new"], current_version: "v1.4.2",
    last_deploy: { job_id: 42, at: 1765100000, outcome: "succeeded" },
    versions: [
      { version: "v2.0.0", candidate: false, published_at: 1765000000, major_from_current: true },
      { version: "v1.5.0", candidate: false, published_at: 1764900000, major_from_current: false },
      { version: "v1.4.2", candidate: false, published_at: 1764800000, major_from_current: false },
      { version: "v1.4.1", candidate: false, published_at: 1764700000, major_from_current: false },
    ],
    versions_error: null, versions_read_at: 1765100000, rollback_unavailable: null, rollback_target: "v1.4.1",
    history: [
      { id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "dee", started_at: 1765099958, finished_at: 1765100000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null },
    ],
    promoted_from: "shop-qa", promotion: null,
  },
  "/api/v1/jobs/42": {
    id: 42, project: "shop", kind: "deploy", version: "v1.4.2", state: "succeeded", by: "dee", started_at: 1765099958, finished_at: 1765100000, duration_ms: 42000, message: null, abandoned_by: null, abandoned_at: null,
    live_before: "v1.4.1", live_after: "v1.4.2",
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
    id: 44, project: "shop", kind: "deploy", version: "v2.0.0", by: "dee", started_at: 1765100100, abandoned_by: null, abandoned_at: null, live_before: "v1.4.2",
    ...(n === 0
      ? { state: "running", finished_at: null, duration_ms: null, message: null, live_after: null }
      : { state: "failed", finished_at: 1765100160, duration_ms: 60000, message: "Health check timed out after 60 s", live_after: "v1.4.2" }),
  }),
  "/api/v1/jobs/44/log/lines?after_seq=-1": { lines: [{ seq: 1, stream: "stdout", text: "pulling images" }], next_seq: 1, done: false },
  "/api/v1/jobs/44/log/lines?after_seq=1": { lines: [{ seq: 2, stream: "stderr", text: "health check timed out" }], next_seq: 2, done: true },
};
const calls = {};

// Switches a test flips through /__control/<name>/<on|off> (no secret: the port is local to the run).
const control = { finished: false, down: false };
const blogFailed = { id: 46, project: "blog", kind: "deploy", version: "v0.3.0", state: "failed", by: "dee", started_at: Math.floor(Date.now() / 1000) - 30, finished_at: Math.floor(Date.now() / 1000), duration_ms: 30000, message: "The container exited", abandoned_by: null, abandoned_at: null };
function controlled(url, body) {
  if (!control.finished) return body;
  if (url === "/api/v1/jobs?state=sent%2Crunning") return { items: [], next: null };
  if (url === "/api/v1/jobs?state=failed%2Clost") return { ...body, items: [blogFailed, ...body.items] };
  return body;
}

// Writes: the web needs a recent second factor ("Confirm it's you"), then the action starts job 42.
let confirmed = false;
function post(url, req, send) {
  let raw = "";
  req.on("data", (c) => (raw += c));
  req.on("end", () => {
    const body = raw ? JSON.parse(raw) : {};
    if (url === "/api/v1/session/confirm") {
      if (body.code === "123456") {
        confirmed = true;
        return send(204, null);
      }
      return send(400, { code: "validation", detail: "Check the field.", errors: [{ field: "code", message: "That code didn't work. Enter the current one from your authenticator app." }] });
    }
    if (!req.headers["idempotency-key"]) return send(400, { code: "idempotency_key_required", detail: "Send an Idempotency-Key." });
    if (!confirmed) return send(401, { code: "reauthentication_required", detail: "Confirm it's you." });
    if (url === "/api/v1/projects/shop/deploy" || url === "/api/v1/projects/shop/rollback") return send(202, { id: 42 });
    return send(404, { code: "not_found", detail: "There's nothing here." });
  });
}

createServer((req, res) => {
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
  if (control.down) return send(503, { code: "unavailable", detail: "Halite Deploy is restarting." });
  if (req.headers["halite-frontend-secret"] !== secret) return send(401, { code: "invalid_frontend" });
  if (!(req.headers.cookie ?? "").split("; ").includes(cookie)) return send(401, { code: "invalid_token" });
  const url = req.url ?? "";
  if (req.method === "POST") return post(url, req, send);
  const answer = answers[url];
  calls[url] = (calls[url] ?? 0) + 1;
  const body = controlled(url, typeof answer === "function" ? answer(calls[url] - 1) : answer);
  return body ? send(200, body) : send(404, { code: "not_found" });
}).listen(Number(process.env.MOCK_API_PORT), "127.0.0.1");

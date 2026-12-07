// A stand-in for the Rust app's API, for the end-to-end tests: it answers only with the right
// frontend secret and session cookie, as the real one does.
import { createServer } from "node:http";

const secret = process.env.HALITE_FRONTEND_SECRET;
const cookie = `${process.env.HALITE_SESSION_COOKIE}=e2e-session`;
const answers = {
  "/api/v1/me": { login: "dee", role: "admin" },
  "/api/v1/servers": [
    { name: "prod", online: true, host_version: "0.9.0", last_seen: 1765100000 },
    { name: "edge", online: false, host_version: null, last_seen: null },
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
  "/api/v1/jobs?before=41": { items: [], next: null },
  "/api/v1/jobs?state=failed": { items: [], next: null },
  "/api/v1/jobs?state=rejected%2Cbusy": {
    items: [
      { id: 41, project: "shop", kind: "rollback", version: "", state: "busy", by: "dee", started_at: 1765090000, finished_at: 1765090001, duration_ms: null, message: "Another job was running.", abandoned_by: null, abandoned_at: null },
    ],
    next: null,
  },
};

createServer((req, res) => {
  const send = (status, body) => {
    res.writeHead(status, { "content-type": status < 400 ? "application/json" : "application/problem+json" });
    res.end(JSON.stringify(body));
  };
  if (req.headers["halite-frontend-secret"] !== secret) return send(401, { code: "invalid_frontend" });
  if (!(req.headers.cookie ?? "").split("; ").includes(cookie)) return send(401, { code: "invalid_token" });
  const body = answers[req.url ?? ""];
  return body ? send(200, body) : send(404, { code: "not_found" });
}).listen(Number(process.env.MOCK_API_PORT), "127.0.0.1");

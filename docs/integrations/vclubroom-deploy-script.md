# Integration: Virtual Clubroom's deploy script

The contract the agent's `script` driver (story E2-S3a) is built against. Source: vclubroom-dev, 2026-11-28; script `deploy/deploy.sh` on Virtual Clubroom's branch `feat/E22-S02-release-images` (commits 58ea004 and d174d65), tested piped as the agent will run it.

## Commands
| Call | Does |
|---|---|
| `deploy.sh vX.Y.Z [--major] --by <login>` | deploy that version |
| `deploy.sh rollback --by <login>` | put the previous version back (never blocked by the major rule) |
| `deploy.sh status --json` | one line of JSON on stdout, nothing else |
| `deploy.sh main` | build main on the server (not used by the agent). Since commit d174d65, options without a command also mean this (`deploy.sh --by x` = `deploy.sh main --by x`) |

Options may come in any order after the command. **Agent rule:** the command (`vX.Y.Z`, `rollback` or `status`) is always the first argument and is never omitted; the driver builds the argument list from a closed set of forms and has a test that no form starts with an option, because a missing command would build and deploy `main`. `--by` must match `^[a-z0-9][a-z0-9-]{0,38}$`, otherwise exit 2. Versions are validated against `^v\d+\.\d+\.\d+$` before anything runs (the agent's own rule, 1–4 digits per part, is stricter).

## Exit codes → job outcome
| Code | Meaning | Halite outcome |
|---|---|---|
| 0 | live and healthy | `succeeded` |
| 1 | failed, but nothing changed (backup or fetch failed) **or** the previous version is live again | `failed` (read `status --json` afterwards to show which version is live) |
| 2 | rejected, nothing changed: bad arguments, unknown tag, `--major` missing, no previous version for rollback, no `.env`, dirty clone | `rejected` |
| 3 | another deploy is running | `busy` |
| 4 | failed **and** the previous version couldn't be put back | `broken`: alert (highest severity in the dashboard and notifications) |

## Output
- Progress goes to stdout as plain UTF-8 lines (✓/✖ markers, no colour), one line per step when not on a terminal (compose runs with `--ansi never --progress plain`), printed as each step happens.
- Only the final ✖ line goes to stderr. Stream both; show the stderr line as the job's outcome message.

## `status --json`
```json
{"live":"v9.1.1","previous":"v9.1.0","healthy":true,
 "services":{"backend":"healthy","proxy":"running"},
 "last":{"time":"2026-11-28T05:45:54+00:00","user":"mario-f","from":"v9.1.0","to":"v9.1.1","result":"ok"}}
```
- `live`, `previous`, `last` may be `null`; `last.from` is `null` on a first deploy.
- Versions may also be `main@<short-sha>` (main built on the server). The agent must accept this form in status, but only ever deploys `vX.Y.Z`.
- `services.backend`: `healthy | starting | unhealthy | <container state> | down`; `services.proxy`: `running | <container state> | down`. `healthy` = backend healthy AND proxy running.
- `last.result`: `ok | failed | reverted ok`.

## Major versions
A `vX.Y.Z` whose MAJOR differs from the live version's (either direction) is refused with exit 2 unless `--major` is passed. Not needed when nothing is live, when live is `main@…`, for same-major upgrades, or for rollback. Policy: a new major reaches production only after its review, so the dashboard's confirmation reads **"the review of this major version is done"**. The dashboard predicts the need by comparing the target's MAJOR with `live` from `status --json`, and passes `--major` only after that confirmation.

## Environment and requirements
- The agent runs scripts with a cleared environment, so the project's agent config must provide `HOME` (or `DEPLOY_STATE_DIR`). Set `DEPLOY_STATE_DIR` / `DEPLOY_PROJECT` only if they differ from the defaults (`~/vclubroom-deploys`, `vclubroom-demo`). `IMAGE_REPO` belongs in the clone's `.env`.
- Needs bash, git, Docker Compose v2, flock (util-linux); curl optional.
- State lives in `~/vclubroom-deploys`: `live`, `previous`, `history.log`.

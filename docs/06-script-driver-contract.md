# 6. Script driver contract (v1)

Halite's generic contract for projects that deploy with their own script. Halite owns this contract; projects implement it. Virtual Clubroom's `deploy/deploy.sh` is the first implementation ([integrations/vclubroom-deploy-script.md](integrations/vclubroom-deploy-script.md)), and nothing in Halite's code is specific to it.

## Calls (defaults; each can be remapped per project in the agent config)
| Halite action | Default call |
|---|---|
| deploy | `<script> <version> --by <login>` (+ the major-confirmation flag when confirmed) |
| rollback | `<script> rollback --by <login>` |
| status | `<script> status --json` |

The command is always the first argument. Versions are `vX.Y.Z`.

## Exit codes → outcome
`0` succeeded · `1` failed, a working version is live · `2` rejected, nothing changed · `3` busy (another deploy running) · `4` broken: failed and not restored (alert). Any other code → `failed` with "unexpected exit code" plus the code.

## Output
Progress as plain UTF-8 lines on stdout, no colour, printed as it happens; the final error line on stderr. Halite streams both.

## status --json
One JSON object on stdout:
```json
{"live": "v1.2.3" | null, "previous": "v1.2.2" | null, "healthy": true,
 "services": {"<name>": "<state>", ...},
 "last": {"time": "<ISO 8601>", "user": "<login>", "from": "<version>" | null, "to": "<version>", "result": "<text>"} | null}
```
Unknown extra fields are ignored; version strings that aren't `vX.Y.Z` (e.g. `main@abc123`) are shown as-is but never offered as deploy targets.

## Per-project agent config for this driver
```toml
[[project]]
name = "vclubroom"
driver = "script"
script = "/home/deploy/vclubroom/deploy/deploy.sh"
env = { HOME = "/home/deploy" }        # everything else is cleared
major_flag = "--major"                 # optional: projects with a major-version guard
by_flag = "--by"                       # optional; default "--by"
timeout = "20m"
```
A project whose script uses other words or codes maps them here instead of changing the script; defaults match this contract, so a conforming script needs only `name`, `driver` and `script`.

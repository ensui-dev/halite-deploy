// The @halite packages must come from one halite-common commit on GitHub, never from a
// registry (the @halite scope there isn't ours) or a local path left over from development.
import { readFileSync } from "node:fs";

const lock = readFileSync(new URL("../pnpm-lock.yaml", import.meta.url), "utf8");
const keys = [...lock.matchAll(/^ {2}'(@halite\/[a-z-]+)@(.+)':$/gm)].map((m) => ({ name: m[1], source: m[2] }));
const bad = keys.filter((k) => !/^https:\/\/codeload\.github\.com\/ensui-dev\/halite-common\/tar\.gz\/[0-9a-f]{40}/.test(k.source));
const commits = new Set(keys.map((k) => /[0-9a-f]{40}/.exec(k.source)?.[0]));
if (keys.length === 0 || bad.length > 0 || commits.size !== 1) {
  console.error("The @halite packages must all come from one halite-common commit on GitHub:");
  for (const k of keys) console.error(`  ${k.name}: ${k.source}`);
  process.exit(1);
}
console.log(`@halite packages: ${new Set(keys.map((k) => k.name)).size}, from halite-common ${[...commits][0]}`);

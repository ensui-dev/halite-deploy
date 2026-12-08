import "server-only";
import { read, type Api } from "./api";

/** Lines per API call (the API's own page size). */
export const PAGE = 1000;
/** How many lines the page shows at first, and adds with each "Show earlier lines" (L-1). */
export const WINDOW = 2000;

type Line = Api["LogLine"];

/** The output's window the page holds: `base` is the log's first seq, so line numbers stay true. */
export type OutputWindow = { lines: Line[]; base: number; nextSeq: number; done: boolean };

type Page = { lines: Line[]; next_seq: number; done: boolean };

async function page(id: string, after: number): Promise<Page | null> {
  const r = await read<Api["LogLines"]>(`/api/v1/jobs/${id}/log/lines?after_seq=${after}`);
  return "problem" in r ? null : r.data;
}

/** Lines after `from` up to and including `until` (or to the end), a page at a time. */
async function range(id: string, from: number, until = Infinity): Promise<Page | null> {
  const lines: Line[] = [];
  let after = from;
  for (;;) {
    const p = await page(id, after);
    if (!p) return null;
    lines.push(...p.lines.filter((l) => l.seq <= until));
    const last = p.lines.at(-1);
    if (p.lines.length < PAGE || !last || last.seq >= until) return { lines, next_seq: lines.at(-1)?.seq ?? after, done: until === Infinity && p.done };
    after = p.next_seq;
  }
}

/**
 * The last seq of a log whose page after `full` came back full. The API reads forwards only
 * (`after_seq`), so this steps ahead in growing jumps until a page is short, then narrows down:
 * a few calls instead of reading the whole log (a log holds at most 20,000 lines).
 */
async function lastSeq(id: string, full: number): Promise<number | null> {
  let lo = full;
  let step = PAGE;
  let hi: number;
  for (;;) {
    const p = await page(id, lo + step);
    if (!p) return null;
    if (p.lines.length === PAGE) {
      lo += step;
      step *= 2;
      continue;
    }
    if (p.lines.length > 0) return p.lines.at(-1)?.seq ?? null;
    hi = lo + step;
    break;
  }
  while (hi - lo > 1) {
    const mid = Math.floor((lo + hi) / 2);
    const p = await page(id, mid);
    if (!p) return null;
    if (p.lines.length === 0) hi = mid;
    else if (p.lines.length < PAGE) return p.lines.at(-1)?.seq ?? null;
    else lo = mid;
  }
  return lo;
}

/**
 * The page's first output (L-1): the last 2,000 lines, not the whole log, so a long log doesn't
 * block the page or the browser. Earlier lines load on request; the download is the whole file.
 */
export async function tail(id: string): Promise<OutputWindow> {
  const first = await page(id, -1);
  if (!first) return { lines: [], base: 0, nextSeq: -1, done: false };
  const base = first.lines[0]?.seq ?? 0;
  if (first.lines.length < PAGE) return { lines: first.lines, base, nextSeq: first.next_seq, done: first.done };
  const last = await lastSeq(id, first.next_seq);
  if (last === null) return { lines: first.lines, base, nextSeq: first.next_seq, done: false };
  const from = Math.max(base - 1, last - WINDOW);
  const rest = await range(id, from);
  if (!rest) return { lines: first.lines, base, nextSeq: first.next_seq, done: false };
  return { lines: rest.lines, base, nextSeq: rest.next_seq, done: rest.done };
}

/** Up to 2,000 lines before `before` (seq), for "Show earlier lines". */
export async function earlier(id: string, before: number, base: number): Promise<Line[] | null> {
  const r = await range(id, Math.max(base - 1, before - WINDOW - 1), before - 1);
  return r ? r.lines : null;
}

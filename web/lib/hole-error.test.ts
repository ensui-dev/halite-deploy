import { describe, expect, it } from "vitest";
import { holeError } from "./hole-error";

describe("holeError (pattern 4, E-1)", () => {
  it("says can't reach calmly, with Try again", () => {
    expect(holeError({ kind: "unreachable" })).toEqual({
      title: "Couldn't reach Halite Deploy",
      message: "It didn't answer in 20 s. Check that it's running, then try again.",
      tone: "calm",
      retry: true,
    });
  });
  it("gives a server error's detail, then asks to try again in a moment", () => {
    expect(holeError({ kind: "server", detail: "Halite Deploy is restarting." })).toMatchObject({
      title: "Halite Deploy had a problem",
      message: "Halite Deploy is restarting. Try again in a moment.",
      tone: "danger",
    });
    expect(holeError({ kind: "server", detail: "No full stop" }).message).toBe("No full stop. Try again in a moment.");
    expect(holeError({ kind: "server" }).message).toBe("Try again in a moment.");
  });
  it("offline has no button: it loads by itself", () => {
    expect(holeError({ kind: "offline" })).toMatchObject({ title: "You're offline", tone: "calm", retry: false });
  });
});

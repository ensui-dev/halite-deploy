import { describe, expect, it } from "vitest";
import { servedHere } from "./routes";

describe("which links stay in this app (F-5)", () => {
  it("keeps the overview, History and job pages client-side", () => {
    for (const href of ["/", "/history", "/history?state=failed&before=41", "/jobs/42", "/jobs/42#output"]) expect(servedHere(href)).toBe(true);
  });

  it("loads the Rust app's pages in full", () => {
    for (const href of ["/projects", "/projects/shop", "/servers", "/servers/prod", "/account", "/audit", "/users", "/login", "/jobs/42/log.txt", "/jobsx"]) {
      expect(servedHere(href)).toBe(false);
    }
  });
});

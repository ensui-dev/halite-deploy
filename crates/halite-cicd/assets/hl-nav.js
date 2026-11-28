// Halite CI/CD: the side navigation strip.
//
// - Desktop: the strip is expanded (icons and labels) or collapsed (icons only); the
//   choice is kept in localStorage and applied here, in <head>, before the page paints,
//   so there's no flash. The state lives on <html>, which htmx's boosted navigation
//   doesn't replace.
// - Phones: the strip is a drawer, opened from the top bar and closed by its backdrop,
//   Escape, or following a link.
// Without JavaScript the strip simply stays expanded (on phones it's hidden).
"use strict";
(function () {
  const root = document.documentElement;
  const KEY = "hl-rail";
  try {
    if (localStorage.getItem(KEY) === "collapsed") root.dataset.rail = "collapsed";
  } catch (_) { /* storage blocked: stay expanded */ }

  function setDrawer(open) {
    if (open) root.dataset.drawer = "open"; else delete root.dataset.drawer;
    const button = document.getElementById("hl-menu");
    if (button) button.setAttribute("aria-expanded", String(open));
  }

  function syncToggle() {
    const button = document.getElementById("hl-rail-toggle");
    if (!button) return;
    const collapsed = root.dataset.rail === "collapsed";
    button.setAttribute("aria-expanded", String(!collapsed));
    button.setAttribute("aria-label", collapsed ? "Expand the menu" : "Collapse the menu");
    button.title = collapsed ? "Expand the menu" : "Collapse the menu";
  }

  document.addEventListener("click", function (event) {
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if (target.closest("#hl-rail-toggle")) {
      const collapsed = root.dataset.rail !== "collapsed";
      if (collapsed) root.dataset.rail = "collapsed"; else delete root.dataset.rail;
      try { localStorage.setItem(KEY, collapsed ? "collapsed" : "expanded"); } catch (_) { /* ignore */ }
      syncToggle();
    } else if (target.closest("#hl-menu")) {
      setDrawer(root.dataset.drawer !== "open");
    } else if (target.closest(".rail-backdrop") || target.closest(".rail a")) {
      setDrawer(false);
    }
  });
  document.addEventListener("keydown", function (event) {
    if (event.key === "Escape" && root.dataset.drawer === "open") {
      setDrawer(false);
      const button = document.getElementById("hl-menu");
      if (button) button.focus();
    }
  });
  // The body is replaced on boosted navigation: re-sync the buttons with the state.
  document.addEventListener("DOMContentLoaded", syncToggle);
  document.addEventListener("htmx:afterSettle", function () { setDrawer(false); syncToggle(); });
})();

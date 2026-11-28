// Halite CI/CD: fills streamed page holes (see src/stream.rs).
//
// A page is sent with placeholders (<div id="X" class="hole">skeleton</div>); each slow
// part follows later in the same response as
//   <template id="hl-fill-X">content</template><hl-fill for="X"></hl-fill>
// When the parser reaches <hl-fill>, its template is complete: move the content into the
// placeholder and remove both. Loaded (not deferred) before the body, so holes fill as
// they arrive, and no inline script is needed (the CSP allows only this origin's files).
"use strict";
customElements.define("hl-fill", class extends HTMLElement {
  connectedCallback() {
    const id = this.getAttribute("for");
    const template = id && document.getElementById("hl-fill-" + id);
    const target = id && document.getElementById(id);
    if (template && target) {
      target.replaceChildren(template.content.cloneNode(true));
      target.removeAttribute("aria-busy");
      if (window.htmx) window.htmx.process(target);
    }
    if (template) template.remove();
    this.remove();
  }
});

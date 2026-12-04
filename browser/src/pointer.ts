// Portions adapted from Playwright, Copyright (c) Microsoft Corporation,
// licensed under Apache-2.0. See static/THIRD-PARTY-NOTICES.txt and
// static/LICENSE-APACHE for provenance and the full license.
// Modifications: fixed isolated-world scripts, bounded background-tab waits,
// privacy-limited diagnostics and no force, selector, or arbitrary-code API.

export interface Point { x: number; y: number }

// Playwright's _clickablePoint: clip content quads to the viewport before
// choosing a center, and skip offscreen/zero-area fragments of inline links.
export function visiblePoint(quads: number[][], width: number, height: number): Point | undefined {
  for (const quad of quads) {
    if (quad.length !== 8 || !quad.every(Number.isFinite)) continue;
    const points = [0, 2, 4, 6].map((i) => ({
      x: Math.min(Math.max(quad[i], 0), width),
      y: Math.min(Math.max(quad[i + 1], 0), height),
    }));
    const area = Math.abs(points.reduce((sum, p, i) => {
      const next = points[(i + 1) % points.length];
      return sum + (p.x * next.y - next.x * p.y) / 2;
    }, 0));
    if (area > 0.99) return points.reduce((sum, p) => ({ x: sum.x + p.x / 4, y: sum.y + p.y / 4 }), { x: 0, y: 0 });
  }
  return undefined;
}

// Points to try inside an element when its centre is covered: the centre of
// each visible fragment first, then a grid across it, kept a few pixels in
// from its edges. A person clicks wherever the control shows; the hit test
// still has to find the control itself at the chosen point.
export function candidatePoints(quads: number[][], width: number, height: number): Point[] {
  const points: Point[] = [];
  const add = (point: Point) => { if (!points.some((p) => Math.abs(p.x - point.x) < 1 && Math.abs(p.y - point.y) < 1)) points.push(point); };
  const visible = quads.filter((quad) => visiblePoint([quad], width, height));
  // Every fragment's centre comes first, so a wrapped link's later lines are
  // tried before the grids that fill the list.
  for (const quad of visible) add(visiblePoint([quad], width, height)!);
  for (const quad of visible) {
    const xs = [0, 2, 4, 6].map((i) => Math.min(Math.max(quad[i], 0), width));
    const ys = [1, 3, 5, 7].map((i) => Math.min(Math.max(quad[i], 0), height));
    const left = Math.min(...xs), right = Math.max(...xs), top = Math.min(...ys), bottom = Math.max(...ys);
    const inset = Math.min(3, (right - left) / 4, (bottom - top) / 4);
    for (const fy of [0.5, 0.25, 0.75, 0.1, 0.9]) {
      for (const fx of [0.5, 0.25, 0.75, 0.1, 0.9]) {
        add({
          x: Math.min(Math.max(left + (right - left) * fx, left + inset), right - inset),
          y: Math.min(Math.max(top + (bottom - top) * fy, top + inset), bottom - inset),
        });
      }
    }
  }
  return points;
}

// Interactive by what they are: a click on one of these does what it does,
// not what an element around it does. The one list the hit test, the
// engine's check of where a click lands and its guard at event time all
// use, so an element drawn over a control between them is judged the same.
export const INDEPENDENT_CONTROL = 'a[href], audio[controls], button, details, embed, iframe, img[usemap], img[controls], input, label, object[usemap], select, textarea, video[controls], summary, [contenteditable]:not([contenteditable="false"]), [role="button"], [role="link"], [role="checkbox"], [role="radio"], [role="switch"], [role="option"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="tab"], [role="treeitem"], [tabindex]';

// Whether a click on `surface` activates `control`: the control itself; a
// label that names that exact native radio or checkbox (its standard
// activation surface when CSS hides the input); or the clickable element the
// control is part of, such as a flight's card whose own parts (a duration
// drawn over the card, an overlay that takes the card's clicks) cover the
// control. That element must say it's clickable (an interactive tag or role,
// `onclick`, or the start of a `cursor: pointer` region), contain the
// control, and be no bigger than half the window, so a page-wide wrapper
// never counts. A person's click on the control lands on it just the same.
// Self-contained: serialized into the extension's isolated world.
export function activates(surface: Element, control: Element): boolean {
  if (surface === control) return true;
  if (surface instanceof HTMLLabelElement) {
    return surface.control === control && control instanceof HTMLInputElement && ["checkbox", "radio"].includes(control.type);
  }
  let inside = false;
  for (let element: Element | null = control; element; element = element.assignedSlot ?? element.parentElement ?? (element.getRootNode() as ShadowRoot).host ?? null) {
    if (element === surface) { inside = true; break; }
  }
  const document = surface.ownerDocument;
  if (!inside || surface === document.documentElement || surface === document.body) return false;
  const style = getComputedStyle(surface);
  const parent = surface.parentElement;
  const startsPointer = style.cursor === "pointer" && (!parent || getComputedStyle(parent).cursor !== "pointer");
  const clickable = surface.matches('a[href], button, label, summary, [onclick], [role="button"], [role="link"], [role="option"], [role="radio"], [role="checkbox"], [role="switch"], [role="tab"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="treeitem"], [role="gridcell"], [role="row"]') || startsPointer;
  if (!clickable) return false;
  const box = surface.getBoundingClientRect();
  return box.width > 0 && box.height > 0 && box.width * box.height <= innerWidth * innerHeight * 0.5;
}

// Self-contained: this function is serialized into the extension's isolated
// world. Its arguments and source are extension-owned, never model-supplied.
// Adapted from Playwright's expectHitTarget. Walk roots outside-in, including
// closed roots reached from the target; CDP's hit node alone is retargeted and
// is not evidence that a shadow/slotted/contents target is covered.
function hitTarget(target: Element, point: Point, control: Element = target, activates: (surface: Element, control: Element) => boolean = () => false, independent = ""): string | null {
  if (target !== control && !activates(target, control)) {
    return "what the click would land on no longer belongs to the requested control; read the page again";
  }
  const parent = (element: Element): Element | null =>
    element.parentElement ?? (element.getRootNode() as ShadowRoot).host ?? null;
  const roots: (Document | ShadowRoot)[] = [];
  for (let element: Element | null = target; element;) {
    const root = element.getRootNode() as Document | ShadowRoot;
    if (root.nodeType !== 9 && !(root as ShadowRoot).host) return "the target is detached";
    roots.push(root);
    element = root.nodeType === 9 ? null : (root as ShadowRoot).host;
  }
  let hit: Element | undefined;
  for (let index = roots.length - 1; index >= 0; index--) {
    const root = roots[index];
    const elements = root.elementsFromPoint(point.x, point.y);
    const single = root.elementFromPoint(point.x, point.y);
    if (single && elements[0] && parent(single) === elements[0] && getComputedStyle(single).display === "contents") {
      // Chromium 1342092: elementsFromPoint can omit display:contents nodes.
      elements.unshift(single);
    }
    if (elements[0]?.shadowRoot === root && elements[1] === single) elements.shift();
    if (!elements[0]) break;
    hit = elements[0];
    if (index && hit !== (roots[index - 1] as ShadowRoot).host) break;
  }
  for (let element: Element | null | undefined = hit; element; element = element.assignedSlot ?? parent(element)) {
    if (element === target) return null;
    // A dialog, a modal or a fixed or sticky layer inside the card is a layer
    // of its own, never part of what the card does.
    if (target !== control && element !== control && (element.matches('dialog, [role="dialog"], [role="alertdialog"], [aria-modal="true"]') ||
      ["fixed", "sticky"].includes(getComputedStyle(element).position))) {
      return `a layer of its own (<${element.localName}>) is drawn over that control; close it, then read the page again`;
    }
    // HTML interactive content plus ARIA/focusable controls: label activation
    // must not borrow the painted surface of another independent action.
    if (target !== control && element !== control && element.matches(independent)) {
      return `a different interactive element <${element.localName}> is drawn over that control; read the page again`;
    }
  }
  // No outerHTML, textContent, URLs, field values or arbitrary attributes.
  // A short accessible label helps distinguish a consent dialog from a bug.
  const tag = hit?.localName ?? "viewport";
  const role = hit?.getAttribute("role")?.slice(0, 40);
  const label = hit?.getAttribute("aria-label")?.replace(/\s+/g, " ").slice(0, 120);
  // A fixed or sticky layer the hit belongs to (a cookie banner, a bar along
  // the bottom, a sticky header): where it sits, and its own role and label.
  let layer = "";
  for (let element: Element | null | undefined = hit; element; element = parent(element)) {
    const position = getComputedStyle(element).position;
    if (position !== "fixed" && position !== "sticky") continue;
    const box = element.getBoundingClientRect();
    const where = box.top <= 1 && box.bottom < innerHeight * 0.6 ? "along the top of the window"
      : box.bottom >= innerHeight - 1 && box.top > innerHeight * 0.4 ? "along the bottom of the window"
      : "over the page";
    const layerRole = element === hit ? undefined : element.getAttribute("role")?.slice(0, 40);
    const layerLabel = element === hit ? undefined : element.getAttribute("aria-label")?.replace(/\s+/g, " ").slice(0, 120);
    layer = `, part of a ${position} <${element.localName}>${layerRole ? ` role=${JSON.stringify(layerRole)}` : ""}${layerLabel ? ` name=${JSON.stringify(layerLabel)}` : ""} ${where}`;
    break;
  }
  // Usually a cookie or consent banner, a sticky header, or an element still
  // off-screen: say what and how to clear it, so a model doesn't click the
  // same spot again (one chat in production retried ten times).
  return `Something is drawn over that element: it's covered by <${tag}>${role ? ` role=${JSON.stringify(role)}` : ""}${label ? ` name=${JSON.stringify(label)}` : ""}${layer}. Close or dismiss that (read the page for its close control) or ask the person, then read the page again and try again; where nothing names it, look with browser_screenshot and use browser_click_at`;
}

export interface PointerState {
  reason: string | null;
  width: number;
  height: number;
}

function state(this: Element, surface: Element = this, activates: (surface: Element, control: Element) => boolean = () => false): PointerState {
  let reason: string | null = null;
  if (!this.isConnected || !surface.isConnected) reason = "the target is detached; read the page again";
  // CDP content quads are in the main viewport. Do not mix them with a
  // different document's hit-test coordinates or bypass a covering iframe.
  else if (this.ownerDocument !== document) reason = "clicks inside this frame are not supported; open its page in a separate allowed tab";
  else if (surface !== this && !activates(surface, this)) {
    reason = "what the click would land on no longer belongs to the requested control; read the page again";
  }
  else if (getComputedStyle(surface).visibility !== "visible" || getComputedStyle(surface).display === "none") reason = "that element isn't visible on the page";
  else {
    for (const start of new Set([this, surface])) {
      for (let element: Element | null = start; element; element = element.assignedSlot ?? element.parentElement ?? (element.getRootNode() as ShadowRoot).host ?? null) {
        if (element.matches(":disabled") || element.getAttribute("aria-disabled") === "true" || element.hasAttribute("inert")) {
          reason = "that element is disabled";
          break;
        }
      }
    }
  }
  return { reason, width: innerWidth, height: innerHeight };
}

export const POINTER_STATE = `function (surface) { return (${state.toString()}).call(this, surface, ${activates.toString()}); }`;
export const HIT_TARGET = `function (surface, point) { return (${hitTarget.toString()})(surface, point, this, ${activates.toString()}, ${JSON.stringify(INDEPENDENT_CONTROL)}); }`;

// The clickable element `this` control is part of, when a click can't reach
// the control itself: what covers it at `point` belongs to that element too
// (a card's own overlay), or, with no point, the control has no size or no
// visible part (a hidden input inside a styled option). Null when there is
// none, or when what covers it is an interactive element of its own.
function activationSurface(this: Element, point: Point | null, activates: (surface: Element, control: Element) => boolean): Element | null {
  const parent = (element: Element): Element | null =>
    element.assignedSlot ?? element.parentElement ?? (element.getRootNode() as ShadowRoot).host ?? null;
  const mine = new Set<Element>();
  for (let element: Element | null = this; element; element = parent(element)) mine.add(element);
  let start: Element | null = parent(this);
  if (point) {
    let hit = (this.getRootNode() as Document | ShadowRoot).elementFromPoint(point.x, point.y);
    while (hit?.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(point.x, point.y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    if (!hit) return null;
    start = null;
    for (let element: Element | null = hit; element; element = parent(element)) {
      if (mine.has(element)) { start = element; break; }
      // A dialog, a modal or a fixed or sticky layer is drawn over the card,
      // not by it (a card's own duration layer is neither).
      if (element.matches('dialog, [role="dialog"], [role="alertdialog"], [aria-modal="true"]') ||
        ["fixed", "sticky"].includes(getComputedStyle(element).position)) return null;
    }
    if (!start || start === this) return null;
  }
  for (let element = start; element; element = parent(element)) {
    if (activates(element, this) && element !== this) return element;
  }
  return null;
}
// The `index`-th control of the layer drawn over `this` at `point`: the
// fixed or sticky layer, dialog or modal the covering element belongs to,
// else the outermost element around it that doesn't hold `this` (as
// Playwright names the root of what intercepts a click). Buttons and links
// that show, in document order. Self-contained, serialized.
function overlayControlAt(this: Element, point: Point, index: number): Element | null {
  const parent = (element: Element): Element | null =>
    element.assignedSlot ?? element.parentElement ?? (element.getRootNode() as ShadowRoot).host ?? null;
  let hit = document.elementFromPoint(point.x, point.y);
  while (hit?.shadowRoot) {
    const inner = hit.shadowRoot.elementFromPoint(point.x, point.y);
    if (!inner || inner === hit) break;
    hit = inner;
  }
  if (!hit) return null;
  let layer: Element | null = null;
  let outer: Element = hit;
  for (let element: Element | null = hit; element && element !== document.body && element !== document.documentElement; element = parent(element)) {
    if (element.contains(this)) break;
    outer = element;
    const position = getComputedStyle(element).position;
    if (!layer && (position === "fixed" || position === "sticky" || element.matches('dialog, [role="dialog"], [role="alertdialog"], [aria-modal="true"]'))) layer = element;
  }
  const root = layer ?? outer;
  const controls: Element[] = [];
  const visit = (node: ParentNode) => {
    for (const element of Array.from(node.querySelectorAll('button, a[href], [role="button"], [role="link"], input[type="button"], input[type="submit"], [onclick]'))) {
      const box = element.getBoundingClientRect();
      if (box.width > 0 && box.height > 0 && getComputedStyle(element).visibility === "visible") controls.push(element);
    }
    for (const element of Array.from(node.querySelectorAll("*"))) if (element.shadowRoot) visit(element.shadowRoot);
  };
  if (root.matches('button, a[href], [role="button"], [onclick]')) controls.push(root);
  visit(root);
  return controls[index] ?? null;
}
export const OVERLAY_CONTROL_AT = `function (point, index) { return (${overlayControlAt.toString()}).call(this, point, index); }`;
export const ACTIVATION_SURFACE = `function (point) { return (${activationSurface.toString()}).call(this, point, ${activates.toString()}); }`;
// Native label association, as used by Playwright's follow-label retargeting.
// Reverse it only for radios/checkboxes: a visible label is their standard
// activation surface when CSS hides the input. Never retarget a password,
// payment field, file picker or arbitrary role/control through a label.
export const LABEL_COUNT = `function () {
  return this instanceof HTMLInputElement && ["checkbox", "radio"].includes(this.type) ? Math.min(this.labels.length, 8) : 0;
}`;
export const LABEL_AT = `function (index) {
  if (!(this instanceof HTMLInputElement) || !["checkbox", "radio"].includes(this.type)) return null;
  const label = this.labels.item(index);
  return label && label.control === this ? label : null;
}`;
// A document hit test retargets closed shadow content to its host. An
// alternate label must not treat that host as harmless painted text. The
// caller inspects only this one hit node's CDP shadow-root metadata.
export const LABEL_DESCENDANT_AT_POINT = `function (point) {
  const hit = this.getRootNode().elementFromPoint(point.x, point.y);
  if (!hit || hit === this) return null;
  for (let element = hit; element; element = element.assignedSlot ?? element.parentElement ?? element.getRootNode().host ?? null) {
    if (element === this) return hit;
  }
  return null;
}`;
// Always instant: a page's `scroll-behavior: smooth` animates a scroll, and
// a background tab may never run that animation, so the element stayed out
// of view until the click timed out ("isn't visible in the viewport").
export const SCROLL_TARGET = `function (alignment) {
  this.scrollIntoView({block: alignment || "nearest", inline: alignment || "nearest", behavior: "instant"});
}`;

// The guard lives only in our isolated world's global object. Page scripts
// cannot replace it. Capture trusted pointer events so a layout shift after
// the last CDP check cannot deliver the click to an unrelated element. Like
// Playwright, check the first press, then keep its result for the release:
// handlers are allowed to intentionally change layout after mousedown.
function installGuard(this: Element, surface: Element, key: string, point: Point, hit: typeof hitTarget, activates: (surface: Element, control: Element) => boolean, only?: string[]): string | null {
  const initial = hit(surface, point, this, activates);
  if (initial) return initial;
  const control = this;
  let result: string | null | undefined;
  const events = only ?? ["pointerdown", "mousedown", "pointerup", "mouseup", "click", "auxclick", "dblclick"];
  const listener = (event: Event) => {
    if (!event.isTrusted) return;
    // A label may move after a press, but it must keep activating the same
    // native radio/checkbox. Rebinding `for` or changing type cannot redirect
    // the click after its first hit check has passed.
    if (surface !== control && !activates(surface, control)) {
      result = "what the click would land on no longer belongs to the requested control; read the page again";
    }
    if (result === undefined) {
      const mouse = event as MouseEvent;
      result = hit(surface, { x: mouse.clientX, y: mouse.clientY }, control, activates);
    }
    if (result) {
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();
    }
  };
  const stop = () => {
    for (const name of events) window.removeEventListener(name, listener, true);
    clearTimeout(timer);
    delete (globalThis as any)[key];
    return result ?? null;
  };
  for (const name of events) window.addEventListener(name, listener, { capture: true, passive: false });
  // Cleanup survives a lost control connection; no permanent event blocker.
  const timer = setTimeout(stop, 15_000);
  (globalThis as any)[key] = { stop, result: () => result ?? null };
  return null;
}

export const INSTALL_POINTER_GUARD = `function (surface, key, point, only) {
  return (${installGuard.toString()}).call(this, surface, key, point, (target, point, control, activates) => (${hitTarget.toString()})(target, point, control, activates, ${JSON.stringify(INDEPENDENT_CONTROL)}), ${activates.toString()}, only);
}`;

export function guardStatus(key: string, stop: boolean): string {
  // key is generated by the extension, not supplied by the page/model.
  return `globalThis[${JSON.stringify(key)}]?.${stop ? "stop" : "result"}() ?? null`;
}

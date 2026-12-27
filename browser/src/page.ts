// Small scripts the extension runs in its own isolated world in a tab
// (cdp.evaluate). Each is a self-contained function, turned into an
// expression with its arguments as JSON: they close over nothing.

import { evaluate, type SendOptions } from "./cdp.js";
import { CAPTURES, INDICATOR_ID } from "./presence.js";

// The edge and label on a connected tab (presence.ts), hidden for a
// screenshot and shown again after.
function hideIndicator(id: string, hidden: boolean): void {
  const host = document.getElementById(id);
  if (host) host.style.display = hidden ? "none" : "";
}

// Blur fields the extension never shows, before a screenshot (`on`), and
// take the blur off after (`!on`). Each capture marks what it blurred with
// its own token, so a late cleanup of one screenshot (one whose tab stalled)
// never takes off a blur a later screenshot still needs. Returns how many
// captures still hold the page.
function blurSensitive(on: boolean, autocomplete: string, words: string, token: string, captures: string): number {
  const ATTR = "data-chat-with-work-blur";
  const root = document.documentElement;
  const others = (el: Element, name: string) =>
    (el.getAttribute(name) ?? "").split(/\s+/).filter((t) => t && t !== token);
  if (!on) {
    document.querySelectorAll(`[${ATTR}]`).forEach((el) => {
      const rest = others(el, ATTR);
      if (rest.length) {
        el.setAttribute(ATTR, rest.join(" "));
      } else {
        (el as HTMLElement).style.removeProperty("filter");
        el.removeAttribute(ATTR);
      }
    });
    const left = others(root, captures);
    if (left.length) root.setAttribute(captures, left.join(" "));
    else root.removeAttribute(captures);
    return left.length;
  }
  root.setAttribute(captures, [...others(root, captures), token].join(" "));
  const autocompleteRe = new RegExp(autocomplete);
  const wordsRe = new RegExp(words, "i");
  let count = 0;
  document.querySelectorAll('input, textarea, [contenteditable], [role="textbox"], [role="spinbutton"]').forEach((el) => {
    const type = (el.getAttribute("type") ?? "").toLowerCase();
    const labels = Array.from((el as HTMLInputElement).labels ?? []).map((l) => l.textContent ?? "");
    const labelledBy = (el.getAttribute("aria-labelledby") ?? "")
      .split(/\s+/)
      .map((id) => (id ? document.getElementById(id)?.textContent ?? "" : ""));
    const text = ["name", "id", "aria-label", "placeholder", "data-testid"]
      .map((a) => el.getAttribute(a) ?? "")
      .concat(labels, labelledBy)
      .join(" ");
    const sensitive =
      (el.tagName === "INPUT" && type === "password") ||
      autocompleteRe.test((el.getAttribute("autocomplete") ?? "").toLowerCase()) ||
      wordsRe.test(text);
    if (sensitive) {
      (el as HTMLElement).style.setProperty("filter", "blur(8px)", "important");
      el.setAttribute(ATTR, [...others(el, ATTR), token].join(" "));
      count++;
    }
  });
  return count;
}

function call(fn: (...args: any[]) => unknown, ...args: unknown[]): string {
  return `(${fn.toString()})(${args.map((a) => JSON.stringify(a)).join(",")})`;
}

// Around a screenshot: the indicator and sensitive fields don't show in it.
export async function prepareForCapture(
  tabId: number,
  patterns: { autocomplete: string; words: string },
  token: string,
): Promise<void> {
  // Hiding the indicator and registering the capture are one evaluation, so
  // an earlier capture's late cleanup can't see no capture and show it again
  // in between.
  const hide = call(hideIndicator, INDICATOR_ID, true);
  const register = call(blurSensitive, true, patterns.autocomplete, patterns.words, token, CAPTURES);
  await evaluate(tabId, `(() => { ${hide}; return ${register}; })()`);
}

export async function afterCapture(
  tabId: number,
  patterns: { autocomplete: string; words: string },
  token: string,
  options: SendOptions = {},
): Promise<void> {
  // Not while another screenshot is still being taken. Releasing and
  // showing are one evaluation, so no capture can start in between. After
  // Stop there's nothing left to show: the page took it off.
  const release = call(blurSensitive, false, patterns.autocomplete, patterns.words, token, CAPTURES);
  const show = call(hideIndicator, INDICATOR_ID, false);
  await evaluate(tabId, `(() => { const left = ${release}; if (!left) ${show}; return left; })()`, options).catch(() => {});
}

export const pageScripts = { call };

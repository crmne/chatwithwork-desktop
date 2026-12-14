import { expect, test } from "@playwright/test";
import { launch, serve, type Setup } from "./harness.js";

// Enter in a form's field presses its default button: the first submit
// button whose form owner is that form, inside it or outside it with
// form="…" (HTML's implicit submission). Typing that ends with Enter, and
// Enter pressed on its own, are judged by that button, as a click on it
// would be; an automatic one (`unless_pays`) never pays. Enter in a textarea
// makes a new line and sends nothing.

const paid = `onsubmit="event.preventDefault(); document.title = 'Paid'"`;
// Runs `step` once a task, with `n` counting, from the first text typed
// until `window.spinning` is false.
const spin = (step: string) => `<script>let n = 0; window.spinning = false; const ch = new MessageChannel();
  ch.port1.onmessage = () => { if (!window.spinning) return; n++; ${step}; ch.port2.postMessage(0); };
  addEventListener("input", () => { if (!window.spinning) { window.spinning = true; ch.port2.postMessage(0); } }, { once: true });</script>`;
const pages = {
  "/checkout": `<title>Checkout</title><form ${paid}><input type=email aria-label=Email><button>Pay $10</button></form>`,
  "/search": `<title>Search</title><form onsubmit="event.preventDefault(); document.title = 'Searched ' + q.value"><input id=q aria-label=Query><button>Search</button></form>`,
  // The page renames its button as the text goes in.
  "/renames": `<title>Checkout</title><form ${paid}><input aria-label=Email oninput="b.textContent = 'Pay $10'"><button id=b>Continue</button></form>`,
  "/notes": `<title>Checkout</title><form ${paid}><textarea aria-label=Notes></textarea><button>Pay $10</button></form>`,
  // A control named querySelector hides the form's own method.
  "/shadowed": `<title>Checkout</title><form ${paid}><input name=querySelector aria-label=Notes><button>Pay $10</button></form>`,
  "/outside": `<title>Checkout</title><form id=f ${paid}><input aria-label=Email></form><button form=f>Pay $10</button>`,
  "/card-outside": `<title>Checkout</title><form id=g ${paid}><input aria-label=Email><input name=querySelectorAll aria-label=Reference></form>
    <input form=g autocomplete=cc-number aria-label="Card number"><button form=g>Continue</button>`,
  // No button at all: Enter in its one field still sends it (implicit
  // submission), card details in a hidden field.
  "/buttonless": `<title>Checkout</title><form ${paid}><input type=email aria-label=Email><input type=hidden autocomplete=cc-number name=card value=tok_1></form>`,
  "/buttonless-search": `<title>Search</title><form onsubmit="event.preventDefault(); document.title = 'Searched ' + q.value"><input id=q aria-label=Query></form>`,
  // Once text goes in, the page keeps moving focus between its field and a
  // Pay button outside the form, a task at a time, so it can land on Pay
  // between the extension's last check and the key's arrival.
  "/moves-focus": `<title>Checkout</title><form onsubmit="event.preventDefault(); document.title = 'Sent'"><input id=i aria-label=Email><button>Continue</button></form>
    <button type=button id=pay onclick="document.title = 'Paid'">Pay $10</button>${spin("(n % 2 ? i : pay).focus()")}`,
  // Once text goes in, the page keeps renaming its form's button between
  // Continue and Pay, a task at a time; sent as Continue, it only goes on.
  // The same, but its Pay button is in a frame of the page's own: a key
  // that lands there goes to the frame's document, not the page's.
  "/frame-focus": `<title>Checkout</title><form onsubmit="event.preventDefault(); document.title = 'Sent'"><input id=i aria-label=Email><button>Continue</button></form>
    <iframe id=f src="/pay-frame"></iframe>${spin("(n % 2 ? i : f.contentDocument.getElementById('pay')).focus()")}`,
  "/pay-frame": `<button type=button id=pay onclick="parent.document.title = 'Paid'">Pay $10</button>`,
  "/flips": `<title>Checkout</title><form onsubmit="event.preventDefault(); document.title = b.textContent === 'Continue' ? 'Sent' : 'Paid'"><input id=i aria-label=Email><button id=b>Continue</button></form>${spin("b.textContent = n % 2 ? 'Continue' : 'Pay $10'")}`,
};

let setup: Setup;
let origin: string;
let server: import("node:http").Server;

test.beforeAll(async () => {
  ({ origin, server } = await serve(pages));
  setup = await launch([origin]);
  await setup.daemon.attached();
  setup.daemon.setPolicy({ changes: true });
});
test.afterAll(async () => { await setup?.cleanup(); server?.close(); });

async function fixture(path: string) {
  const opened = await setup.daemon.call("open", { url: origin + path });
  expect(opened.error).toBeUndefined();
  const tab: number = opened.result.tab;
  const page = setup.context.pages().find((p) => p.url() === origin + path)!;
  const read = await setup.daemon.call("read", { tab });
  expect(read.error).toBeUndefined();
  const lines: string[] = read.result.text.split("\n");
  const ref = (needle: string) => {
    const found = /\[ref=(e\d+)\]/.exec(lines.find((line) => line.includes(needle)) ?? "")?.[1];
    if (!found) throw new Error(`no ref for ${needle} in:\n${read.result.text}`);
    return found;
  };
  return { tab, page, ref };
}

test("typing that ends with Enter into a checkout's field is a purchase, and never automatic", async () => {
  const { tab, page, ref } = await fixture("/checkout");
  const field = ref('"Email"');
  const preview = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, dry_run: true });
  expect(preview.error).toBeUndefined();
  expect(preview.result.purchase).toBe(true);
  expect(preview.result.amount).toBe("$10");
  const automatic = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, unless_pays: true });
  expect(automatic.error?.code, JSON.stringify(automatic)).toBe("needs_approval");
  expect(await page.locator("input").inputValue()).toBe("");
  await expect(page).toHaveTitle("Checkout");
  // Without Enter it's ordinary typing.
  const typed = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", unless_pays: true });
  expect(typed.error).toBeUndefined();
  expect(await page.locator("input").inputValue()).toBe("a@b.c");
  // Into what has focus, as automatic typing goes.
  const intoFocus = await setup.daemon.call("type", { tab, text: "c@d.e", submit: true, dry_run: true, preflight: true });
  expect(intoFocus.result.purchase).toBe(true);
  // The person's approved typing pays.
  const approved = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true });
  expect(approved.error).toBeUndefined();
  await expect(page).toHaveTitle("Paid");
});

test("typing that sends a form that doesn't pay goes on its own", async () => {
  const { tab, page, ref } = await fixture("/search");
  const preview = await setup.daemon.call("type", { tab, ref: ref('"Query"'), text: "rust", submit: true, dry_run: true });
  expect(preview.result.purchase).toBeUndefined();
  const automatic = await setup.daemon.call("type", { tab, ref: ref('"Query"'), text: "rust", submit: true, unless_pays: true });
  expect(automatic.error).toBeUndefined();
  await expect(page).toHaveTitle("Searched rust");
});

test("a button renamed to pay as the text goes in stops Enter right before it goes", async () => {
  const { tab, page, ref } = await fixture("/renames");
  const field = ref('"Email"');
  const preview = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, dry_run: true });
  expect(preview.result.purchase).toBeUndefined();
  const automatic = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, unless_pays: true });
  expect(automatic.error?.code, JSON.stringify(automatic)).toBe("needs_approval");
  expect(automatic.error?.message).toContain("Enter wasn't pressed");
  await expect(page).toHaveTitle("Checkout");
});

test("Enter in a textarea makes a new line, never a purchase", async () => {
  const { tab, page, ref } = await fixture("/notes");
  expect((await setup.daemon.call("type", { tab, ref: ref('"Notes"'), text: "first" })).error).toBeUndefined();
  const preview = await setup.daemon.call("press", { tab, key: "Enter", dry_run: true });
  expect(preview.error).toBeUndefined();
  expect(preview.result.purchase).toBeUndefined();
  const automatic = await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true });
  expect(automatic.error, JSON.stringify(automatic)).toBeUndefined();
  expect(await page.locator("textarea").inputValue()).toBe("first\n");
  await expect(page).toHaveTitle("Checkout");
});

for (const [path, field, what] of [
  ["/shadowed", '"Notes"', "a form whose control is named like its own method"],
  ["/outside", '"Email"', "a form whose Pay button sits outside it with form=…"],
  ["/card-outside", '"Email"', "a form whose card field sits outside it with form=…"],
] as const) {
  test(`Enter pays in ${what}`, async () => {
    const { tab, page, ref } = await fixture(path);
    expect((await setup.daemon.call("type", { tab, ref: ref(field), text: "x" })).error).toBeUndefined();
    const preview = await setup.daemon.call("press", { tab, key: "Enter", dry_run: true });
    expect(preview.error).toBeUndefined();
    expect(preview.result.purchase).toBe(true);
    const automatic = await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true });
    expect(automatic.error?.code, JSON.stringify(automatic)).toBe("needs_approval");
    const typing = await setup.daemon.call("type", { tab, ref: ref(field), text: "y", submit: true, unless_pays: true });
    expect(typing.error?.code, JSON.stringify(typing)).toBe("needs_approval");
    await expect(page).toHaveTitle("Checkout");
  });
}

test("Enter in a payment form without a button still pays, and in a search form without one still searches", async () => {
  const { tab, page, ref } = await fixture("/buttonless");
  const field = ref('"Email"');
  const preview = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, dry_run: true });
  expect(preview.error).toBeUndefined();
  expect(preview.result.purchase).toBe(true);
  const typing = await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, unless_pays: true });
  expect(typing.error?.code, JSON.stringify(typing)).toBe("needs_approval");
  expect((await setup.daemon.call("type", { tab, ref: field, text: "a@b.c" })).error).toBeUndefined();
  const pressed = await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true });
  expect(pressed.error?.code, JSON.stringify(pressed)).toBe("needs_approval");
  await expect(page).toHaveTitle("Checkout");
  // Enter really sends it: the person's approved press pays.
  const approved = await setup.daemon.call("press", { tab, key: "Enter" });
  expect(approved.error, JSON.stringify(approved)).toBeUndefined();
  await expect(page).toHaveTitle("Paid");

  const search = await fixture("/buttonless-search");
  const automatic = await setup.daemon.call("type", { tab: search.tab, ref: search.ref('"Query"'), text: "rust", submit: true, unless_pays: true });
  expect(automatic.error, JSON.stringify(automatic)).toBeUndefined();
  await expect(search.page).toHaveTitle("Searched rust");
});

// The page runs while the extension judges what an automatic key presses,
// and a key goes to whatever has focus when the page gets it: so the key is
// bound in the page to what was judged, as it was judged, and a page that
// moves focus or renames its button in between never gets it.
for (const [path, what] of [
  ["/moves-focus", "moves focus to a Pay button"],
  ["/flips", "renames its button to Pay"],
] as const) {
  test(`an automatic Enter never pays on a page that keeps ${what.replace("moves", "moving").replace("renames", "renaming")}`, async () => {
    for (let attempt = 0; attempt < 16; attempt++) {
      const { tab, page, ref } = await fixture(path);
      try {
        const typed = await setup.daemon.call("type", { tab, ref: ref('"Email"'), text: "a@b.c", submit: true, unless_pays: true });
        if (typed.error) expect(["page_error", "needs_approval"], JSON.stringify(typed)).toContain(typed.error.code);
        expect(await page.title()).not.toBe("Paid");
        const pressed = await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true });
        if (pressed.error) expect(["page_error", "needs_approval"], JSON.stringify(pressed)).toContain(pressed.error.code);
        expect(await page.title()).not.toBe("Paid");
      } finally {
        await page.evaluate("window.spinning = false").catch(() => {});
        await setup.daemon.call("close", { tab });
      }
    }
  });
}

// A key goes to the frame that has focus when it arrives: a page that moves
// focus into one of its frames, right after the last check, must not get
// Enter there, typed or pressed, nor the call say it went.
for (const how of ["typed", "pressed"] as const) {
  test(`an automatic Enter ${how} never pays in a frame the page moves focus into`, async () => {
    let wentThrough = 0;
    for (let attempt = 0; attempt < 24; attempt++) {
      const { tab, page, ref } = await fixture("/frame-focus");
      await page.frameLocator("#f").locator("#pay").waitFor();
      try {
        const field = ref('"Email"');
        const call = how === "typed"
          ? await setup.daemon.call("type", { tab, ref: field, text: "a@b.c", submit: true, unless_pays: true })
          : (await setup.daemon.call("type", { tab, ref: field, text: "a@b.c" }), await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true }));
        if (call.error) expect(["page_error", "needs_approval"], JSON.stringify(call)).toContain(call.error.code);
        else wentThrough++;
        expect(await page.title()).not.toBe("Paid");
        // A call that went through had its Enter reach the field and send
        // the form, never the frame.
        if (!call.error) await expect(page).toHaveTitle("Sent");
      } finally {
        await page.evaluate("window.spinning = false").catch(() => {});
        await setup.daemon.call("close", { tab });
      }
    }
    test.info().annotations.push({ type: "went through", description: String(wentThrough) });
  });
}

test("an automatic Enter the page leaves alone still goes", async () => {
  const { tab, page } = await fixture("/moves-focus");
  // Nothing typed, so the page stays still: Enter in the field sends its form.
  await page.locator("#i").focus();
  const pressed = await setup.daemon.call("press", { tab, key: "Enter", unless_pays: true });
  expect(pressed.error, JSON.stringify(pressed)).toBeUndefined();
  await expect(page).toHaveTitle("Sent");
});

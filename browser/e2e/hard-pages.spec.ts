import { expect, test } from "@playwright/test";
import { resolve } from "node:path";
import { engineAction, launch, serve, type Setup } from "./harness.js";

// The shapes a chat booking flights and buses ran into on real sites, each a
// failure before: a card whose own parts cover its button, a radio with no
// size inside a styled option, a button below the fold of a page that scrolls
// smoothly, a cookie dialog over the page, lists the page draws itself, a
// field that hands focus to a search box of its own, and a checkout's button.

const card = `<!doctype html><title>Flights</title>
<style>
body { margin: 0; font: 16px sans-serif; }
li { position: relative; list-style: none; margin: 12px; padding: 16px; border: 1px solid #999; cursor: pointer; height: 60px; }
.duration { position: absolute; inset: 0; }
</style>
<p id="chosen">Chose nothing</p>
<ul>
  <li data-flight="EZY123" onclick="chosen.textContent = 'Chose ' + this.dataset.flight">
    <span>€45.99</span> <button type="button">Select</button>
    <div class="duration" aria-label="Total duration 2 hr 20 min."></div>
  </li>
</ul>`;

const hiddenRadio = `<!doctype html><title>Fares</title>
<style>
.fare { display: inline-block; padding: 16px; border: 1px solid #999; cursor: pointer; }
.fare input { position: absolute; width: 0; height: 0; opacity: 0; margin: 0; }
</style>
<p id="fare">No fare</p>
<div class="fare" onclick="this.querySelector('input').checked = true; fare.textContent = 'Fare ' + this.dataset.fare" data-fare="Standard">
  <input type="radio" name="fare" aria-label="Standard fare"> Standard
</div>`;

const below = `<!doctype html><title>Long page</title>
<style>
html { scroll-behavior: smooth; }
#box { height: 120px; overflow: auto; scroll-behavior: smooth; border: 1px solid; }
</style>
<p id="count">Clicked 0</p>
<div id="box"><div style="height: 900px"></div><button type="button" onclick="count.textContent = 'Clicked ' + (++window.n)">Inner</button></div>
<div style="height: 3000px"></div>
<button type="button" onclick="count.textContent = 'Clicked ' + (++window.n)">Continue</button>
<script>window.n = 0;</script>`;

const consent = `<!doctype html><title>Consent</title>
<style>
body { margin: 0; font: 16px sans-serif; }
#consent { position: fixed; inset: 0; background: rgba(0,0,0,.5); z-index: 10; display: flex; align-items: center; justify-content: center; }
#consent div { background: #fff; padding: 24px; }
</style>
<p id="went">Searched 0</p>
<button type="button" id="search" style="margin: 120px" onclick="went.textContent = 'Searched 1'">Search buses</button>
<div id="consent"><div>We use cookies.
  <button type="button" onclick="consent.remove()">Accept all</button>
  <button type="button" onclick="consent.remove()">Reject all</button>
</div></div>`;

const lists = `<!doctype html><title>Lists</title>
<style>[role=listbox] { border: 1px solid; margin: 0; padding: 0; } [role=option] { list-style: none; padding: 4px; cursor: pointer; } [hidden] { display: none; }</style>
<div id="city" role="combobox" tabindex="0" aria-expanded="false" aria-controls="cities" aria-label="City" style="border:1px solid;padding:6px;width:200px">Choose a city</div>
<ul id="cities" role="listbox" hidden>
  <li role="option">Berlin</li><li role="option">Milan</li><li role="option">Paris</li>
</ul>
<input id="from" role="combobox" aria-label="From" aria-controls="stations" aria-expanded="false" autocomplete="off">
<ul id="stations" role="listbox" hidden></ul>
<script>
city.addEventListener("click", () => { cities.hidden = !cities.hidden; city.setAttribute("aria-expanded", String(!cities.hidden)); });
cities.addEventListener("click", (e) => { const o = e.target.closest("[role=option]"); if (!o) return; city.textContent = o.textContent; cities.hidden = true; city.setAttribute("aria-expanded", "false"); });
from.addEventListener("input", () => {
  const all = ["Berlin Hbf", "Berlin Südkreuz", "Bern"];
  stations.innerHTML = all.filter((s) => s.toLowerCase().startsWith(from.value.toLowerCase())).map((s) => '<li role="option">' + s + '</li>').join("");
  stations.hidden = !from.value;
});
stations.addEventListener("click", (e) => { const o = e.target.closest("[role=option]"); if (!o) return; from.value = o.textContent; stations.hidden = true; });
</script>`;

const checkout = `<!doctype html><title>Checkout</title>
<form id="pay" onsubmit="event.preventDefault(); done.textContent = 'Booked'">
  <p>Berlin to Milan, 1 adult</p>
  <p class="total">Total: €123.45</p>
  <button type="submit">Book now</button>
</form>
<p id="done">Not booked</p>
<form id="card" onsubmit="event.preventDefault(); paid.textContent = 'Paid'">
  <input autocomplete="cc-number" aria-label="Card number">
  <button type="submit"><span onclick="void 0">Continue</span></button>
</form>
<p id="paid">Not paid</p>`;

// A dialog the page opens inside the card it's about: it's drawn over the
// card's button, but it isn't the card.
const cardDialog = `<!doctype html><title>Flights</title>
<style>li { position: relative; list-style: none; margin: 12px; padding: 16px; border: 1px solid #999; cursor: pointer; height: 60px; }
.backdrop { position: fixed; inset: 0; background: rgb(0 0 0 / 0.3); }</style>
<p id="chosen">Chose nothing</p>
<ul><li data-flight="EZY123" onclick="chosen.textContent = 'Chose ' + this.dataset.flight"><span>€45.99</span> <button type="button">Select</button>
<div class="backdrop" role="dialog" aria-label="Fare rules"></div></li></ul>`;

// A card that opens its details while the button inside it selects the
// flight: a click on the card's overlay would open the details, not select.
const cardDetails = `<!doctype html><title>Flights</title>
<style>li { position: relative; list-style: none; margin: 12px; padding: 16px; border: 1px solid #999; cursor: pointer; height: 60px; }
.duration { position: absolute; inset: 0; }</style>
<p id="chosen">Chose nothing</p><p id="details">Details closed</p>
<ul><li onclick="details.textContent = 'Details open'"><span>€45.99</span>
<button type="button" onclick="event.stopPropagation(); chosen.textContent = 'Chose EZY123'">Select</button>
<div class="duration" aria-label="Total duration 2 hr 20 min."></div></li></ul>`;

// A field that names no list, beside another field's list already open
// with an option of the same name.
const strayList = `<!doctype html><title>Lists</title>
<input id="to" role="combobox" aria-label="Destination" autocomplete="off">
<ul id="recent" role="listbox" aria-label="Recent searches"><li role="option" onclick="picked.textContent = 'Picked recent'">London</li></ul>
<p id="picked">Picked nothing</p>`;

// Lists that name no field: one kept in the page hidden by visibility
// until typing shows it, and one a button opens that stays open while
// several are chosen.
const looseLists = `<!doctype html><title>Lists</title>
<input id="town" role="combobox" aria-label="Town" autocomplete="off">
<ul id="towns" role="listbox" style="visibility:hidden"><li role="option" onclick="town.value = 'Rome'">Rome</li></ul>
<button id="extras" type="button" aria-haspopup="listbox">Extras</button>
<ul id="extraList" role="listbox" aria-multiselectable="true" hidden>
  <li role="option" aria-selected="false">Bag</li><li role="option" aria-selected="false">Seat</li>
</ul>
<p id="picked">none</p>
<script>
town.addEventListener("input", () => { towns.style.visibility = town.value ? "visible" : "hidden"; });
extras.addEventListener("click", () => { extraList.hidden = false; });
extraList.addEventListener("click", (e) => {
  const o = e.target.closest("[role=option]"); if (!o) return;
  o.setAttribute("aria-selected", String(o.getAttribute("aria-selected") !== "true"));
  picked.textContent = [...extraList.querySelectorAll("[aria-selected=true]")].map((x) => x.textContent).join(", ") || "none";
});
</script>`;

const airport = `<!doctype html><title>Airports</title>
<label>From <input id="from" placeholder="From"></label>
<div id="picker" hidden><input id="search" aria-label="Search airports"></div>
<script>
from.addEventListener("focus", () => { picker.hidden = false; search.focus(); });
</script>`;

const frames = `<!doctype html><title>Frames</title>
<p id="clicked">Not clicked</p>
<button type="button" onclick="clicked.textContent = 'Clicked'">Go</button>
<label>Name <input id="name"></label>`;

let setup: Setup, origin: string, server: { close(): void };
test.beforeAll(async () => {
  ({ origin, server } = await serve({ "/card": card, "/hidden-radio": hiddenRadio, "/below": below, "/consent": consent, "/lists": lists, "/checkout": checkout, "/card-dialog": cardDialog, "/card-details": cardDetails, "/stray-list": strayList, "/loose-lists": looseLists, "/airport": airport, "/frames": frames }));
  setup = await launch([origin]);
  await setup.daemon.attached();
  setup.daemon.setPolicy({ changes: true });
});
test.afterAll(async () => { await setup?.cleanup(); server?.close(); });
test.afterEach(async () => {
  for (const page of setup.context.pages()) if (page.url().startsWith(origin)) await page.close();
});

async function fixture(path: string, on: Setup = setup) {
  const opened = await on.daemon.call("open", { url: origin + path });
  expect(opened.error).toBeUndefined();
  const tab: number = opened.result.tab;
  const page = on.context.pages().find((p) => p.url() === origin + path)!;
  const read = await on.daemon.call("read", { tab });
  expect(read.error).toBeUndefined();
  const lines: string[] = read.result.text.split("\n");
  const ref = (needle: string) => {
    const found = /\[ref=(e\d+)\]/.exec(lines.find((line) => line.includes(needle)) ?? "")?.[1];
    if (!found) throw new Error(`no ref for ${needle} in:\n${read.result.text}`);
    return found;
  };
  return { tab, page, ref };
}

for (const engine of [false, true]) {
  const label = engine ? "the bundled engine" : "the extension's own engine";
  const run = (method: string, params: Record<string, unknown>) =>
    engine ? engineAction(setup, method, params) : setup.daemon.call(method, params);

  test(`a button the card's own overlay covers clicks the card, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/card");
    const preview = await run("click", { tab, ref: ref('button "Select"'), submits: false, dry_run: true });
    expect(preview.error).toBeUndefined();
    await expect(page.locator("#chosen")).toHaveText("Chose nothing");
    const clicked = await run("click", { tab, ref: ref('button "Select"'), submits: false });
    expect(clicked.error).toBeUndefined();
    expect(clicked.result.activation_surface).toContain("it's part of");
    await expect(page.locator("#chosen")).toHaveText("Chose EZY123");
  });

  test(`a dialog inside a card is never clicked through as the card, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/card-dialog");
    const covered = await run("click", { tab, ref: ref('button "Select"'), submits: false });
    expect(covered.error, JSON.stringify(covered)).toBeDefined();
    await expect(page.locator("#chosen")).toHaveText("Chose nothing");
  });

  test(`a card that does something else than its covered button is never clicked in its place, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/card-details");
    const covered = await run("click", { tab, ref: ref('button "Select"'), submits: false });
    expect(covered.error, JSON.stringify(covered)).toBeDefined();
    await expect(page.locator("#chosen")).toHaveText("Chose nothing");
    await expect(page.locator("#details")).toHaveText("Details closed");
  });

  test(`a radio with no size inside a styled option clicks the option, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/hidden-radio");
    const clicked = await run("click", { tab, ref: ref('radio "Standard fare"'), submits: false });
    expect(clicked.error).toBeUndefined();
    await expect(page.locator("#fare")).toHaveText("Fare Standard");
  });

  test(`buttons below the fold of a smoothly scrolling page in a background tab are clicked, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/below");
    // Another tab in front, so the group's tab is in the background.
    const front = await setup.context.newPage();
    await front.bringToFront();
    try {
      for (const [name, count] of [['button "Continue"', 1], ['button "Inner"', 2]] as const) {
        const clicked = await run("click", { tab, ref: ref(name), submits: false });
        expect(clicked.error).toBeUndefined();
        await expect(page.locator("#count")).toHaveText(`Clicked ${count}`);
      }
    } finally {
      await front.close();
    }
  });

  test(`a cookie dialog over the page is named with its own controls' refs, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/consent");
    const covered = await run("click", { tab, ref: ref('button "Search buses"'), submits: false });
    expect(covered.error?.code).toBe("page_error");
    expect(covered.error?.message).toContain("Nothing was clicked");
    const reject = /button "Reject all" \[ref=(e\d+)\]/.exec(covered.error?.message ?? "")?.[1];
    expect(reject, covered.error?.message).toBeTruthy();
    await expect(page.locator("#went")).toHaveText("Searched 0");
    expect((await run("click", { tab, ref: reject })).error).toBeUndefined();
    await expect(page.locator("#consent")).toHaveCount(0);
    expect((await run("click", { tab, ref: ref('button "Search buses"'), submits: false })).error).toBeUndefined();
    await expect(page.locator("#went")).toHaveText("Searched 1");
  });

  test(`a checkout's button says it pays and how much, asks for submits, and books when approved, with ${label}`, async () => {
    const { tab, page, ref } = await fixture("/checkout");
    const refused = await run("click", { tab, ref: ref('button "Book now"'), submits: false });
    expect(refused.error?.code).toBe("would_submit");
    expect(refused.error?.message).toContain("submits: true");
    const preview = await run("click", { tab, ref: ref('button "Book now"'), dry_run: true });
    expect(preview.error).toBeUndefined();
    expect(preview.result.purchase).toBe(true);
    expect(preview.result.amount).toBe("€123.45");
    await expect(page.locator("#done")).toHaveText("Not booked");
    // An automatic click: refused by the extension right before the press.
    const automatic = await run("click", { tab, ref: ref('button "Book now"'), unless_pays: true });
    expect(automatic.error?.code, JSON.stringify(automatic)).toBe("needs_approval");
    await expect(page.locator("#done")).toHaveText("Not booked");
    const booked = await run("click", { tab, ref: ref('button "Book now"') });
    expect(booked.error).toBeUndefined();
    await expect(page.locator("#done")).toHaveText("Booked");
  });
}

test("a press inside a submit button of a card form counts as paying", async () => {
  const { tab, page, ref } = await fixture("/checkout");
  const inner = /(?:generic|clickable)[^\n]*"Continue" \[ref=(e\d+)\]/.exec((await setup.daemon.call("read", { tab })).result.text)?.[1] ?? ref('button "Continue"');
  const automatic = await setup.daemon.call("click", { tab, ref: inner, unless_pays: true });
  expect(automatic.error?.code, JSON.stringify(automatic)).toBe("needs_approval");
  await expect(page.locator("#paid")).toHaveText("Not paid");
});

test("a list opener that would send its form is refused before it's pressed", async () => {
  const { tab, page, ref } = await fixture("/checkout");
  const chose = await setup.daemon.call("select", { tab, ref: ref('button "Book now"'), values: ["Milan"] });
  expect(chose.error?.code, JSON.stringify(chose)).toBe("would_submit");
  await expect(page.locator("#done")).toHaveText("Not booked");
});

test("typing goes into the search box a field hands focus to, and is checked by reading it back", async () => {
  const { tab, page, ref } = await fixture("/airport");
  const typed = await engineAction(setup, "type", { tab, ref: ref('textbox "From"'), text: "Berlin" });
  expect(typed.error).toBeUndefined();
  expect(typed.result.typed_into?.name).toBe("Search airports");
  expect(typed.result.verified).toBe(true);
  await expect(page.locator("#search")).toHaveValue("Berlin");
  await expect(page.locator("#from")).toHaveValue("");
});

test("typed text is checked by reading the field back", async () => {
  const { tab, page, ref } = await fixture("/frames");
  for (const typed of [await engineAction(setup, "type", { tab, ref: ref('textbox "Name"'), text: "Ada" }), await setup.daemon.call("type", { tab, ref: ref('textbox "Name"'), text: "Ada" })]) {
    expect(typed.error).toBeUndefined();
    expect(typed.result.verified).toBe(true);
  }
  await expect(page.locator("#name")).toHaveValue("Ada");
});

test("lists the page draws itself are chosen in by opening them and clicking the option", async () => {
  const { tab, page, ref } = await fixture("/lists");
  // The engine takes only native lists, and says so before anything is sent,
  // so the daemon sends a drawn list to the extension's own clicks.
  const begun = await setup.daemon.call("engine_begin", { action: "select", params: { tab, ref: ref('combobox "City"'), values: ["Milan"] } });
  expect(begun.error?.code).toBe("unsupported");
  const preview = await setup.daemon.call("select", { tab, ref: ref('combobox "City"'), values: ["Milan"], dry_run: true });
  expect(preview.error).toBeUndefined();
  await expect(page.locator("#city")).toHaveText("Choose a city");
  const chosen = await setup.daemon.call("select", { tab, ref: ref('combobox "City"'), values: ["Milan"] });
  expect(chosen.error).toBeUndefined();
  await expect(page.locator("#city")).toHaveText("Milan");
  // A field whose list appears as it's typed in.
  const station = await setup.daemon.call("select", { tab, ref: ref('combobox "From"'), values: ["Berlin Südkreuz"] });
  expect(station.error).toBeUndefined();
  await expect(page.locator("#from")).toHaveValue("Berlin Südkreuz");
  const missing = await setup.daemon.call("select", { tab, ref: ref('combobox "City"'), values: ["Rome"] });
  expect(missing.error?.code).toBe("invalid_argument");
  expect(missing.error?.message).toContain("Berlin");
  // A choice that fails after another went in names the one that did.
  const partly = await setup.daemon.call("select", { tab, ref: ref('combobox "City"'), values: ["Paris", "Rome"] });
  expect(partly.error?.code).toBe("invalid_argument");
  expect(partly.error?.message).toContain("Already chosen before that: “Paris”");
  await expect(page.locator("#city")).toHaveText("Paris");
});

test("a field that names no list never chooses in another list already open", async () => {
  const { tab, page, ref } = await fixture("/stray-list");
  const chose = await setup.daemon.call("select", { tab, ref: ref('combobox "Destination"'), values: ["London"] });
  expect(chose.error?.code, JSON.stringify(chose)).toBe("invalid_argument");
  await expect(page.locator("#picked")).toHaveText("Picked nothing");
});

test.describe("another extension's frames in the page", () => {
  let other: Setup;
  test.beforeAll(async () => {
    other = await launch([origin], { extensions: [resolve("e2e/other-extension")] });
    await other.daemon.attached();
    other.daemon.setPolicy({ changes: true });
  });
  test.afterAll(async () => { await other?.cleanup(); });

  test("are taken out, so reading, screenshots, clicks and typing work", async () => {
    const { tab, page, ref } = await fixture("/frames", other);
    // The other extension's frame is there before anything attached.
    await expect.poll(() => page.evaluate(() => document.documentElement.lastElementChild?.tagName)).toBe("DIV");
    const shot = await other.daemon.call("screenshot", { tab });
    expect(shot.error).toBeUndefined();
    const clicked = await engineAction(other, "click", { tab, ref: ref('button "Go"'), submits: false });
    expect(clicked.error).toBeUndefined();
    await expect(page.locator("#clicked")).toHaveText("Clicked");
    // Focusing the field makes the other extension put its menu in again.
    const typed = await engineAction(other, "type", { tab, ref: ref('textbox "Name"'), text: "Ada" });
    expect(typed.error).toBeUndefined();
    await expect(page.locator("#name")).toHaveValue("Ada");
    const read = await other.daemon.call("read", { tab });
    expect(read.error).toBeUndefined();
    expect(read.result.text).toContain("Go");
  });
});

test("a list hidden by visibility until typing shows it is the field's own", async () => {
  const { tab, page, ref } = await fixture("/loose-lists");
  const town = await setup.daemon.call("select", { tab, ref: ref('combobox "Town"'), values: ["Rome"] });
  expect(town.error, JSON.stringify(town)).toBeUndefined();
  await expect(page.locator("#town")).toHaveValue("Rome");
});

test("a list a choice opened stays its own for the later values", async () => {
  const { tab, page, ref } = await fixture("/loose-lists");
  const extras = await setup.daemon.call("select", { tab, ref: ref('button "Extras"'), values: ["Bag", "Seat"] });
  expect(extras.error, JSON.stringify(extras)).toBeUndefined();
  await expect(page.locator("#picked")).toHaveText("Bag, Seat");
});

// Uploading: handing files from the person's shared folders to a page's
// upload field, as if they chose them in the file picker, only while the
// person allowed actions on the computer. The daemon checks every file
// first and sends only where each really is, inside a shared folder; the
// extension never opens a file, and never reads one back from the page,
// only its name and size, to check the page holds what was approved.
//
// Three ways in, by what `ref` is:
// - a file field (`<input type=file>`, hidden or not, in a shadow root or a
//   same-process frame), or a label or button that goes with one: the files
//   are set on the field itself, with no click;
// - a button that makes its field only when pressed: it's clicked with the
//   browser's file chooser intercepted, and the files go to the field that
//   asked. A picker opened through the File System Access API
//   (`showOpenFilePicker`) can't be answered by an extension, so it's refused;
// - `drop: true`: the files are dropped on the element, as if dragged there.
//
// Chrome hands files to pages for an extension only while its "Allow access
// to file URLs" switch is on; without it, the refusal says how to turn it on.

import { about, allowedTab, only, readableText, pageUploads, still, type Method, type Params, type Policy } from "./actions.js";
import { accepts, fileOrdinal, UPLOAD_WORDS } from "./accept.js";
import { allowedChanges, described, dryRun, flag, point, pressAt, preview, settle, target, type Target } from "./changes.js";
import { cleanUp, isolatedContext, nextEvent, send } from "./cdp.js";
import { isSensitiveField, submitReason } from "./classify.js";
import { browserStopped, ToolError } from "./errors.js";
import { resolveTab } from "./group.js";
import { hostOfUrl, siteAllowed } from "./sites.js";
import type { UploadMark } from "./upload-marks.js";

const MAX_FILES = 10;
const MAX_BYTES = 200 * 1024 * 1024;
const CHOOSER_WAIT_MS = 4_000;
const SHOWS_MAX_LINES = 12;
const SHOWS_MAX_CHARS = 2_000;

export const FILE_ACCESS_STEPS =
  "To allow it: open chrome://extensions, find Chat with Work, press Details, and turn on “Allow access to file URLs”.";

interface UploadFile {
  path: string;
  name: string;
  size: number;
  mime_type: string;
}

// A file whose bytes the extension holds, when it connects without
// Chat with Work Desktop: one of the chat's files, fetched from Chat with
// Work and checked by size and SHA-256 before it gets here (direct/files.ts).
// No path on the computer: the bytes reach the page in its own world, as
// File objects, the way a page's own script would make them.
export interface BytesFile {
  name: string;
  size: number;
  mime_type: string;
  bytes?: Uint8Array;
}

// The hand-over's last check, run as the debugger's guard of the command
// that gives the page the files (cdp.ts): right before it goes, after every
// wait on the way. It throws to keep the files from the page.
type Ready = () => Promise<void>;

// How the files reach the page: by path, which only the browser's file
// access switch allows, or by bytes.
interface Hand {
  set(tabId: number, backendNodeId: number, ready: Ready): Promise<void>;
  drop(t: Target, location: { x: number; y: number }, ready: Ready): Promise<void>;
  needsFileAccess: boolean;
}

function byPath(files: UploadFile[]): Hand {
  return {
    set: (tabId, backendNodeId, ready) => setFiles(tabId, backendNodeId, files, ready),
    drop: async (t, location, ready) => {
      const data = { items: [], files: files.map((f) => f.path), dragOperationsMask: 1 };
      for (const type of ["dragEnter", "dragOver", "drop"]) {
        await send(t.tabId, "Input.dispatchDragEvent", { type, ...location, data }, { guard: ready }).catch((error) => {
          throw notAllowed(error) ? fileAccessOff() : error;
        });
      }
    },
    needsFileAccess: true,
  };
}

// Throws once the call that asked for the upload has ended (its deadline,
// or Stop), so no step that hasn't started yet starts. What's already made
// is still released. `handed`, when the call gave one, is told the moment
// the files' hand-over passes its last check and goes to the page.
type Check = (() => void) & { handed?: () => void };

const NO_CHECK: Check = () => {};

function checkOf(signal: AbortSignal | undefined, handed?: () => void): Check {
  const check: Check = () => {
    if (!signal?.aborted) return;
    throw signal.reason instanceof ToolError ? signal.reason : new ToolError("browser_stopped", "the upload was stopped; nothing more was handed to the page");
  };
  check.handed = handed;
  return check;
}

// Base64 in pieces small enough for one debugger message.
const CHUNK_BYTES = 3 * 1024 * 1024;

const BUILD_FILES = `function (holder, meta) {
  const transfer = new DataTransfer();
  meta.forEach((file, index) => {
    const parts = (holder[index] || []).map((chunk) => Uint8Array.from(atob(chunk), (c) => c.charCodeAt(0)));
    transfer.items.add(new File(parts, file.name, { type: file.type }));
  });
  return transfer;
}`;

const SET_FILES = `function (transfer) {
  this.files = transfer.files;
  this.dispatchEvent(new Event("input", { bubbles: true }));
  this.dispatchEvent(new Event("change", { bubbles: true }));
}`;

const DROP_FILES = `function (transfer, x, y) {
  for (const type of ["dragenter", "dragover", "drop"]) {
    this.dispatchEvent(new DragEvent(type, { dataTransfer: transfer, bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y }));
  }
}`;

function base64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

// The files as a DataTransfer in the extension's own world of the page,
// whose objects the page's scripts can't reach or change. Returns its id
// there and the world's.
async function transferOf(tabId: number, files: BytesFile[], check: Check): Promise<{ contextId: number; transfer: string }> {
  check();
  const contextId = await isolatedContext(tabId);
  check();
  const holder = await send<{ result: { objectId: string } }>(tabId, "Runtime.evaluate", { expression: "[]", contextId, returnByValue: false });
  const holderId = holder.result.objectId;
  // The page keeps a remote object alive until it's released, and the holder
  // keeps every chunk: released once the files are made, or the upload
  // failed, so uploads on one page don't pile up its memory.
  try {
    return await buildTransfer(tabId, contextId, holderId, files, check);
  } finally {
    await release(tabId, holderId);
  }
}

async function release(tabId: number, objectId: string): Promise<void> {
  await send(tabId, "Runtime.releaseObject", { objectId }).catch(() => {});
}

async function buildTransfer(tabId: number, contextId: number, holderId: string, files: BytesFile[], check: Check): Promise<{ contextId: number; transfer: string }> {
  for (const [index, file] of files.entries()) {
    const bytes = file.bytes;
    if (!bytes || bytes.length !== file.size) throw new ToolError("conflict", "a file isn't the one approved; nothing was uploaded");
    for (let at = 0; at < bytes.length; at += CHUNK_BYTES) {
      check();
      await send(tabId, "Runtime.callFunctionOn", {
        objectId: holderId,
        functionDeclaration: "function (index, chunk) { (this[index] = this[index] || []).push(chunk); }",
        arguments: [{ value: index }, { value: base64(bytes.subarray(at, at + CHUNK_BYTES)) }],
      });
    }
  }
  check();
  const built = await send<{ result: { objectId: string }; exceptionDetails?: unknown }>(tabId, "Runtime.callFunctionOn", {
    objectId: holderId,
    functionDeclaration: BUILD_FILES,
    arguments: [{ objectId: holderId }, { value: files.map((file) => ({ name: file.name, type: file.mime_type })) }],
  });
  if (built.exceptionDetails) throw new ToolError("page_error", "the browser couldn't make the files for the page; nothing was uploaded");
  return { contextId, transfer: built.result.objectId };
}

async function onNodeWith(tabId: number, backendNodeId: number, contextId: number, fn: string, args: unknown[], check: Check, ready: Ready): Promise<void> {
  check();
  const { object } = await send<{ object: { objectId: string } }>(tabId, "DOM.resolveNode", { backendNodeId, executionContextId: contextId });
  try {
    // The last moment the hand-over can still not happen: checked before
    // the command, and by its guard once nothing is left to wait for.
    check();
    const result = await send<{ exceptionDetails?: unknown }>(tabId, "Runtime.callFunctionOn", { objectId: object.objectId, functionDeclaration: fn, arguments: args }, { guard: ready });
    if (result.exceptionDetails) throw new ToolError("page_error", "the page refused the files; nothing was uploaded");
  } finally {
    await release(tabId, object.objectId);
  }
}

// Hand the files over as a DataTransfer, released once the page has them
// (the field or the drop keeps its own reference to the files), or the
// hand-over failed.
async function withTransfer(tabId: number, files: BytesFile[], check: Check, use: (contextId: number, transfer: string) => Promise<void>): Promise<void> {
  const { contextId, transfer } = await transferOf(tabId, files, check);
  try {
    await use(contextId, transfer);
  } finally {
    await release(tabId, transfer);
  }
}

function byBytes(files: BytesFile[], check: Check): Hand {
  return {
    set: (tabId, backendNodeId, ready) => withTransfer(tabId, files, check, (contextId, transfer) =>
      onNodeWith(tabId, backendNodeId, contextId, SET_FILES, [{ objectId: transfer }], check, ready)),
    drop: (t, location, ready) => withTransfer(t.tabId, files, check, (contextId, transfer) =>
      onNodeWith(t.tabId, t.backendNodeId, contextId, DROP_FILES, [{ objectId: transfer }, { value: location.x }, { value: location.y }], check, ready)),
    needsFileAccess: false,
  };
}

const MAX_BYTES_FILE = 50 * 1024 * 1024;

function checkBytesFiles(value: unknown, dry: boolean): BytesFile[] {
  if (!Array.isArray(value) || value.length === 0 || value.length > MAX_FILES) {
    throw new ToolError("invalid_argument", `files must list 1 to ${MAX_FILES} files`);
  }
  return value.map((file) => {
    const ok =
      file && typeof file === "object" &&
      typeof file.name === "string" && file.name.length > 0 && file.name.length <= 255 && !/[\/\\]/.test(file.name) &&
      Number.isSafeInteger(file.size) && file.size > 0 && file.size <= MAX_BYTES_FILE &&
      typeof file.mime_type === "string" && file.mime_type.length <= 200 &&
      (dry || file.bytes instanceof Uint8Array);
    if (!ok) throw new ToolError("invalid_argument", "each file needs the name, size and type Chat with Work checked");
    return { name: file.name, size: file.size, mime_type: file.mime_type, bytes: dry ? undefined : file.bytes };
  });
}

export async function fileAccess(): Promise<boolean> {
  try {
    return await chrome.extension.isAllowedFileSchemeAccess();
  } catch {
    return false;
  }
}

function fileAccessOff(): ToolError {
  return new ToolError(
    "file_access_off",
    `The browser doesn't let the Chat with Work extension hand files to pages. ${FILE_ACCESS_STEPS} Nothing was uploaded.`,
  );
}

function checkFiles(value: unknown): UploadFile[] {
  if (!Array.isArray(value) || value.length === 0 || value.length > MAX_FILES) {
    throw new ToolError("invalid_argument", `files must list 1 to ${MAX_FILES} files`);
  }
  return value.map((file) => {
    const ok =
      file && typeof file === "object" &&
      typeof file.path === "string" && file.path.length > 0 && file.path.length <= 4096 &&
      // Only a full path, as the daemon resolved it.
      (file.path.startsWith("/") || /^[A-Za-z]:\\/.test(file.path) || /^\\\\[^\\]+\\[^\\]+\\/.test(file.path)) &&
      typeof file.name === "string" && file.name.length > 0 && file.name.length <= 255 &&
      Number.isSafeInteger(file.size) && file.size >= 0 && file.size <= MAX_BYTES &&
      typeof file.mime_type === "string" && file.mime_type.length <= 200;
    if (!ok) throw new ToolError("invalid_argument", "each file needs the path, name, size and type Chat with Work Desktop checked");
    return { path: file.path, name: file.name, size: file.size, mime_type: file.mime_type };
  });
}

// What the call's element is for uploading.
interface Field {
  kind: "field" | "button" | "drop";
  // The file field the files go to, when known before anything is pressed.
  input?: number;
  label: string;
  accept?: string;
  multiple?: boolean;
  disabled?: boolean;
}

async function fieldFor(t: Target, drop: boolean): Promise<Field> {
  const marks = await pageUploads(t.tabId);
  const mark: UploadMark | undefined = marks.get(t.backendNodeId);
  const type = (t.facts.attrs.type ?? "").toLowerCase();
  if (drop) return { kind: "drop", label: t.facts.name };
  if (t.facts.tag === "input" && type === "file") {
    if (mark?.kind !== "field") {
      throw new ToolError("site_not_allowed", "that field is in a frame from another site; nothing was uploaded");
    }
    return {
      kind: "field",
      input: t.backendNodeId,
      label: mark?.label || t.facts.name,
      accept: t.facts.attrs.accept || undefined,
      multiple: t.facts.attrs.multiple !== undefined,
      disabled: t.facts.attrs.disabled !== undefined,
    };
  }
  if (mark?.field !== undefined) {
    const { node } = await send<{ node: { attributes?: string[] } }>(t.tabId, "DOM.describeNode", { backendNodeId: mark.field });
    const attrs: Record<string, string> = {};
    const list = node.attributes ?? [];
    for (let i = 0; i + 1 < list.length; i += 2) attrs[list[i].toLowerCase()] = list[i + 1];
    return {
      kind: "field",
      input: mark.field,
      label: marks.get(mark.field)?.label || mark.label || t.facts.name,
      accept: attrs.accept || undefined,
      multiple: attrs.multiple !== undefined,
      disabled: attrs.disabled !== undefined,
    };
  }
  if (mark?.kind === "drop") {
    throw new ToolError("invalid_argument", "that element takes files dropped on it; call again with drop: true");
  }
  if (mark) return { kind: "button", label: mark.label || t.facts.name };
  throw new ToolError(
    "invalid_argument",
    "that element isn't an upload field or a button that goes with one; read the page for `[upload]`, or pass drop: true for a zone that says to drop files on it",
  );
}

function checkAgainst(field: Field, files: { name: string; size: number; mime_type: string }[]): void {
  if (field.disabled) throw new ToolError("invalid_argument", "that upload field is disabled");
  if (field.multiple === false && files.length > 1) {
    throw new ToolError("invalid_argument", "that field takes one file; upload them one at a time, or find a field that takes several");
  }
  files.forEach((file, index) => {
    if (!accepts(field.accept, file.name, file.mime_type)) {
      throw new ToolError(
        "invalid_argument",
        `${fileOrdinal(index, files.length, file.name)} isn't a kind of file that field takes (it accepts ${field.accept!.slice(0, 200)}); nothing was uploaded`,
      );
    }
  });
}

// The files a field holds, by name and size only, never their contents.
const FILES_OF = `function () {
  return this.files ? Array.from(this.files).map((f) => ({ name: f.name, size: f.size })) : null;
}`;

// Whether the field is disabled however it is: its own attribute, or a
// disabled fieldset around it.
const DISABLED = `function () { return this.disabled === true || this.matches(":disabled"); }`;

// Ask the node, in its own frame: an isolated world belongs to the main
// frame only.
async function onNode<T>(tabId: number, backendNodeId: number, fn: string): Promise<T | undefined> {
  const { object } = await send<{ object: { objectId: string } }>(tabId, "DOM.resolveNode", { backendNodeId });
  try {
    const result = await send<{ result: { value?: T } }>(tabId, "Runtime.callFunctionOn", {
      objectId: object.objectId, functionDeclaration: fn, returnByValue: true,
    });
    return result.result.value;
  } finally {
    await send(tabId, "Runtime.releaseObject", { objectId: object.objectId }).catch(() => {});
  }
}

// The address of the document an element is in, a frame's own included.
const DOCUMENT_URL = `function () { return String(this.ownerDocument?.URL ?? ""); }`;

// The hand-over's last check (Ready) for the element `backendNodeId`: the
// call still runs, actions are still allowed, and the tab and the document
// the files go to are on sites the person allows, by the rules as they are
// then (direct/files.ts hands a policy that reads the menu's as it is).
function readyFor(tabId: number, backendNodeId: number, policy: Policy, check: Check): Ready {
  return async () => {
    check();
    const tab = await resolveTab(tabId);
    const url = await onNode<string>(tabId, backendNodeId, DOCUMENT_URL).catch(() => undefined);
    // Nothing awaited from here to the command.
    check();
    if (policy.stopped) throw browserStopped();
    allowedChanges(policy);
    allowedTab(tab, policy);
    // A frame of about:blank or srcdoc is the page's own, as its tab says.
    const own = url !== undefined && /^about:/i.test(url);
    if (url === undefined || (!own && !siteAllowed(url, policy.sites, policy.all_sites, policy.blocked_sites))) {
      throw new ToolError("site_not_allowed", `${(url && hostOfUrl(url)) || "the page the files would go to"} isn't on the sites the person allowed for Chat with Work any more; nothing was uploaded`);
    }
    // Every check passed and the command goes next: from here the page may
    // have the files, whatever happens to the call.
    check.handed?.();
  };
}

async function filesOf(tabId: number, backendNodeId: number): Promise<{ name: string; size: number }[] | null> {
  return (await onNode<{ name: string; size: number }[] | null>(tabId, backendNodeId, FILES_OF)) ?? null;
}

function notAllowed(error: unknown): boolean {
  return error instanceof ToolError && /Not allowed/.test(error.message);
}

async function setFiles(tabId: number, backendNodeId: number, files: UploadFile[], ready: Ready): Promise<void> {
  await send(tabId, "DOM.setFileInputFiles", { backendNodeId, files: files.map((f) => f.path) }, { guard: ready }).catch((error) => {
    throw notAllowed(error) ? fileAccessOff() : error;
  });
}

// The picker button's press's last check, right before it goes (pressAt's
// `ready`): the call still runs, Stop wasn't pressed, and actions are still
// allowed, by the rules as they are then.
export function pressReady(policy: Policy, check: Check): () => void {
  return () => {
    check();
    if (policy.stopped) throw browserStopped();
    allowedChanges(policy);
  };
}

// Press the page's own button with the file chooser intercepted, and give
// the field that asked the files. The chooser is intercepted only for this
// one press, so the person's own pickers in the tab are left alone.
async function throughChooser(t: Target, policy: Policy, files: { name: string; size: number; mime_type: string }[], hand: Hand, check: Check): Promise<number> {
  const { surface, ...location } = await point(t, policy);
  check();
  await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: true });
  const opened = nextEvent<{ backendNodeId?: number; mode?: string }>(t.tabId, "Page.fileChooserOpened", CHOOSER_WAIT_MS);
  try {
    // The click tool's guarded press: nothing that appears on hover, or
    // moves under the point, gets pressed instead; and nothing is pressed
    // once the call ended, Stop was pressed or actions were turned off,
    // checked right before the press goes.
    check();
    await pressAt(t, policy, surface, location, 1, undefined, pressReady(policy, check));
    const event = await opened.event;
    if (!event) {
      throw new ToolError("page_error", "the button was pressed, but no file picker opened; nothing was uploaded. Read the page again");
    }
    if (event.backendNodeId === undefined) {
      throw new ToolError(
        "unsupported",
        "this site's picker is the browser's own file system picker, which an extension can't answer; nothing was uploaded. The person can choose the file themselves",
      );
    }
    if (event.mode === "selectSingle" && files.length > 1) {
      throw new ToolError("invalid_argument", "that field takes one file; nothing was uploaded");
    }
    const { node } = await send<{ node: { attributes?: string[] } }>(t.tabId, "DOM.describeNode", { backendNodeId: event.backendNodeId });
    const list = node.attributes ?? [];
    const attrs: Record<string, string> = {};
    for (let i = 0; i + 1 < list.length; i += 2) attrs[list[i].toLowerCase()] = list[i + 1];
    checkAgainst({ kind: "field", label: "", accept: attrs.accept || undefined, multiple: event.mode !== "selectSingle" }, files);
    allowedChanges(policy);
    check();
    await still(t.tabId, policy);
    await hand.set(t.tabId, event.backendNodeId, readyFor(t.tabId, event.backendNodeId, policy, check));
    return event.backendNodeId;
  } finally {
    opened.cancel();
    await cleanUp(t.tabId, async (options) => {
      await send(t.tabId, "Page.setInterceptFileChooserDialog", { enabled: false }, { ...options, existingOnly: true }).catch(() => {});
    }, { existingOnly: true });
  }
}

// Drop the files on the element, as if dragged there from the computer.
async function dropOn(t: Target, policy: Policy, hand: Hand, check: Check): Promise<void> {
  const { surface, ...location } = await point(t, policy);
  void surface;
  allowedChanges(policy);
  check();
  await still(t.tabId, policy);
  await hand.drop(t, location, readyFor(t.tabId, t.backendNodeId, policy, check));
}

// What the page shows about the upload now: lines that name one of the
// files, and alerts, as browser_read would show them.
async function shows(tabId: number, files: { name: string }[]): Promise<string[]> {
  const text = await readableText(tabId).catch(() => "");
  const names = files.map((f) => f.name.toLowerCase());
  const lines = text
    .split("\n")
    .filter((line) => names.some((name) => line.toLowerCase().includes(name)) || /- (alert|status)\b/.test(line) || /\[invalid/.test(line))
    .map((line) => line.trim())
    .slice(0, SHOWS_MAX_LINES);
  let total = 0;
  return lines.filter((line) => (total += line.length) <= SHOWS_MAX_CHARS);
}

const upload: Method = async (params: Params, policy: Policy) => {
  only(params, ["tab", "ref", "files", "drop", "dry_run"]);
  allowedChanges(policy);
  const files = checkFiles(params.files);
  return handOver(params, policy, files, byPath(files));
};

// The same upload with bytes the extension holds (BytesFile), for the
// direct connection only: never a method the daemon can call. `signal` is
// the call's own (direct/tools.ts's CallDeadline): once it's aborted, no
// further step starts, and the page is never handed the files.
const uploadBytes: Method = async (params: Params, policy: Policy) => {
  only(params, ["tab", "ref", "files", "drop", "dry_run", "signal", "handed"]);
  allowedChanges(policy);
  if (params.signal !== undefined && !(params.signal instanceof AbortSignal)) throw new ToolError("invalid_argument", "signal must be an AbortSignal");
  if (params.handed !== undefined && typeof params.handed !== "function") throw new ToolError("invalid_argument", "handed must be a function");
  const check = checkOf(params.signal as AbortSignal | undefined, params.handed as (() => void) | undefined);
  const files = checkBytesFiles(params.files, dryRun(params));
  return handOver(params, policy, files, byBytes(files, check), check);
};

async function handOver(params: Params, policy: Policy, files: { name: string; size: number; mime_type: string }[], hand: Hand, check: Check = NO_CHECK): Promise<unknown> {
  const drop = flag(params, "drop", false);
  const dry = dryRun(params);
  check();
  const t = await target(params, policy);
  if (isSensitiveField(t.facts)) {
    throw new ToolError(
      "sensitive_field",
      "Chat with Work never fills in password, payment or one-time code fields; the person fills those in themselves",
    );
  }
  const field = await fieldFor(t, drop);
  if (field.input !== undefined && (await onNode<boolean>(t.tabId, field.input, DISABLED).catch(() => true))) {
    field.disabled = true;
  }
  checkAgainst(field, files);
  check();
  // A button that may send something isn't pressed to pick a file.
  // Named for uploading is what it's for; any other reason still refuses.
  if (field.kind === "button") {
    const unnamed = (text?: string) => text?.replace(new RegExp(UPLOAD_WORDS.source, "gi"), " ");
    const reason = submitReason({
      ...t.facts,
      name: unnamed(t.facts.name) ?? "",
      text: unnamed(t.facts.text),
      attrs: { ...t.facts.attrs, ...(t.facts.attrs.value ? { value: unnamed(t.facts.attrs.value)! } : {}),
        ...(t.facts.attrs["aria-label"] ? { "aria-label": unnamed(t.facts.attrs["aria-label"])! } : {}),
        ...(t.facts.attrs.title ? { title: unnamed(t.facts.attrs.title)! } : {}) },
    });
    if (reason) {
      throw new ToolError("would_submit", `that button may send something (${reason}); point the upload at its file field instead`);
    }
  }
  if (hand.needsFileAccess && !(await fileAccess())) throw fileAccessOff();
  const what = {
    target: described(t.facts),
    field: {
      how: field.kind === "drop" ? "drop" : field.kind === "button" ? "picker" : "field",
      label: field.label.slice(0, 200),
      ...(field.accept ? { accept: field.accept.slice(0, 200) } : {}),
      ...(field.multiple !== undefined ? { multiple: field.multiple } : {}),
    },
  };
  if (dry) {
    const shot = await preview(t);
    const now = await still(t.tabId, policy);
    allowedChanges(policy);
    return { dry_run: true, ...about(now), ...what, ...shot };
  }
  allowedChanges(policy);
  check();
  await still(t.tabId, policy);
  const started = Date.now();
  let input: number | undefined;
  if (field.kind === "field") {
    input = field.input!;
    await hand.set(t.tabId, input, readyFor(t.tabId, input, policy, check));
  } else if (field.kind === "button") {
    input = await throughChooser(t, policy, files, hand, check);
  } else {
    await dropOn(t, policy, hand, check);
  }
  // The page holds what was approved, by name and size.
  let chosen: { name: string; size: number }[] = [];
  if (input !== undefined) {
    chosen = (await filesOf(t.tabId, input).catch(() => null)) ?? [];
    const same = chosen.length === files.length && chosen.every((c, i) => c.name === files[i].name && c.size === files[i].size);
    // A page may take the files at once and clear its field; one that holds
    // others got something else.
    if (chosen.length > 0 && !same) {
      throw new ToolError("page_error", "the page holds other files than the ones approved; read the page to see what it shows");
    }
  }
  const settled = await settle(t.tabId, policy, started) as { allowed?: boolean; closed?: boolean };
  const left = settled.allowed === false || settled.closed === true;
  return { dry_run: false, ...what, ...settled, chosen, ...(left ? {} : { shows: await shows(t.tabId, files) }) };
}

export const uploadMethods: Record<string, Method> = { upload };
export const directUploadMethods: Record<string, Method> = { upload_bytes: uploadBytes };

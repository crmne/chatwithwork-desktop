// Uploads and downloads when the extension connects without Chat with Work
// Desktop: there's no shared folder, so they go through the chat's files.
//
// - `browser_upload` hands files from the chat's files to a page. Chat with
//   Work checks each file (in the chat, past its malware scan) and tells the
//   dry run their names, sizes and types (`chat_files`, which no model sees);
//   the approved call adds a short grant per file, which this fetches from
//   Chat with Work as the device, with its DPoP-bound token, keeping the
//   bytes only if they're the size and SHA-256 the card showed. They reach
//   the page in the extension's own world of it (uploads.ts). Destructive,
//   always asks, never automatic.
// - `browser_download` saves a file from an allowed site into the chat's
//   files, by the name the model gives: fetched with the person's sign-in
//   there (changes.ts's `fetch`: no redirect, at most 10 MB), then sent to
//   Chat with Work with its SHA-256 under the grant the approved call names
//   (`transfer`). A write.

import { ToolError } from "../errors.js";
import { hostOfUrl, siteAllowed } from "../sites.js";
import type { DirectConnection } from "./connection.js";
import type { Definition } from "./definitions.js";
import { autoApproves, policyOf, type Policy } from "./settings.js";
import { finish, type Answer, type CallDeadline, type Caller, type ChatFiles, type Environment, type Params } from "./tools.js";

const TAB = "A tab's id from `browser_tabs`. Default: the group's tab used last.";
const DRY_RUN = "Check the action and describe it, with a screenshot, without doing it.";
const MAX_FILE_BYTES = 50 * 1024 * 1024;
const SAVED_UNKNOWN = "Whether the file was saved isn't known: check the chat's files for it before trying again";

export const FILE_DEFINITIONS: Definition[] = [
  {
    name: "browser_download",
    title: "Save a file from the browser",
    description: "Fetch a file from an allowed site, with the person's sign-in there, by `url` or by the `ref` of a link, and save it in this chat's files as `name` (a new file there, never over one). Up to 10 MB.",
    input: {
      type: "object",
      properties: {
        tab: { type: "integer", description: TAB },
        ref: { type: "string", description: "The element's ref from `browser_read`, like `e123`." },
        url: { type: "string", description: "The file's full address." },
        name: { type: "string", description: "The new file's name in this chat's files, like report.pdf." },
        dry_run: { type: "boolean", description: DRY_RUN },
        transfer: { type: "string", description: "Filled in by Chat with Work." },
      },
      required: ["name"],
      additionalProperties: false,
    },
    kind: "write",
  },
  {
    name: "browser_upload",
    title: "Upload a file in the browser",
    description: "Hand files from this chat's files to a page's upload field, in a tab in the \"Chat with Work\" group, as if the person chose them in the file picker: `ref` is a file field, or a button or label `browser_read` marks `[upload]`; `drop: true` drops them on `ref` instead, for a zone that says to drag files there. `files` are paths in this chat's files (up to 10, each up to 50 MB). The person approves every upload, seeing each file and the site; it is never allowed for the rest of a chat. Answers what the page shows afterwards (the file's name, or an error the page gives), never the file's contents. Sites whose picker opens only through the browser's own file system access (`showOpenFilePicker`) are refused (`unsupported`).",
    input: {
      type: "object",
      properties: {
        tab: { type: "integer", description: TAB },
        ref: { type: "string", description: "The upload field's, or its button's, ref from `browser_read`, like `e123`." },
        files: { type: "array", items: { type: "string" }, minItems: 1, maxItems: 10, description: "Each file's path in this chat's files." },
        drop: { type: "boolean", default: false, description: "Drop the files on `ref`, as if dragged there from the computer. Default false." },
        dry_run: { type: "boolean", description: DRY_RUN },
        chat_files: { type: "array", description: "Filled in by Chat with Work." },
      },
      required: ["ref", "files"],
      additionalProperties: false,
    },
    kind: "destructive",
  },
];

interface ChatFile {
  name: string;
  size: number;
  mime_type: string;
  sha256: string;
  transfer?: string;
}

// What a request as the device needs from the connection. `beforeSend`
// runs right before the request is dispatched, after its token and proof
// are ready, with nothing awaited in between: it throws to keep it from
// going at all.
export interface Device {
  asDevice(method: string, path: string, init?: RequestInit, beforeSend?: () => void): Promise<Response>;
}

export function chatFiles(device: Device | DirectConnection): ChatFiles {
  return {
    definitions: FILE_DEFINITIONS,
    call: (name, args, environment, caller, deadline) => name === "browser_upload" ? upload(device, args, environment, caller, deadline) : download(device, args, environment, caller, deadline),
  };
}

function needsApproval(message: string): ToolError {
  return new ToolError("needs_approval", message);
}

function checkStopped(environment: Environment): void {
  if (environment.stopped() || !environment.settings().enabled) throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser");
}

function checkSite(url: unknown, environment: Environment): string {
  const settings = environment.settings();
  checkStopped(environment);
  if (typeof url !== "string" || !siteAllowed(url, settings.sites, settings.all_sites, settings.blocked_sites)) {
    throw new ToolError("site_not_allowed", `${typeof url === "string" ? hostOfUrl(url) || "that page" : "that page"} isn't on the sites the person allowed for Chat with Work in this browser`);
  }
  return url;
}

function chatFilesOf(value: unknown, dry: boolean): ChatFile[] {
  if (!Array.isArray(value) || value.length === 0 || value.length > 10) {
    throw new ToolError("invalid_argument", "Chat with Work didn't say which of the chat's files these are; ask again");
  }
  return value.map((file) => {
    const ok = file && typeof file === "object" && typeof file.name === "string" && Number.isSafeInteger(file.size) && file.size > 0 &&
      file.size <= MAX_FILE_BYTES && typeof file.mime_type === "string" && typeof file.sha256 === "string" && /^[0-9a-f]{64}$/.test(file.sha256) &&
      (dry || (typeof file.transfer === "string" && file.transfer.length > 0 && file.transfer.length <= 4096));
    if (!ok) throw new ToolError("invalid_argument", "a file's details from Chat with Work aren't complete; ask again");
    return { name: file.name, size: file.size, mime_type: file.mime_type, sha256: file.sha256, transfer: file.transfer };
  });
}

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as BufferSource));
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

// A request as the device inside the call: dropped when the call ends
// (its deadline, or Stop), and never started once it has. `ready` checks the
// rules as they are right before it goes (Stop, the site), since the call's
// own watch of Stop looks only every so often. `failure` is what a request
// that never went says; one that changes something says `unknown` once it
// went, since Chat with Work may have done it before its answer was lost,
// and so does the call ending after that.
async function asDevice(device: Device, deadline: CallDeadline, failure: string, ready: () => void, method: string, path: string, init: RequestInit = {}, unknown?: string): Promise<Response> {
  const allowed = () => {
    deadline.check();
    ready();
  };
  allowed();
  let went = false;
  const go = () => {
    allowed();
    went = true;
    if (unknown) deadline.outcomeUnknown(unknown);
  };
  return device.asDevice(method, path, { ...init, signal: deadline.signal }, go).catch((error) => {
    deadline.check();
    if (went && unknown) throw new ToolError("unavailable", `the connection to Chat with Work ended before it answered. ${unknown}`);
    if (error instanceof ToolError) throw error;
    throw new ToolError("unavailable", failure);
  });
}

// The rules as they are each time the upload looks at them, not as they
// were when it started: the person can take a site off the list, or stop,
// while the files are fetched and made.
function livePolicy(environment: Environment): Policy {
  const now = () => policyOf(environment.settings(), environment.stopped());
  return {
    get sites() { return now().sites; },
    get all_sites() { return now().all_sites; },
    get blocked_sites() { return now().blocked_sites; },
    get stopped() { return now().stopped; },
    get changes() { return now().changes; },
  };
}

// The bytes of one of the chat's files, as the grant names it, only if
// they're exactly the size and SHA-256 the card showed.
async function fetchChatFile(device: Device, file: ChatFile, deadline: CallDeadline, environment: Environment): Promise<Uint8Array> {
  const failure = "couldn't fetch the file from Chat with Work; nothing was uploaded";
  const response = await asDevice(device, deadline, failure, () => checkStopped(environment), "GET", `/desktop/chat_file_transfers/${encodeURIComponent(file.transfer!)}`);
  if (!response.ok) throw new ToolError("conflict", `Chat with Work no longer hands out ${file.name} for this upload; ask again`);
  const declared = Number(response.headers.get("content-length") ?? "0");
  if (declared > file.size) throw new ToolError("conflict", `${file.name} isn't the file approved; nothing was uploaded`);
  const bytes = new Uint8Array(await response.arrayBuffer().catch(() => {
    deadline.check();
    throw new ToolError("unavailable", failure);
  }));
  if (bytes.length !== file.size || (await sha256Hex(bytes)) !== file.sha256) {
    throw new ToolError("conflict", `${file.name} isn't the file approved; nothing was uploaded`);
  }
  return bytes;
}

async function upload(device: Device, args: Params, environment: Environment, caller: Caller, deadline: CallDeadline): Promise<Answer> {
  const dry = args.dry_run === true;
  // An upload sends the person's files to a website: it waits for their
  // approval of that very upload, whatever the automatic-actions choice.
  if (caller.automatic && !dry) throw needsApproval("Uploads always need the person's approval of each upload.");
  const files = chatFilesOf(args.chat_files, dry);
  const params: Params = { files: files.map(({ name, size, mime_type }) => ({ name, size, mime_type })) };
  for (const key of ["tab", "ref", "drop", "dry_run"]) if (key in args) params[key] = args[key];
  if (!dry) {
    environment.limiter.checkChange();
    const bytes: Uint8Array[] = [];
    for (const file of files) bytes.push(await fetchChatFile(device, file, deadline, environment));
    params.files = files.map(({ name, size, mime_type }, index) => ({ name, size, mime_type, bytes: bytes[index] }));
  }
  // Past the deadline, or after Stop, the page is never handed the files:
  // the upload looks at the call's signal before each step, and last right
  // before the page gets them.
  deadline.check();
  params.signal = deadline.signal;
  // Once the files went to the page, the call ending can't say nothing was
  // done: the page may hold them.
  if (!dry) params.handed = () => deadline.outcomeUnknown("The page may already have the files: read it to see what it holds before trying again.");
  const value = await environment.method("upload_bytes", params, livePolicy(environment)) as Record<string, unknown>;
  // The page took the files and then closed its tab or went to a site that
  // isn't allowed: the upload happened, and the answer says so with only
  // what the extension already gave (no address, nothing of the new page).
  if (!dry && value && (value.closed === true || value.allowed === false)) {
    checkStopped(environment);
    delete value.chosen;
    delete value.url;
    value.files = files.map(({ name, size, mime_type }) => ({ name, size, mime_type }));
    return finish("browser_upload", value);
  }
  const url = checkSite(value?.url, environment);
  const chosen = Array.isArray(value.chosen) ? value.chosen as { name: string; size: number }[] : [];
  if (!dry && chosen.length > 0 && (chosen.length !== files.length || chosen.some((entry, index) => entry.name !== files[index].name || entry.size !== files[index].size))) {
    throw new ToolError("page_error", "the page holds other files than the ones approved; check what it shows");
  }
  delete value.chosen;
  value.files = files.map(({ name, size, mime_type }) => ({ name, size, mime_type }));
  return finish("browser_upload", value, url);
}

async function download(device: Device, args: Params, environment: Environment, caller: Caller, deadline: CallDeadline): Promise<Answer> {
  const dry = args.dry_run === true;
  if (typeof args.name !== "string" || !args.name.trim()) throw new ToolError("invalid_argument", "name is required: the new file's name in this chat's files");
  const fetchParams: Params = {};
  for (const key of ["tab", "ref", "url"]) if (key in args) fetchParams[key] = args[key];
  const automatic = caller.automatic && !dry;
  const checkAutomatic = () => {
    if (!autoApproves(environment.settings(), environment.stopped()) || caller.bot) {
      throw needsApproval("Browser actions require the person's approval in this browser. The automatic-actions choice does not apply to bots.");
    }
  };
  const policy = () => policyOf(environment.settings(), environment.stopped());
  if (dry || automatic) {
    if (automatic) checkAutomatic();
    deadline.check();
    const checked = await environment.method("fetch", { ...fetchParams, dry_run: true }, policy()) as Record<string, unknown>;
    const url = checkSite(checked?.url, environment);
    if (dry) return finish("browser_download", { dry_run: true, url, name: checked.name ?? null, path: args.name }, url);
    checkAutomatic();
  }
  if (typeof args.transfer !== "string" || !args.transfer) {
    throw new ToolError("invalid_argument", "Chat with Work didn't hand over where this file goes; ask again");
  }
  environment.limiter.checkChange();
  deadline.check();
  const fetched = await environment.method("fetch", fetchParams, policy()) as Record<string, unknown>;
  checkSite(fetched?.url, environment);
  const binary = atob(typeof fetched.data === "string" ? fetched.data : "");
  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  const sha256 = await sha256Hex(bytes);
  // The person may have pressed Stop, or taken the site off the list, while
  // the file was fetched and hashed, or while the request got its token and
  // proof: it's sent only under the rules as they are right before it goes.
  // So may they have turned Allow actions off, which no approval outlives,
  // or Ask before actions back on: an automatic call goes only while it's
  // still off. One already accepted by Chat with Work can't be taken back.
  const url = checkSite(fetched.url, environment);
  const ready = () => {
    checkSite(fetched.url, environment);
    if (!environment.settings().changes) {
      throw new ToolError("not_writable", "the person allowed Chat with Work only to read in this browser; they can allow actions in the extension's menu");
    }
    if (automatic) checkAutomatic();
  };
  const response = await asDevice(device, deadline, "couldn't send the file to Chat with Work; nothing was saved", ready, "POST", `/desktop/chat_file_uploads/${encodeURIComponent(args.transfer)}`, {
    body: bytes as BodyInit,
    headers: { "Content-Type": "application/octet-stream", "X-Content-SHA256": sha256 },
  }, SAVED_UNKNOWN);
  // A body that broke off after the headers, or isn't JSON, is no receipt:
  // the file may be saved, under a path only Chat with Work knows.
  const answer = await response.json().then((value: unknown) => value && typeof value === "object" ? value as Record<string, unknown> : null, () => null);
  // Stopped, or the site taken off the list, while Chat with Work kept it:
  // nothing more goes out, and the refusal doesn't claim the file wasn't
  // saved.
  if (environment.stopped() || !environment.settings().enabled) {
    throw new ToolError("browser_stopped", "the person stopped Chat with Work from using the browser; the file may already be in the chat's files", true);
  }
  const settings = environment.settings();
  if (!siteAllowed(url, settings.sites, settings.all_sites, settings.blocked_sites)) {
    throw new ToolError("site_not_allowed", `${hostOfUrl(url) || "that page"} isn't on the sites the person allowed for Chat with Work in this browser any more; the file may already be in the chat's files`, true);
  }
  if (!response.ok) {
    const refusal = answer ?? {};
    const code = refusal.error === "exists" ? "conflict" : refusal.error === "too_large" ? "too_large" : "unavailable";
    throw new ToolError(code, typeof refusal.error_description === "string" ? refusal.error_description.slice(0, 300) : "Chat with Work didn't keep the file");
  }
  // Kept, by its headers, but the receipt that says where was lost: the path
  // asked for isn't necessarily the one Chat with Work chose, so none is made up.
  // Nor is a size no file has (an empty one's is 0).
  if (!answer || typeof answer.path !== "string" || !answer.path || !Number.isSafeInteger(answer.size) || (answer.size as number) < 0) {
    throw new ToolError("unavailable", `Chat with Work's answer was cut off. ${SAVED_UNKNOWN}`);
  }
  return finish("browser_download", {
    dry_run: false, url, path: answer.path, size: answer.size,
    mime_type: typeof fetched.mime_type === "string" ? fetched.mime_type : null,
  }, url);
}

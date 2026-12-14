// The extension's own connection to Chat with Work, used only when Chat
// with Work Desktop isn't installed (background.ts decides): signing in with
// the device flow, keeping a live access token, the socket, its MCP server,
// and reconnecting with jittered backoff, as the daemon's tunnel does
// (src/tunnel/mod.rs).

import { Cable, socketUrl, type Ended } from "./cable.js";
import { browserName, OAuthError, ServerClient, type Pairing, type Tokens } from "./client.js";
import { proof, supported } from "./dpop.js";
import { forgetKey, newKey, storedKey } from "./keystore.js";
import { handle } from "./mcp.js";
import type { Environment } from "./tools.js";

import { DEFAULT_SERVER, HOSTED_ALLOWED, HOSTED_HOSTS } from "./build-info.js";

export { DEFAULT_SERVER };
const ACCOUNT_KEY = "directAccount";
const SERVER_KEY = "directServer";
const PAIRING_KEY = "directPairing";
// When the server may be asked again after it said it's temporarily
// unavailable (the organization turned browsers off), kept so a worker that
// restarts meanwhile waits out the rest.
const RETRY_KEY = "directRetry";
// Set before a sign-out removes the account and key, and cleared once both
// are gone: a worker that restarts after a removal that failed finds it and
// finishes signing out, rather than connecting the account the person left.
const LEAVING_KEY = "directLeaving";
const UNAVAILABLE_WAIT_MS = 5 * 60_000;
const BACKOFF_BASE_MS = 1_000;
const BACKOFF_MAX_MS = 60_000;
const STABLE_AFTER_MS = 60_000;
// Refresh an access token this long before it expires.
const REFRESH_EARLY_MS = 60_000;

export type Status = "signed_out" | "pairing" | "connecting" | "connected" | "offline" | "unavailable" | "unsupported";

interface Account {
  server: string;
  device_id: string;
  refresh_token: string;
  organization?: string;
}

interface StoredRetry {
  until: number;
  message: string;
}

interface StoredPairing {
  server: string;
  device_code: string;
  user_code: string;
  url: string;
  interval: number;
  expires_at: number;
  // The public key the pairing was started with: only that key can redeem it.
  public_key: string;
}

export interface DirectState {
  status: Status;
  message: string;
  server: string;
  serverLocked: boolean;
  organization?: string;
  userCode?: string;
}

// The server address: an administrator's (chrome.storage.managed) wins and
// can't be changed in the menu; else the person's; else chatwithwork.com.
export async function serverAddress(): Promise<{ server: string; locked: boolean }> {
  try {
    const managed = await chrome.storage.managed.get("server");
    if (typeof managed.server === "string" && validServer(managed.server)) return { server: validServer(managed.server)!, locked: true };
  } catch {
    // No managed storage in this browser.
  }
  const stored = (await chrome.storage.local.get(SERVER_KEY))[SERVER_KEY];
  return { server: typeof stored === "string" && validServer(stored) ? validServer(stored)! : validServer(DEFAULT_SERVER) ?? "http://localhost:3000", locked: false };
}

// An https origin, or http for localhost while developing; null otherwise.
export function validServer(text: string): string | null {
  try {
    const url = new URL(text.trim());
    // A name may end in the DNS root's dot ("chatwithwork.com."), which is the
    // same host: the checks compare it without.
    const name = url.hostname.replace(/\.+$/, "");
    const local = name === "localhost" || name.endsWith(".localhost") || name === "127.0.0.1";
    if (url.username || url.password || url.search || url.hash || (url.pathname !== "/" && url.pathname !== "")) return null;
    // A development or test build never talks to the hosted service (build-info.ts).
    if (!HOSTED_ALLOWED && HOSTED_HOSTS.some((host) => name === host || name.endsWith(`.${host}`))) return null;
    if (url.protocol === "https:" || (url.protocol === "http:" && local)) return url.origin;
    return null;
  } catch {
    return null;
  }
}

// Work that a teardown made stale: Stop, Desktop taking over, signing out,
// a cancelled or newer pairing. It stores nothing and opens nothing; when the
// teardown came while its account was being written, `written` is that
// account, for a cancelled pairing to take back.
class Superseded extends Error {
  constructor(readonly written?: Account) {
    super("superseded");
  }
}

export class DirectConnection {
  private state: DirectState = { status: "signed_out", message: "", server: DEFAULT_SERVER, serverLocked: false };
  private cable: Cable | null = null;
  private accessToken: { value: string; expires: number } | null = null;
  private attempt = 0;
  private connectedAt = 0;
  private retry: ReturnType<typeof setTimeout> | undefined;
  private polling: ReturnType<typeof setTimeout> | undefined;
  // When the retry set by `later` is due: the alarm's wake leaves it be.
  private retryAt = 0;
  private active = false;
  // Moves on at every teardown and every new pairing. Work that waited
  // (a refresh, a redemption, a socket being opened) checks it after each
  // wait and drops what it had once it changed.
  private generation = 0;
  // The connection being opened, so a second call joins it rather than
  // opening another socket.
  private connecting: { generation: number; done: Promise<void> } | null = null;
  // The refresh on its way, which every caller under its generation joins.
  private refreshing: { generation: number; done: Promise<string> } | null = null;
  // The account's writes and removals, one after another (`store`), so a
  // removal never lands before a write it should undo.
  private storing: Promise<unknown> = Promise.resolve();
  // Signing out is removing the account and key: meanwhile there's none,
  // and after a removal that failed too, until one succeeds.
  private leaving = false;
  // Whether the connection was on when signing out began, to be on again
  // once it's done; Desktop taking over meanwhile (`stop`) clears it.
  private resumeAfterLeaving = false;
  // The redemption on its way, if any. A cancelled one may still write its
  // account and then take it back; a reconnect waits for it to end first,
  // since taking the account back can't close a socket opened with it.
  private redemption: { generation: number; done: Promise<void> } | null = null;
  // The latest start getting this on (`ready`), which Sign in waits for: a
  // new pairing then would count as a teardown and leave it off, its
  // approval tab open and never polled.
  private starting: Promise<void> = Promise.resolve();
  // Desktop took over (`stop`) since the latest start.
  private desktop = false;

  constructor(private readonly environment: Environment, private readonly version: string, private readonly onChange: () => void) {}

  snapshot(): DirectState {
    return { ...this.state };
  }

  // Connects while signed in. Called whenever Desktop isn't there.
  async start(): Promise<void> {
    this.desktop = false;
    const ready = this.ready();
    this.starting = ready.then(() => {}, () => {});
    if (!(await ready)) return;
    const generation = this.generation;
    const server = await this.loadServer();
    if (server === null) return;
    const pairing = (await chrome.storage.local.get(PAIRING_KEY))[PAIRING_KEY] as StoredPairing | undefined;
    if (generation !== this.generation) return;
    if (pairing && pairing.expires_at > Date.now() && pairing.server === server) {
      // Resumed only with the key it was started with: a Sign in that made a
      // new key and then failed to start its own pairing leaves the older one
      // behind, which the new key can't redeem.
      const key = await storedKey();
      if (generation !== this.generation) return;
      if (key && key.publicKey === pairing.public_key) {
        this.set({ status: "pairing", userCode: pairing.user_code, message: "" });
        this.poll(pairing, generation);
        return;
      }
    }
    if (await this.account() && generation === this.generation) await this.connect();
  }

  // Turns this on, once a sign-out a previous worker couldn't finish is
  // finished; if that fails again, this stays off and says so, as it did
  // then. Desktop taking over while the marker is read (`stop`) wins:
  // nothing after it turns this back on. True once on.
  private async ready(): Promise<boolean> {
    const before = this.generation;
    const leaving = (await chrome.storage.local.get(LEAVING_KEY))[LEAVING_KEY];
    if (before !== this.generation) return false;
    if (leaving) {
      this.active = true;
      await this.signOut();
      if (!this.active) {
        // Still the server the menu shows and Sign out again leaves it on.
        await this.loadServer();
        return false;
      }
    }
    this.active = true;
    return true;
  }

  // The server's address for the menu; null if a teardown came meanwhile.
  private async loadServer(): Promise<string | null> {
    const generation = this.generation;
    const { server, locked } = await serverAddress();
    if (generation !== this.generation) return null;
    this.set({ server, serverLocked: locked });
    return server;
  }

  // Desktop is there: this connection steps aside, so one browser is never
  // two devices. Whatever was still on its way (a refresh, a socket being
  // opened) is dropped when it arrives.
  stop(): void {
    this.desktop = true;
    this.active = false;
    this.resumeAfterLeaving = false;
    this.teardown();
  }

  private teardown(): void {
    this.generation++;
    this.connecting = null;
    clearTimeout(this.retry);
    clearTimeout(this.polling);
    this.retryAt = 0;
    const cable = this.cable;
    this.cable = null;
    cable?.close();
  }

  async setServer(text: string): Promise<string | null> {
    const { locked } = await serverAddress();
    if (locked) return "Your administrator set the server.";
    const server = validServer(text);
    if (!server) return "Use an https:// address, like https://chatwithwork.example.com.";
    if (await this.account()) return "Sign out first.";
    await chrome.storage.local.set({ [SERVER_KEY]: server });
    this.set({ server });
    return null;
  }

  // Starts pairing: a fresh key, the codes from the server, and the
  // approval page in a new tab, where the person confirms who they are.
  // Returns once the server is chosen, so a server saved after Sign in
  // doesn't change where it signs in; the requests go on without holding
  // the menu up.
  async signIn(): Promise<void> {
    await this.starting;
    if (!this.active) return;
    if (!(await supported())) {
      this.set({ status: "unsupported", message: "Update this browser to sign in: it needs Ed25519 keys (Chrome 137 or later)." });
      return;
    }
    const { server } = await serverAddress();
    // Desktop took over meanwhile, or a sign-out a previous worker left
    // failed again (its error and Sign out again stay): this stays off,
    // and a pairing now would open its approval tab and never be polled.
    if (this.desktop || !this.active) return;
    // A new pairing replaces any before it.
    const generation = ++this.generation;
    clearTimeout(this.polling);
    void this.pair(server, generation);
  }

  private async pair(server: string, generation: number): Promise<void> {
    try {
      const key = await newKey(() => generation === this.generation);
      if (!key || generation !== this.generation) return;
      const agent = (navigator as Navigator & { userAgentData?: { brands: { brand: string }[]; platform?: string } }).userAgentData;
      const pairing: Pairing = await new ServerClient(server, key).startPairing(browserName(agent?.brands, agent?.platform), this.version);
      if (generation !== this.generation) return;
      const stored: StoredPairing = {
        server, device_code: pairing.device_code, user_code: pairing.user_code, url: pairing.verification_uri_complete,
        interval: Math.max(5, pairing.interval || 5), expires_at: Date.now() + pairing.expires_in * 1000, public_key: key.publicKey,
      };
      await chrome.storage.local.set({ [PAIRING_KEY]: stored });
      if (generation !== this.generation) return;
      this.set({ status: "pairing", userCode: pairing.user_code, message: "" });
      await chrome.tabs.create({ url: stored.url });
      this.poll(stored, generation);
    } catch (error) {
      if (generation === this.generation) this.set({ status: "signed_out", message: describe(error) });
    }
  }

  // Cancel drops the pairing, and a redemption already on its way with it.
  async cancelPairing(): Promise<void> {
    this.generation++;
    clearTimeout(this.polling);
    await chrome.storage.local.remove(PAIRING_KEY);
    this.set({ status: "signed_out", userCode: undefined, message: "" });
  }

  // Forgets the key and tokens here. Disconnecting it in Settings on the
  // server revokes it there too; signing out alone leaves it listed, offline.
  // Until the account and key are gone it stays inactive and counts as signed
  // out: an alarm's wake meanwhile would read the old account, refresh it and
  // write it back behind the removal. It's ready to sign in again after,
  // unless Desktop took over meanwhile. When the removal fails, the account
  // and key are still stored: it stays off and signed out here, saying so
  // with Sign out still offered, since being on again would let the next
  // alarm connect the account the person meant to leave.
  async signOut(): Promise<void> {
    // A second try after one that failed finds it off already, and keeps
    // what the first found.
    if (this.active) this.resumeAfterLeaving = true;
    this.active = false;
    this.teardown();
    this.accessToken = null;
    this.leaving = true;
    try {
      await this.store(async () => {
        await chrome.storage.local.set({ [LEAVING_KEY]: true });
        await chrome.storage.local.remove([ACCOUNT_KEY, PAIRING_KEY, RETRY_KEY]);
      });
      await forgetKey();
      await this.store(() => chrome.storage.local.remove(LEAVING_KEY));
    } catch (error) {
      this.set({ status: "offline", userCode: undefined, message: `Couldn't sign out (${String((error as Error)?.message ?? error).slice(0, 120)}). Sign out again.` });
      return;
    }
    this.leaving = false;
    if (this.resumeAfterLeaving) this.active = true;
    this.resumeAfterLeaving = false;
    this.set({ status: "signed_out", organization: undefined, userCode: undefined, message: "" });
  }

  // Polls for `pairing` only while it's still the current one: a pairing
  // that was cancelled or replaced while it opened its approval tab never
  // clears the newer one's poll.
  private poll(pairing: StoredPairing, generation: number): void {
    if (!this.active || generation !== this.generation) return;
    clearTimeout(this.polling);
    this.polling = setTimeout(() => {
      const done: Promise<void> = this.redeem(pairing, generation).finally(() => {
        if (this.redemption?.done === done) this.redemption = null;
      });
      this.redemption = { generation, done };
    }, pairing.interval * 1000);
  }

  private async redeem(pairing: StoredPairing, generation: number): Promise<void> {
    if (!this.active || generation !== this.generation) return;
    if (pairing.expires_at <= Date.now()) {
      await chrome.storage.local.remove(PAIRING_KEY);
      this.set({ status: "signed_out", userCode: undefined, message: "The code expired. Sign in again." });
      return;
    }
    const key = await storedKey();
    if (generation !== this.generation) return;
    if (!key || key.publicKey !== pairing.public_key) return this.cancelPairing();
    try {
      const tokens = await new ServerClient(pairing.server, key).redeem(pairing.device_code);
      const account = await this.keep(pairing.server, tokens, generation);
      await chrome.storage.local.remove(PAIRING_KEY);
      if (generation !== this.generation) throw new Superseded(account);
      this.set({ userCode: undefined });
      await this.connect();
    } catch (error) {
      if (error instanceof Superseded) {
        // Cancelled once its account was written: the cancel wins, so the
        // browser isn't left signed in behind a menu that says it isn't.
        if (error.written) await this.takeBack(error.written);
        return;
      }
      if (generation !== this.generation) return;
      if (error instanceof OAuthError && (error.code === "authorization_pending" || error.code === "slow_down")) {
        if (error.code === "slow_down") pairing.interval += 5;
        this.poll(pairing, generation);
        return;
      }
      await chrome.storage.local.remove(PAIRING_KEY);
      this.set({ status: "signed_out", userCode: undefined, message: error instanceof OAuthError && error.code === "access_denied" ? (error.message === "access_denied" ? "The sign-in was declined." : error.message) : describe(error) });
    }
  }

  // Keeps new tokens, unless what asked for them was torn down meanwhile:
  // then a late answer never brings a signed-out account back. The write
  // waits its turn behind sign-out's removal, and a removal asked for while
  // it's on its way waits for it, so neither lands out of order.
  private async keep(server: string, tokens: Tokens, generation: number): Promise<Account> {
    const previous = await this.account();
    const account: Account = {
      server, device_id: tokens.device_id || previous?.device_id || "", refresh_token: tokens.refresh_token ?? previous?.refresh_token ?? "",
      organization: tokens.account?.name ?? previous?.organization,
    };
    await this.store(async () => {
      if (generation !== this.generation) throw new Superseded();
      await chrome.storage.local.set({ [ACCOUNT_KEY]: account });
    });
    if (generation !== this.generation) throw new Superseded(account);
    this.accessToken = { value: tokens.access_token, expires: Date.now() + tokens.expires_in * 1000 };
    this.set({ organization: account.organization });
    return account;
  }

  // Removes an account a cancelled pairing wrote, unless something since
  // replaced it (a newer pairing) or removed it already (signing out).
  private takeBack(account: Account): Promise<void> {
    return this.store(async () => {
      const stored = (await chrome.storage.local.get(ACCOUNT_KEY))[ACCOUNT_KEY] as Account | undefined;
      if (stored?.refresh_token === account.refresh_token && stored.device_id === account.device_id) {
        await chrome.storage.local.remove(ACCOUNT_KEY);
        this.accessToken = null;
      }
    });
  }

  // Runs one write or removal of the account once those before it ended.
  private store<T>(work: () => Promise<T>): Promise<T> {
    const next = this.storing.then(work, work);
    this.storing = next.catch(() => {});
    return next;
  }

  // The account signed in here, if this build may reach its server: one kept
  // by a build that may reach the hosted service counts as signed out under a
  // development build of the same extension (build-info.ts).
  private async account(): Promise<Account | null> {
    if (this.leaving) return null;
    if ((await chrome.storage.local.get(LEAVING_KEY))[LEAVING_KEY]) return null;
    const account = (await chrome.storage.local.get(ACCOUNT_KEY))[ACCOUNT_KEY] as Account | undefined;
    return account?.refresh_token && typeof account.server === "string" && validServer(account.server) ? account : null;
  }

  // An access token for this connection: the one in memory while it's good,
  // else a refresh that every caller meanwhile (the socket, file calls) joins.
  // The server may rotate the refresh token, so a second refresh started
  // before the first stored its answer would spend a token already spent.
  private liveToken(generation: number): Promise<string> {
    if (this.fresh()) return Promise.resolve(this.accessToken!.value);
    if (this.refreshing?.generation === generation) return this.refreshing.done;
    const done: Promise<string> = this.refresh(generation).finally(() => {
      if (this.refreshing?.done === done) this.refreshing = null;
    });
    this.refreshing = { generation, done };
    return done;
  }

  // Reads the account inside the shared refresh, so it uses the refresh
  // token the last one stored, and ends only once the new one is stored
  // (`keep`, which stores nothing after a teardown).
  private async refresh(generation: number): Promise<string> {
    const account = await this.account();
    const key = await storedKey();
    if (generation !== this.generation) throw new Superseded();
    if (!account || !key) throw new Error("not signed in");
    if (this.fresh()) return this.accessToken!.value;
    const tokens = await new ServerClient(account.server, key).refresh(account.refresh_token);
    await this.keep(account.server, tokens, generation);
    return tokens.access_token;
  }

  private fresh(): boolean {
    return !!this.accessToken && this.accessToken.expires - REFRESH_EARLY_MS > Date.now();
  }

  // A request as the device, for the chat's files (files.ts). It belongs to
  // the connection it started under: once that's torn down (Desktop took
  // over, signing out) it never goes, checked after each wait and last right
  // before it's dispatched, beside the caller's own `beforeSend`.
  async asDevice(method: string, path: string, init: RequestInit = {}, beforeSend?: () => void): Promise<Response> {
    const generation = this.generation;
    const current = () => {
      if (!this.active || generation !== this.generation) throw new Superseded();
    };
    current();
    const account = await this.account();
    const key = await storedKey();
    current();
    if (!account || !key) throw new Error("not signed in");
    const token = await this.liveToken(generation);
    return new ServerClient(account.server, key).asDevice(method, path, token, init, () => {
      current();
      beforeSend?.();
    });
  }

  // One attempt at a time: a call while one is on its way (the alarm's wake
  // during a slow refresh) joins it, so there's never a second socket.
  private connect(): Promise<void> {
    if (!this.active || this.cable) return Promise.resolve();
    if (this.connecting?.generation === this.generation) return this.connecting.done;
    const generation = this.generation;
    const done: Promise<void> = this.open(generation).finally(() => {
      if (this.connecting?.done === done) this.connecting = null;
    });
    this.connecting = { generation, done };
    return done;
  }

  private async open(generation: number): Promise<void> {
    clearTimeout(this.retry);
    this.retryAt = 0;
    // A cancelled pairing's redemption ends first: its account may still be
    // written, and then taken back.
    const redemption = this.redemption;
    if (redemption && redemption.generation !== generation) {
      await redemption.done;
      if (generation !== this.generation) return;
    }
    // A wait the server asked for before this worker restarted still holds.
    const waiting = (await chrome.storage.local.get(RETRY_KEY))[RETRY_KEY] as StoredRetry | undefined;
    if (generation !== this.generation) return;
    if (waiting && waiting.until > Date.now()) {
      this.set({ status: "unavailable", message: waiting.message });
      this.later(waiting.until - Date.now());
      return;
    }
    const account = await this.account();
    const key = await storedKey();
    if (generation !== this.generation) return;
    if (!account || !key) {
      this.set({ status: "signed_out" });
      return;
    }
    this.set({ status: "connecting", organization: account.organization });
    let token: string;
    try {
      token = await this.liveToken(generation);
    } catch (error) {
      if (error instanceof Superseded || generation !== this.generation) return;
      if (error instanceof OAuthError && error.code === "invalid_grant") {
        await this.store(async () => {
          if (generation === this.generation) await chrome.storage.local.remove(ACCOUNT_KEY);
        });
        await forgetKey();
        this.set({ status: "signed_out", organization: undefined, message: error.reason === "revoked" ? "This browser was disconnected in Settings. Sign in again to connect it." : "Sign in again." });
        return;
      }
      if (error instanceof OAuthError && error.code === "temporarily_unavailable") {
        this.set({ status: "unavailable", message: error.message });
        this.later(UNAVAILABLE_WAIT_MS);
        const retry: StoredRetry = { until: this.retryAt, message: error.message };
        await this.store(async () => {
          if (generation === this.generation) await chrome.storage.local.set({ [RETRY_KEY]: retry });
        });
        return;
      }
      this.set({ status: "offline", message: describe(error) });
      this.later(this.backoff());
      return;
    }
    const url = socketUrl(account.server);
    const credentials = { accessToken: token, proof: await proof(key, "GET", url.replace(/^ws/, "http"), { accessToken: token }), version: this.version };
    if (generation !== this.generation || !this.active || this.cable) return;
    // Each socket speaks only for itself: one that was replaced or closed
    // here never changes the current connection.
    const cable: Cable = new Cable(url, credentials, {
      onReady: () => {
        if (this.cable !== cable) return;
        this.connectedAt = Date.now();
        this.set({ status: "connected", message: "" });
      },
      onMessage: (message) => {
        if (this.cable === cable) void this.answer(cable, message);
      },
      onEnd: (ended) => {
        if (this.cable === cable) this.ended(ended);
      },
    });
    this.cable = cable;
  }

  private async answer(cable: Cable, message: unknown): Promise<void> {
    if (!message || typeof message !== "object") return;
    // A call belongs to the connection that accepted it: once that's torn
    // down (signing out, Desktop taking over) its checks find it stopped, so
    // an upload never hands the page its files after, and signing in again
    // starts a new connection that never brings it back.
    const generation = this.generation;
    const environment: Environment = { ...this.environment, stopped: () => generation !== this.generation || this.environment.stopped() };
    const reply = await handle({ environment, version: this.version }, message as Record<string, unknown>);
    if (reply && cable === this.cable) cable.send(reply);
  }

  private ended(ended: Ended): void {
    this.cable = null;
    if (!this.active) return;
    if (this.connectedAt && Date.now() - this.connectedAt >= STABLE_AFTER_MS) this.attempt = 0;
    this.connectedAt = 0;
    if (ended.kind === "unauthorized" || ended.kind === "rejected") this.accessToken = null;
    this.set({ status: "offline", message: ended.kind === "idle" ? "No answer from the server." : "" });
    this.later(this.backoff());
  }

  private later(ms: number): void {
    clearTimeout(this.retry);
    this.retryAt = Date.now() + ms;
    this.retry = setTimeout(() => void this.connect(), ms);
  }

  // Full-jitter exponential backoff, as the daemon's.
  private backoff(): number {
    const ceiling = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.min(this.attempt, 16));
    this.attempt++;
    return Math.max(250, Math.random() * ceiling);
  }

  // A reconnect the alarm asks for: a worker that slept starts here again.
  // A retry already set (the backoff, or five minutes after the organization
  // turned browsers off) is left to come when it's due.
  async wake(): Promise<void> {
    if (!this.active || Date.now() < this.retryAt) return;
    if (!this.cable && this.state.status !== "pairing") await this.connect();
  }

  private set(change: Partial<DirectState>): void {
    this.state = { ...this.state, ...change };
    this.onChange();
  }
}

function describe(error: unknown): string {
  if (error instanceof OAuthError) return error.message;
  if (error instanceof DOMException && error.name === "TimeoutError") return "The server didn't answer in time. Check the address and your connection.";
  // fetch says a network failure as a TypeError; anything else is ours to name.
  if (error instanceof TypeError && /fetch/i.test(error.message)) return `Can't reach the server (${error.message.slice(0, 80)}). Check the address and your connection.`;
  return `Couldn't sign in: ${String((error as Error)?.message ?? error).slice(0, 200)}`;
}

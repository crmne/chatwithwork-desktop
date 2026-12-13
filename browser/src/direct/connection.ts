// The extension's own connection to Chat with Work, used only when Chat
// with Work Desktop isn't installed (background.ts decides): signing in with
// the device flow, keeping a live access token, the socket, its MCP server,
// and reconnecting with jittered backoff, as the daemon's tunnel does
// (src/tunnel/mod.rs).

import { Cable, socketUrl, type Ended } from "./cable.js";
import { browserName, OAuthError, ServerClient, type Pairing, type Tokens } from "./client.js";
import { proof, supported, type DeviceKey } from "./dpop.js";
import { forgetKey, newKey, storedKey } from "./keystore.js";
import { handle } from "./mcp.js";
import type { Environment } from "./tools.js";

import { DEFAULT_SERVER, HOSTED_ALLOWED, HOSTED_HOSTS } from "./build-info.js";

export { DEFAULT_SERVER };
const ACCOUNT_KEY = "directAccount";
const SERVER_KEY = "directServer";
const PAIRING_KEY = "directPairing";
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

interface StoredPairing {
  server: string;
  device_code: string;
  user_code: string;
  url: string;
  interval: number;
  expires_at: number;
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

export class DirectConnection {
  private state: DirectState = { status: "signed_out", message: "", server: DEFAULT_SERVER, serverLocked: false };
  private cable: Cable | null = null;
  private accessToken: { value: string; expires: number } | null = null;
  private attempt = 0;
  private connectedAt = 0;
  private retry: ReturnType<typeof setTimeout> | undefined;
  private polling: ReturnType<typeof setTimeout> | undefined;
  private active = false;

  constructor(private readonly environment: Environment, private readonly version: string, private readonly onChange: () => void) {}

  snapshot(): DirectState {
    return { ...this.state };
  }

  // Connects while signed in. Called whenever Desktop isn't there.
  async start(): Promise<void> {
    this.active = true;
    const { server, locked } = await serverAddress();
    this.set({ server, serverLocked: locked });
    const pairing = (await chrome.storage.local.get(PAIRING_KEY))[PAIRING_KEY] as StoredPairing | undefined;
    if (pairing && pairing.expires_at > Date.now() && pairing.server === server) {
      this.set({ status: "pairing", userCode: pairing.user_code, message: "" });
      this.poll(pairing);
      return;
    }
    if (await this.account()) await this.connect();
  }

  // Desktop is there: this connection steps aside, so one browser is never two devices.
  stop(): void {
    this.active = false;
    clearTimeout(this.retry);
    clearTimeout(this.polling);
    this.cable?.close();
    this.cable = null;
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
  async signIn(): Promise<void> {
    if (!(await supported())) {
      this.set({ status: "unsupported", message: "Update this browser to sign in: it needs Ed25519 keys (Chrome 137 or later)." });
      return;
    }
    const { server } = await serverAddress();
    try {
      const key = await newKey();
      const agent = (navigator as Navigator & { userAgentData?: { brands: { brand: string }[]; platform?: string } }).userAgentData;
      const pairing: Pairing = await new ServerClient(server, key).startPairing(browserName(agent?.brands, agent?.platform), this.version);
      const stored: StoredPairing = {
        server, device_code: pairing.device_code, user_code: pairing.user_code, url: pairing.verification_uri_complete,
        interval: Math.max(5, pairing.interval || 5), expires_at: Date.now() + pairing.expires_in * 1000,
      };
      await chrome.storage.local.set({ [PAIRING_KEY]: stored });
      this.set({ status: "pairing", userCode: pairing.user_code, message: "" });
      await chrome.tabs.create({ url: stored.url });
      this.poll(stored);
    } catch (error) {
      this.set({ status: "signed_out", message: describe(error) });
    }
  }

  async cancelPairing(): Promise<void> {
    clearTimeout(this.polling);
    await chrome.storage.local.remove(PAIRING_KEY);
    this.set({ status: "signed_out", userCode: undefined, message: "" });
  }

  // Forgets the key and tokens here. Disconnecting it in Settings on the
  // server revokes it there too; signing out alone leaves it listed, offline.
  async signOut(): Promise<void> {
    this.stop();
    this.active = true;
    this.accessToken = null;
    await chrome.storage.local.remove([ACCOUNT_KEY, PAIRING_KEY]);
    await forgetKey();
    this.set({ status: "signed_out", organization: undefined, userCode: undefined, message: "" });
  }

  private poll(pairing: StoredPairing): void {
    clearTimeout(this.polling);
    this.polling = setTimeout(() => void this.redeem(pairing), pairing.interval * 1000);
  }

  private async redeem(pairing: StoredPairing): Promise<void> {
    if (!this.active) return;
    if (pairing.expires_at <= Date.now()) {
      await chrome.storage.local.remove(PAIRING_KEY);
      this.set({ status: "signed_out", userCode: undefined, message: "The code expired. Sign in again." });
      return;
    }
    const key = await storedKey();
    if (!key) return this.cancelPairing();
    try {
      const tokens = await new ServerClient(pairing.server, key).redeem(pairing.device_code);
      await this.keep(pairing.server, tokens);
      await chrome.storage.local.remove(PAIRING_KEY);
      this.set({ userCode: undefined });
      await this.connect();
    } catch (error) {
      if (error instanceof OAuthError && (error.code === "authorization_pending" || error.code === "slow_down")) {
        if (error.code === "slow_down") pairing.interval += 5;
        this.poll(pairing);
        return;
      }
      await chrome.storage.local.remove(PAIRING_KEY);
      this.set({ status: "signed_out", userCode: undefined, message: error instanceof OAuthError && error.code === "access_denied" ? (error.message === "access_denied" ? "The sign-in was declined." : error.message) : describe(error) });
    }
  }

  private async keep(server: string, tokens: Tokens): Promise<void> {
    const previous = await this.account();
    const account: Account = {
      server, device_id: tokens.device_id || previous?.device_id || "", refresh_token: tokens.refresh_token ?? previous?.refresh_token ?? "",
      organization: tokens.account?.name ?? previous?.organization,
    };
    await chrome.storage.local.set({ [ACCOUNT_KEY]: account });
    this.accessToken = { value: tokens.access_token, expires: Date.now() + tokens.expires_in * 1000 };
    this.set({ organization: account.organization });
  }

  private async account(): Promise<Account | null> {
    const account = (await chrome.storage.local.get(ACCOUNT_KEY))[ACCOUNT_KEY] as Account | undefined;
    return account?.refresh_token ? account : null;
  }

  private async liveToken(account: Account, key: DeviceKey): Promise<string> {
    if (this.accessToken && this.accessToken.expires - REFRESH_EARLY_MS > Date.now()) return this.accessToken.value;
    const tokens = await new ServerClient(account.server, key).refresh(account.refresh_token);
    await this.keep(account.server, tokens);
    return tokens.access_token;
  }

  // A request as the device, for the chat's files (files.ts).
  async asDevice(method: string, path: string, init: RequestInit = {}): Promise<Response> {
    const account = await this.account();
    const key = await storedKey();
    if (!account || !key) throw new Error("not signed in");
    return new ServerClient(account.server, key).asDevice(method, path, await this.liveToken(account, key), init);
  }

  private async connect(): Promise<void> {
    if (!this.active || this.cable) return;
    clearTimeout(this.retry);
    const account = await this.account();
    const key = await storedKey();
    if (!account || !key) {
      this.set({ status: "signed_out" });
      return;
    }
    this.set({ status: "connecting", organization: account.organization });
    let token: string;
    try {
      token = await this.liveToken(account, key);
    } catch (error) {
      if (error instanceof OAuthError && error.code === "invalid_grant") {
        await chrome.storage.local.remove(ACCOUNT_KEY);
        await forgetKey();
        this.set({ status: "signed_out", organization: undefined, message: error.reason === "revoked" ? "This browser was disconnected in Settings. Sign in again to connect it." : "Sign in again." });
        return;
      }
      if (error instanceof OAuthError && error.code === "temporarily_unavailable") {
        this.set({ status: "unavailable", message: error.message });
        this.later(5 * 60_000);
        return;
      }
      this.set({ status: "offline", message: describe(error) });
      this.later(this.backoff());
      return;
    }
    const url = socketUrl(account.server);
    const credentials = { accessToken: token, proof: await proof(key, "GET", url.replace(/^ws/, "http"), { accessToken: token }), version: this.version };
    this.cable = new Cable(url, credentials, {
      onReady: () => {
        this.connectedAt = Date.now();
        this.set({ status: "connected", message: "" });
      },
      onMessage: (message) => void this.answer(message),
      onEnd: (ended) => this.ended(ended),
    });
  }

  private async answer(message: unknown): Promise<void> {
    if (!message || typeof message !== "object") return;
    const cable = this.cable;
    const reply = await handle({ environment: this.environment, version: this.version }, message as Record<string, unknown>);
    if (reply && cable === this.cable) cable?.send(reply);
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
    this.retry = setTimeout(() => void this.connect(), ms);
  }

  // Full-jitter exponential backoff, as the daemon's.
  private backoff(): number {
    const ceiling = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.min(this.attempt, 16));
    this.attempt++;
    return Math.max(250, Math.random() * ceiling);
  }

  // A reconnect the alarm asks for: a worker that slept starts here again.
  async wake(): Promise<void> {
    if (!this.active) return;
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

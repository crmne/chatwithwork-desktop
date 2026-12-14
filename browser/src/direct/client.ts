// The server's pairing and token endpoints, as the daemon speaks them
// (src/auth/client.rs): the device flow (RFC 8628) started with this
// browser's public key, and DPoP-bound access tokens refreshed with a
// proof over the server's latest nonce. Requests are JSON over fetch, with
// no cookie: `credentials: "omit"`, so a sign-in to the site in this browser
// never counts as the extension's.

import { proof, type DeviceKey } from "./dpop.js";

export const SCOPE = "desktop:serve";
export const PLATFORM = "browser";
export const DEVICE_CODE_GRANT = "urn:ietf:params:oauth:grant-type:device_code";
// How long one request to the pairing and token endpoints may take: a server
// or proxy that never answers fails, so the menu can offer Sign in again.
export const REQUEST_TIMEOUT_MS = 30_000;

export interface Pairing {
  device_code: string;
  user_code: string;
  verification_uri: string;
  verification_uri_complete: string;
  expires_in: number;
  interval: number;
}

export interface Tokens {
  access_token: string;
  expires_in: number;
  refresh_token?: string;
  device_id: string;
  account?: { id: string; name: string; role: string };
}

// An OAuth error by its code: authorization_pending, slow_down,
// access_denied, expired_token, invalid_grant, temporarily_unavailable.
export class OAuthError extends Error {
  constructor(readonly code: string, message: string, readonly reason?: string) {
    super(message);
  }
}

type Fetch = typeof fetch;

export class ServerClient {
  private nonce: string | null = null;

  // The global fetch, called as a plain function: kept as a method of this object it throws "Illegal invocation".
  constructor(readonly server: string, private readonly key: DeviceKey, private readonly fetcher: Fetch = (input, init) => fetch(input, init)) {}

  async startPairing(name: string, version: string): Promise<Pairing> {
    return pairingFrom(await this.post("/desktop/device_authorizations", {
      client_id: "chatwithwork-browser", scope: SCOPE, public_key: this.key.publicKey, name, platform: PLATFORM, client_version: version,
    }));
  }

  // Tokens once the person approved, or an OAuthError (authorization_pending
  // until then). A new device always gets its id and a refresh token, as the
  // daemon requires (src/auth/client.rs).
  async redeem(deviceCode: string): Promise<Tokens> {
    const tokens = tokensFrom(await this.post("/desktop/token", { grant_type: DEVICE_CODE_GRANT, device_code: deviceCode, client_id: "chatwithwork-browser" }));
    if (!tokens.device_id || !tokens.refresh_token) throw unexpected();
    return tokens;
  }

  refresh(refreshToken: string): Promise<Tokens> {
    return this.post("/desktop/token", { grant_type: "refresh_token", refresh_token: refreshToken, client_id: "chatwithwork-browser" }).then(tokensFrom);
  }

  // A request as the device, with its access token: fetching a chat's file
  // or sending one into a chat. The answer is the raw response.
  // `beforeSend` runs right before it's dispatched, nothing awaited in
  // between, and throws to keep it from going.
  async asDevice(method: string, path: string, accessToken: string, init: RequestInit = {}, beforeSend?: () => void): Promise<Response> {
    const url = this.url(path);
    const headers = new Headers(init.headers);
    headers.set("Authorization", `DPoP ${accessToken}`);
    headers.set("DPoP", await proof(this.key, method, url, { accessToken }));
    beforeSend?.();
    return this.fetcher(url, { ...init, method, headers, credentials: "omit", redirect: "error", cache: "no-store" });
  }

  url(path: string): string {
    return new URL(path, this.server).toString();
  }

  // The token endpoint wants a nonce it gave out: the first answer without
  // one says use_dpop_nonce and carries it, and the request goes again once.
  private async post(path: string, body: Record<string, unknown>, retried = false): Promise<Record<string, unknown>> {
    const url = this.url(path);
    const response = await this.fetcher(url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json", DPoP: await proof(this.key, "POST", url, { nonce: this.nonce }) },
      body: JSON.stringify(body),
      credentials: "omit",
      redirect: "error",
      cache: "no-store",
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    const nonce = response.headers.get("DPoP-Nonce");
    if (nonce) this.nonce = nonce;
    let answer: Record<string, unknown> = {};
    let parsed = false;
    try {
      const value: unknown = await response.json();
      if (value && typeof value === "object" && !Array.isArray(value)) {
        answer = value as Record<string, unknown>;
        parsed = true;
      }
    } catch {
      // Not JSON: a proxy's error page. Said by its status below.
    }
    // A 200 that isn't the server's JSON (a captive portal's or proxy's page)
    // is no answer at all, never an empty success.
    if (response.ok) {
      if (!parsed) throw unexpected();
      return answer;
    }
    const code = typeof answer.error === "string" ? answer.error : `http_${response.status}`;
    if (code === "use_dpop_nonce" && !retried && nonce) return this.post(path, body, true);
    const description = typeof answer.error_description === "string" ? answer.error_description : `The server answered ${response.status}`;
    throw new OAuthError(code, description.slice(0, 300), typeof answer.reason === "string" ? answer.reason : undefined);
  }
}

function unexpected(): OAuthError {
  return new OAuthError("invalid_response", "The server's answer wasn't understood. Check the address and try again.");
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

function seconds(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : null;
}

// The fields pairing needs, or invalid_response: nothing half-understood is
// stored or opened.
function pairingFrom(answer: Record<string, unknown>): Pairing {
  const device_code = text(answer.device_code);
  const user_code = text(answer.user_code);
  const verification_uri_complete = text(answer.verification_uri_complete);
  const expires_in = seconds(answer.expires_in);
  if (!device_code || !user_code || !verification_uri_complete || !expires_in) throw unexpected();
  return {
    device_code, user_code, verification_uri_complete, expires_in,
    verification_uri: text(answer.verification_uri) ?? verification_uri_complete,
    interval: seconds(answer.interval) ?? 5,
  };
}

// The fields a token answer needs before anything is kept: an access token
// and when it expires. The device id may be a string or a number, as the
// daemon takes it.
function tokensFrom(answer: Record<string, unknown>): Tokens {
  const access_token = text(answer.access_token);
  const expires_in = seconds(answer.expires_in);
  if (!access_token || !expires_in) throw unexpected();
  const device = typeof answer.device_id === "number" && Number.isFinite(answer.device_id) ? String(answer.device_id) : text(answer.device_id);
  const account = answer.account as Record<string, unknown> | undefined;
  return {
    access_token, expires_in,
    refresh_token: text(answer.refresh_token) ?? undefined,
    device_id: device ?? "",
    account: account && typeof account === "object" && text(account.name)
      ? { id: String(account.id ?? ""), name: account.name as string, role: String(account.role ?? "") }
      : undefined,
  };
}

// The device's name in Settings: the browser and the system it runs on,
// "Chrome on Linux", so two of a person's browsers tell apart (Settings has
// no way to rename a computer). "Browser" or "this computer" where the
// browser doesn't say.
export function browserName(brands: readonly { brand: string }[] | undefined, platform?: string): string {
  const names: Record<string, string> = {
    "Google Chrome": "Chrome", "Microsoft Edge": "Edge", Brave: "Brave", Opera: "Opera", Vivaldi: "Vivaldi", Chromium: "Chromium",
  };
  const systems: Record<string, string> = { Linux: "Linux", macOS: "macOS", Windows: "Windows", "Chrome OS": "ChromeOS", ChromeOS: "ChromeOS" };
  const known = (brands ?? []).map((entry) => names[entry.brand]).filter(Boolean);
  // Chromium is in every Chromium-family browser's list: a brand of its own wins.
  const name = known.find((entry) => entry !== "Chromium") ?? known[0] ?? "Browser";
  return `${name} on ${systems[platform ?? ""] ?? "this computer"}`;
}

// The extension's own device key, when it connects to Chat with Work
// without Chat with Work Desktop: an Ed25519 key made by the browser's
// WebCrypto as non-extractable, so no script, the extension's own included,
// can read its private half, and kept in the extension's IndexedDB. Every
// request to the server carries a DPoP proof (RFC 9449) signed with it, and
// the server binds its tokens to it, as it does the daemon's
// (src/auth/key.rs). Never a cookie.

export interface DeviceKey {
  // The public key as base64url of its 32 raw bytes: the JWK's `x`.
  publicKey: string;
  sign(data: Uint8Array): Promise<Uint8Array>;
}

const encoder = new TextEncoder();

export function base64url(bytes: Uint8Array | ArrayBuffer): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = "";
  for (const byte of view) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function base64urlText(text: string): string {
  return base64url(encoder.encode(text));
}

export async function keyFromPair(pair: CryptoKeyPair): Promise<DeviceKey> {
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  return {
    publicKey: base64url(raw),
    sign: async (data) => new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, pair.privateKey, data as BufferSource)),
  };
}

// A new key pair whose private half never leaves WebCrypto.
export async function generatePair(): Promise<CryptoKeyPair> {
  return (await crypto.subtle.generateKey({ name: "Ed25519" }, false, ["sign", "verify"])) as CryptoKeyPair;
}

// Whether this browser makes Ed25519 keys (Chrome 137 and later).
export async function supported(): Promise<boolean> {
  try {
    await generatePair();
    return true;
  } catch {
    return false;
  }
}

// A proof for one request: `method` and `url` (only its host and path count
// on the server), the server's latest nonce when it asked for one, and the
// access token the request carries.
export async function proof(key: DeviceKey, method: string, url: string, options: { nonce?: string | null; accessToken?: string } = {}): Promise<string> {
  const header = { typ: "dpop+jwt", alg: "EdDSA", jwk: { kty: "OKP", crv: "Ed25519", x: key.publicKey } };
  const target = new URL(url);
  const claims: Record<string, unknown> = {
    jti: base64url(crypto.getRandomValues(new Uint8Array(16))),
    htm: method.toUpperCase(),
    htu: `${target.protocol}//${target.host}${target.pathname}`,
    iat: Math.floor(Date.now() / 1000),
  };
  if (options.nonce) claims.nonce = options.nonce;
  if (options.accessToken) {
    claims.ath = base64url(await crypto.subtle.digest("SHA-256", encoder.encode(options.accessToken)));
  }
  const input = `${base64urlText(JSON.stringify(header))}.${base64urlText(JSON.stringify(claims))}`;
  return `${input}.${base64url(await key.sign(encoder.encode(input)))}`;
}

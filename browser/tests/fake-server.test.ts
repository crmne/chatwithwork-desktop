// The e2e's stand-in for Chat with Work's server checks what the server
// checks: a test that leans on it must fail where the server would.

import assert from "node:assert/strict";
import { test } from "node:test";
import { checkProof, FakeServer } from "../e2e/fake-server.js";
import { generatePair, keyFromPair, proof } from "../src/direct/dpop.js";

test("a proof is for the whole address: another port is another request", async () => {
  const key = await keyFromPair(await generatePair());
  const jwt = await proof(key, "POST", "http://127.0.0.1:3001/desktop/token");
  assert.ok(checkProof(jwt, "POST", "http://127.0.0.1:3001/desktop/token"));
  assert.throws(() => checkProof(jwt, "POST", "http://127.0.0.1:3002/desktop/token"), /other request/);
  assert.throws(() => checkProof(jwt, "POST", "https://127.0.0.1:3001/desktop/token"), /other request/);
  assert.throws(() => checkProof(jwt, "POST", "http://127.0.0.1:3001/desktop/other"), /other request/);
});

test("a WebSocket frame that arrives in pieces is read once it's all there", () => {
  const server = new FakeServer();
  const frames = (server as unknown as { frames(chunk: Buffer): void }).frames.bind(server);
  const payload = Buffer.from(JSON.stringify({ command: "message", identifier: JSON.stringify({ channel: "Desktop::Channel" }), data: JSON.stringify({ jsonrpc: "2.0", method: "note", pad: "x".repeat(200) }) }));
  const mask = Buffer.from([1, 2, 3, 4]);
  const masked = Buffer.from(payload.map((byte, index) => byte ^ mask[index % 4]));
  const frame = Buffer.concat([Buffer.from([0x81, 0xfe, payload.length >> 8, payload.length & 0xff]), mask, masked]);
  for (const piece of [frame.subarray(0, 2), frame.subarray(2, 3), frame.subarray(3, 9), frame.subarray(9)]) frames(piece);
  assert.equal(server.received.length, 1);
  assert.equal(server.received[0].method, "note");
  server.server.close();
});

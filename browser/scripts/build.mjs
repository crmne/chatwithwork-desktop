// Build the extension into build/: compile the TypeScript with tsc and copy
// the static files. `--store` also writes chatwithwork-browser.zip for
// the Chrome Web Store, without the manifest's development `key` (the store
// keeps the ID from the key.pem uploaded with the first version). `--unpacked`
// packages the public key too, so manual installs keep the native host's ID.
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const out = join(root, "build");
const tsc = join(root, "node_modules", ".bin", "tsc");
const store = process.argv.includes("--store");
const unpacked = process.argv.includes("--unpacked");
if (store && unpacked) throw new Error("Choose either the store or unpacked package");
const manifest = JSON.parse(readFileSync(join(root, "static", "manifest.json"), "utf8"));
const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
if (manifest.version !== pkg.version) throw new Error("Manifest and package versions must match");

rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
execFileSync(tsc, ["-p", root], { stdio: "inherit" });
cpSync(join(root, "static"), out, { recursive: true });

// The unit tests, compiled apart from the extension.
if (existsSync(join(root, "tests", "tsconfig.json"))) {
  execFileSync(tsc, ["-p", join(root, "tests")], { stdio: "inherit" });
}

// Only the packages people install talk to chatwithwork.com by default; every
// other build (tests, e2e, `npm run build` for development) keeps
// src/direct/build-info.ts, which refuses the hosted service outright.
export const RELEASE_BUILD_INFO = `export const DEFAULT_SERVER = "https://chatwithwork.com";
export const HOSTED_ALLOWED = true;
export const HOSTED_HOSTS = ["chatwithwork.com", "staging.chatwithwork.com"];
`;
if (store || unpacked) {
  writeFileSync(join(out, "js", "direct", "build-info.js"), RELEASE_BUILD_INFO);
  if (store) {
    delete manifest.key;
    writeFileSync(join(out, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  }
  const zip = join(root, store ? "chatwithwork-browser.zip" : `chatwithwork-browser-${manifest.version}-unpacked.zip`);
  rmSync(zip, { force: true });
  execFileSync("zip", ["-qr", "-X", zip, "."], { cwd: out, stdio: "inherit" });
  console.log(`wrote ${zip}`);
}

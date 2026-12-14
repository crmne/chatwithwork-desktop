// What kind of build this is, for the direct connection's server. This file
// is the development build's: it defaults to a local Chat with Work and
// refuses the hosted one outright, so no test, e2e run or unpacked dev build
// can ever pair with chatwithwork.com, whatever its profile says.
// `npm run package` and `npm run package:unpacked` (the only builds people
// install) replace it with RELEASE_BUILD_INFO from scripts/build.mjs.

export const DEFAULT_SERVER = "http://localhost:3000";
export const HOSTED_ALLOWED = false;
export const HOSTED_HOSTS = ["chatwithwork.com", "staging.chatwithwork.com"];

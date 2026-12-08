import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const webRoot = path.resolve(import.meta.dirname, "..");
const directServer = path.join(webRoot, ".next", "standalone", "server.js");
const nestedServer = path.join(
  webRoot,
  ".next",
  "standalone",
  "apps",
  "web",
  "server.js"
);
const serverScript = fs.existsSync(directServer)
  ? directServer
  : fs.existsSync(nestedServer)
    ? nestedServer
    : null;

if (!serverScript) {
  console.error(
    "Missing Next.js standalone server.js. Run `npm --prefix apps/web run build` before `npm --prefix apps/web run test:e2e`."
  );
  process.exit(1);
}

const child = spawn(process.execPath, [serverScript], {
  cwd: path.dirname(serverScript),
  env: {
    ...process.env,
    PORT: process.env.PORT ?? "13002",
    HOSTNAME: process.env.HOSTNAME ?? "127.0.0.1",
    NODE_ENV: "production",
  },
  stdio: "inherit",
});

function shutdown(signal) {
  if (!child.killed) {
    child.kill(signal);
  }
}

process.on("SIGINT", () => shutdown("SIGINT"));
process.on("SIGTERM", () => shutdown("SIGTERM"));

child.on("exit", (code, signal) => {
  if (signal) {
    process.exit(1);
  }
  process.exit(code ?? 0);
});

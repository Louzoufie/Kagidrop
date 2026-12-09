#!/usr/bin/env node
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const DOMAIN_RE = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/i;

function parseEnvFile(envPath) {
  const out = {};
  if (!envPath || !existsSync(envPath)) {
    return out;
  }
  for (const rawLine of readFileSync(envPath, "utf8").split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    const key = line.slice(0, eq).trim();
    let val = line.slice(eq + 1).trim();
    if (
      (val.startsWith('"') && val.endsWith('"')) ||
      (val.startsWith("'") && val.endsWith("'"))
    ) {
      val = val.slice(1, -1);
    }
    out[key] = val;
  }
  return out;
}

function validatePort(rawValue, label) {
  const str = String(rawValue ?? "").trim();
  if (!/^\d+$/.test(str)) {
    throw new Error(`Invalid ${label}: expected integer port 1024..65535, got ${JSON.stringify(rawValue)}`);
  }
  const num = Number.parseInt(str, 10);
  if (!Number.isInteger(num) || num < 1024 || num > 65535) {
    throw new Error(`Invalid ${label}: expected port 1024..65535, got ${num}`);
  }
  return num;
}

export function renderNginxSite({ template, domain, webPort, apiPort }) {
  if (typeof template !== "string" || template.trim().length === 0) {
    throw new Error("Nginx template must be a non-empty string");
  }
  const cleanDomain = String(domain ?? "").trim();
  if (!DOMAIN_RE.test(cleanDomain)) {
    throw new Error(`Invalid domain for Nginx server_name: ${JSON.stringify(domain)}`);
  }
  const cleanWebPort = validatePort(webPort, "webPort");
  const cleanApiPort = validatePort(apiPort, "apiPort");
  if (cleanWebPort === cleanApiPort) {
    throw new Error(`webPort and apiPort must be distinct (both were ${cleanWebPort})`);
  }

  const rendered = template
    .replaceAll("__KAGIDROP_DOMAIN__", cleanDomain)
    .replaceAll("__KAGIDROP_WEB_PORT__", String(cleanWebPort))
    .replaceAll("__KAGIDROP_API_PORT__", String(cleanApiPort));

  if (/__KAGIDROP_/.test(rendered)) {
    throw new Error("Rendered Nginx config still contains unresolved __KAGIDROP_ placeholders");
  }
  return rendered;
}

function parseArgs(argv) {
  const opts = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = argv[i + 1];
    switch (arg) {
      case "--domain":
        if (next === undefined) throw new Error("--domain requires a value");
        opts.domain = next;
        i += 1;
        break;
      case "--web-port":
        if (next === undefined) throw new Error("--web-port requires a value");
        opts.webPort = next;
        i += 1;
        break;
      case "--api-port":
        if (next === undefined) throw new Error("--api-port requires a value");
        opts.apiPort = next;
        i += 1;
        break;
      case "--env-file":
        if (next === undefined) throw new Error("--env-file requires a value");
        opts.envFile = next;
        i += 1;
        break;
      case "--template":
        if (next === undefined) throw new Error("--template requires a value");
        opts.templatePath = next;
        i += 1;
        break;
      case "--out":
        if (next === undefined) throw new Error("--out requires a value");
        opts.outPath = next;
        i += 1;
        break;
      default:
        throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function main() {
  const scriptDir = dirname(fileURLToPath(import.meta.url));
  const repoRoot = resolve(scriptDir, "../..");
  const opts = parseArgs(process.argv.slice(2));
  const envFromFile = parseEnvFile(opts.envFile ?? resolve(repoRoot, ".env"));

  const pick = (cliVal, envKey, fallback) => {
    const v = (cliVal ?? process.env[envKey] ?? envFromFile[envKey] ?? fallback).trim();
    return v || fallback;
  };

  const templatePath = opts.templatePath ?? resolve(repoRoot, "infra/nginx/kagidrop.conf.template");
  const template = readFileSync(templatePath, "utf8");
  const rendered = renderNginxSite({
    template,
    domain: pick(opts.domain, "KAGIDROP_DOMAIN", "demo.kagidrop.app"),
    webPort: pick(opts.webPort, "KAGIDROP_WEB_HOST_PORT", "3020"),
    apiPort: pick(opts.apiPort, "KAGIDROP_API_HOST_PORT", "8080"),
  });

  if (opts.outPath) {
    writeFileSync(resolve(opts.outPath), rendered, "utf8");
  } else {
    process.stdout.write(rendered);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main();
  } catch (err) {
    process.stderr.write(`${err.message}\n`);
    process.exitCode = 1;
  }
}

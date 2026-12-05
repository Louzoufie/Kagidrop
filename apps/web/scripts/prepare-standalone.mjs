import fs from "node:fs";
import path from "node:path";

const webRoot = path.resolve(import.meta.dirname, "..");
const standaloneDir = path.join(webRoot, ".next", "standalone");

if (fs.existsSync(standaloneDir)) {
  const staticSrc = path.join(webRoot, ".next", "static");
  const staticDest = path.join(standaloneDir, ".next", "static");
  fs.rmSync(staticDest, { recursive: true, force: true });
  if (fs.existsSync(staticSrc)) {
    fs.cpSync(staticSrc, staticDest, { recursive: true, force: true });
  }

  const publicSrc = path.join(webRoot, "public");
  const publicDest = path.join(standaloneDir, "public");
  fs.rmSync(publicDest, { recursive: true, force: true });
  if (fs.existsSync(publicSrc)) {
    fs.cpSync(publicSrc, publicDest, { recursive: true, force: true });
  }
}

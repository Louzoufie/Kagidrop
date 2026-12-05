import type { NextConfig } from "next";
import { PHASE_PRODUCTION_BUILD } from "next/constants.js";
import { assertPinnedWorkerPubkeyParity } from "./src/lib/env.ts";

export default function nextConfig(phase: string): NextConfig {
  if (phase === PHASE_PRODUCTION_BUILD) {
    assertPinnedWorkerPubkeyParity();
  }

  return {
    output: "standalone",
  };
}

import { type NextRequest, NextResponse } from "next/server.js";
import {
  buildContentSecurityPolicy,
  generateCspNonce,
  SECURITY_HEADERS,
} from "./lib/csp.ts";

export function proxy(request: NextRequest) {
  const nonce = generateCspNonce();
  const contentSecurityPolicy = buildContentSecurityPolicy({
    nonce,
    nodeEnv: process.env.NODE_ENV,
    r2PublicOrigin: process.env.R2_PUBLIC_ORIGIN,
  });

  const requestHeaders = new Headers(request.headers);
  requestHeaders.set("x-nonce", nonce);
  requestHeaders.set("Content-Security-Policy", contentSecurityPolicy);

  const response = NextResponse.next({
    request: {
      headers: requestHeaders,
    },
  });

  response.headers.set("Content-Security-Policy", contentSecurityPolicy);
  for (const [headerName, headerValue] of Object.entries(SECURITY_HEADERS)) {
    response.headers.set(headerName, headerValue);
  }

  return response;
}

export const config = {
  matcher: ["/((?!api|_next/static|_next/image|favicon.ico|icon.svg).*)"],
};

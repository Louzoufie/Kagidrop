"use client";

import { IBM_Plex_Sans, JetBrains_Mono } from "next/font/google";
import "./globals.css";

const ibmPlexSans = IBM_Plex_Sans({
  subsets: ["latin"],
  weight: ["400", "500"],
  display: "swap",
  variable: "--font-ibm-plex-sans",
});

const jetbrainsMono = JetBrains_Mono({
  subsets: ["latin"],
  weight: ["400", "500"],
  display: "swap",
  variable: "--font-jetbrains-mono",
});

export default function GlobalError({
  reset,
}: {
  error: Error & { digest?: string };
  reset: () => void;
}) {
  return (
    <html
      lang="en"
      className={`${ibmPlexSans.variable} ${jetbrainsMono.variable}`}
    >
      <body className="min-h-screen bg-bg-canvas font-sans text-text-primary antialiased">
        <a href="#main-content" data-testid="skip-to-main" className="skip-link">
          Skip to main content
        </a>
        <main
          id="main-content"
          tabIndex={-1}
          className="mx-auto max-w-[1360px] px-4 py-12 md:px-6"
        >
          <div className="max-w-xl rounded-[12px] border border-border-hairline bg-bg-surface p-6">
            <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
              Application error
            </h1>
            <p className="mt-2 text-[14px] leading-[1.5] text-text-secondary">
              KagiDrop encountered an unexpected layout failure. Retry to reload the application shell.
            </p>
            <div className="mt-6 flex flex-wrap items-center gap-3">
              <button
                type="button"
                onClick={reset}
                className="inline-flex min-h-[44px] min-w-[44px] cursor-pointer items-center justify-center rounded-[8px] border border-transparent bg-cta-primary px-4 py-2 text-[14px] font-medium leading-[1.25] text-cta-primary-ink transition-colors motion-reduce:transition-none hover:bg-cta-primary-hover md:min-w-0"
              >
                Reload application
              </button>
            </div>
          </div>
        </main>
      </body>
    </html>
  );
}

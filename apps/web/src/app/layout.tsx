import type { Metadata } from "next";
import type { ReactNode } from "react";
import { connection } from "next/server";
import { IBM_Plex_Sans, JetBrains_Mono } from "next/font/google";
import { AppProviders } from "@/components/providers/app-providers";
import { TopNav } from "@/components/shell/top-nav";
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

export const metadata: Metadata = {
  title: "KagiDrop — Atomic File Delivery on Nervos Fiber",
  description:
    "Non-custodial paid digital file delivery with verifiable previews, UDT Hold Invoices, and local WebCrypto decryption.",
};

export default async function RootLayout({
  children,
}: Readonly<{
  children: ReactNode;
}>) {
  await connection();

  return (
    <html
      lang="en"
      className={`${ibmPlexSans.variable} ${jetbrainsMono.variable}`}
    >
      <body className="min-h-screen bg-bg-canvas font-sans text-text-primary antialiased">
        <a href="#main-content" data-testid="skip-to-main" className="skip-link">
          Skip to main content
        </a>
        <AppProviders>
          <TopNav />
          <div className="pt-14">{children}</div>
        </AppProviders>
      </body>
    </html>
  );
}

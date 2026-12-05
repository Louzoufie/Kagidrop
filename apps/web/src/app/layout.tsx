import type { Metadata } from "next";
import type { ReactNode } from "react";
import "./globals.css";

export const metadata: Metadata = {
  title: "KagiDrop — Atomic File Delivery on Nervos Fiber",
  description:
    "Non-custodial paid digital file delivery with verifiable previews, UDT Hold Invoices, and local WebCrypto decryption.",
};

export default function RootLayout({
  children,
}: Readonly<{
  children: ReactNode;
}>) {
  return (
    <html lang="en">
      <body className="min-h-screen bg-[#141415] text-[#EDEDED] antialiased">
        {children}
      </body>
    </html>
  );
}

"use client";

import { useId } from "react";

export interface KagiDropLogoProps {
  size?: number;
  className?: string;
}

/**
 * Machined Kagi Seal emblem: chamfered graphite octagon, ivory `K` lock-blade,
 * and two-facet Kagi Brass diamond core strictly styled with Theme B CSS tokens.
 */
export function KagiDropLogo({ size = 24, className }: KagiDropLogoProps) {
  const safeId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const plateGradId = `${safeId}-plate`;
  const rimGradId = `${safeId}-rim`;

  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      width={size}
      height={size}
      viewBox="0 0 32 32"
      fill="none"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <defs>
        <linearGradient
          id={plateGradId}
          x1="16"
          y1="2"
          x2="16"
          y2="30"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0%" stopColor="var(--color-bg-raised)" />
          <stop offset="100%" stopColor="var(--color-bg-deep)" />
        </linearGradient>
        <linearGradient
          id={rimGradId}
          x1="8"
          y1="2"
          x2="24"
          y2="30"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0%" stopColor="var(--color-border-strong)" />
          <stop offset="100%" stopColor="var(--color-border-hairline)" />
        </linearGradient>
      </defs>

      <path
        d="M8 2 H24 L30 8 V24 L24 30 H8 L2 24 V8 Z"
        fill={`url(#${plateGradId})`}
        stroke={`url(#${rimGradId})`}
        strokeWidth="1.25"
        strokeLinejoin="miter"
      />
      <path
        d="M9.2 4.5 H22.8 L27.5 9.2 V22.8 L22.8 27.5 H9.2 L4.5 22.8 V9.2 Z"
        stroke="var(--color-border-hairline)"
        strokeWidth="0.75"
        strokeOpacity="0.45"
        fill="none"
      />
      <path
        d="M10 8.5 H12.2 V23.5 H10 L9 22.5 V9.5 Z"
        fill="var(--color-text-primary)"
      />
      <path
        d="M13.7 15.4 L20.2 8.5 H23.6 L16.6 16 L23.6 23.5 H20.2 L13.7 16.6 Z"
        fill="var(--color-text-primary)"
      />
      <path
        d="M22.3 13.3 L25 16 H19.6 Z"
        fill="var(--color-accent-brass)"
      />
      <path
        d="M19.6 16 H25 L22.3 18.7 Z"
        fill="var(--color-status-warning-border)"
      />
    </svg>
  );
}

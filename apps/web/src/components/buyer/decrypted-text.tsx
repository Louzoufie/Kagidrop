"use client";

import { useEffect, useRef, useState } from "react";
import { useReducedMotion } from "motion/react";

const SCRAMBLE_ALPHABET = "0123456789abcdef";
const REVEAL_DURATION_MS = 320;

export interface DecryptedTextProps {
  text: string;
  active: boolean;
  title?: string;
  className?: string;
  "data-testid"?: string;
}

function scrambleString(target: string, lockedCount: number, tick: number): string {
  let out = "";
  for (let i = 0; i < target.length; i += 1) {
    const ch = target[i];
    if (i < lockedCount || !/[0-9a-zA-Z]/.test(ch)) {
      out += ch;
    } else {
      const idx = (i * 7 + tick) % SCRAMBLE_ALPHABET.length;
      out += SCRAMBLE_ALPHABET[idx];
    }
  }
  return out;
}

/**
 * React Bits primitive #2 (`DESIGN.md`): single-play (`<= 350ms`) local verification reveal
 * honoring `prefers-reduced-motion` with zero looping or layout shift.
 */
export function DecryptedText({
  text,
  active,
  title,
  className,
  "data-testid": testId,
}: DecryptedTextProps) {
  const prefersReducedMotion = useReducedMotion();
  const [rendered, setRendered] = useState(text);
  const playedTextRef = useRef<string | null>(null);

  useEffect(() => {
    if (!active) {
      setRendered(text);
      return;
    }

    if (prefersReducedMotion === null) {
      setRendered(text);
      return;
    }

    if (prefersReducedMotion || playedTextRef.current === text) {
      playedTextRef.current = text;
      setRendered(text);
      return;
    }

    let rafId: number | null = null;
    let startTs: number | null = null;
    let stepTick = 0;

    const frame = (now: number) => {
      if (startTs === null) {
        startTs = now;
      }
      const elapsed = now - startTs;
      const progress = Math.min(1, elapsed / REVEAL_DURATION_MS);

      if (progress >= 1) {
        playedTextRef.current = text;
        setRendered(text);
        return;
      }

      const lockedCount = Math.floor(progress * text.length);
      stepTick += 1;
      setRendered(scrambleString(text, lockedCount, stepTick));
      rafId = window.requestAnimationFrame(frame);
    };

    rafId = window.requestAnimationFrame(frame);

    return () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
      }
    };
  }, [active, text, prefersReducedMotion]);

  return (
    <span
      title={title}
      data-testid={testId}
      aria-live="off"
      className={className}
    >
      {rendered}
    </span>
  );
}

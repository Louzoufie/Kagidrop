"use client";

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type HTMLAttributes,
  type PointerEvent,
  type ReactNode,
} from "react";
import { useReducedMotion } from "motion/react";

export type SpotlightCardSurfaceVariant = "raised" | "surface";
export type SpotlightCardBorderVariant = "hairline" | "brass";

export interface SpotlightCardProps extends HTMLAttributes<HTMLDivElement> {
  children: ReactNode;
  surfaceVariant?: SpotlightCardSurfaceVariant;
  borderVariant?: SpotlightCardBorderVariant;
  radiusClassName?: string;
}

const SURFACE_VARIANT_CLASSES: Record<SpotlightCardSurfaceVariant, string> = {
  raised: "bg-bg-raised",
  surface: "bg-bg-surface",
};

const BORDER_VARIANT_CLASSES: Record<SpotlightCardBorderVariant, string> = {
  hairline: "border-border-hairline",
  brass: "border-accent-brass",
};

/**
 * React Bits primitive #3 (`DESIGN.md`): restrained `1px` neutral hairline highlight
 * (`opacity: 0.12` via CSS tokens, zero purple/neon wash, zero layout shift) honoring
 * `prefers-reduced-motion` and keyboard `:focus-visible` parity.
 */
export function SpotlightCard({
  children,
  className,
  surfaceVariant = "raised",
  borderVariant = "hairline",
  radiusClassName = "rounded-[8px]",
  onPointerEnter,
  onPointerLeave,
  onPointerMove,
  onPointerCancel,
  onFocus,
  onBlur,
  ...props
}: SpotlightCardProps) {
  const prefersReducedMotion = useReducedMotion();
  const cardRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);
  const pendingCoordsRef = useRef<{ clientX: number; clientY: number } | null>(null);
  const [hovered, setHovered] = useState(false);
  const [focusVisibleWithin, setFocusVisibleWithin] = useState(false);
  const [hydrated, setHydrated] = useState(false);

  const allowPointerSweep = hydrated && prefersReducedMotion === false;

  const cancelPendingRaf = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    pendingCoordsRef.current = null;
  }, []);

  useEffect(() => {
    setHydrated(true);
    return cancelPendingRaf;
  }, [cancelPendingRaf]);

  function scheduleSpotlightCoords(event: PointerEvent<HTMLDivElement>) {
    if (!allowPointerSweep || !cardRef.current) {
      return;
    }
    pendingCoordsRef.current = {
      clientX: event.clientX,
      clientY: event.clientY,
    };
    if (rafRef.current !== null) {
      return;
    }
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = null;
      const coords = pendingCoordsRef.current;
      pendingCoordsRef.current = null;
      if (!coords || !cardRef.current) {
        return;
      }
      const rect = cardRef.current.getBoundingClientRect();
      const x = Math.round(coords.clientX - rect.left);
      const y = Math.round(coords.clientY - rect.top);
      cardRef.current.style.setProperty("--spotlight-x", `${x}px`);
      cardRef.current.style.setProperty("--spotlight-y", `${y}px`);
    });
  }

  const showStaticHairline =
    (hovered && !allowPointerSweep) || (!hovered && focusVisibleWithin);

  return (
    <div
      ref={cardRef}
      onPointerEnter={(event) => {
        if (event.pointerType === "mouse") {
          setHovered(true);
          scheduleSpotlightCoords(event);
        }
        onPointerEnter?.(event);
      }}
      onPointerMove={(event) => {
        if (event.pointerType === "mouse") {
          if (!hovered) {
            setHovered(true);
          }
          scheduleSpotlightCoords(event);
        }
        onPointerMove?.(event);
      }}
      onPointerLeave={(event) => {
        setHovered(false);
        cancelPendingRaf();
        onPointerLeave?.(event);
      }}
      onPointerCancel={(event) => {
        setHovered(false);
        cancelPendingRaf();
        onPointerCancel?.(event);
      }}
      onFocus={(event) => {
        const target = event.target as HTMLElement | null;
        if (target?.matches?.(":focus-visible")) {
          setFocusVisibleWithin(true);
        }
        onFocus?.(event);
      }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
          setFocusVisibleWithin(false);
        }
        onBlur?.(event);
      }}
      className={[
        "relative overflow-hidden border",
        radiusClassName,
        BORDER_VARIANT_CLASSES[borderVariant],
        SURFACE_VARIANT_CLASSES[surfaceVariant],
        className,
      ]
        .filter(Boolean)
        .join(" ")}
      {...props}
    >
      {/* Static 1px neutral highlight under reduced motion or keyboard :focus-visible */}
      <span
        aria-hidden="true"
        className="pointer-events-none absolute inset-0 rounded-[inherit] border border-text-primary transition-opacity duration-150 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none"
        style={{ opacity: showStaticHairline ? 0.12 : 0 }}
      />

      {/* Pointer-following 1px neutral hairline sweep when motion is enabled */}
      {allowPointerSweep ? (
        <span
          aria-hidden="true"
          className="pointer-events-none absolute inset-0 rounded-[inherit] transition-opacity duration-150 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none"
          style={{
            opacity: hovered ? 0.12 : 0,
            padding: "1px",
            background:
              "radial-gradient(180px circle at var(--spotlight-x, 50%) var(--spotlight-y, 50%), var(--color-text-primary), transparent 70%)",
            WebkitMask:
              "linear-gradient(var(--color-text-primary) 0 0) content-box, linear-gradient(var(--color-text-primary) 0 0)",
            WebkitMaskComposite: "xor",
            mask: "linear-gradient(var(--color-text-primary) 0 0) content-box, linear-gradient(var(--color-text-primary) 0 0)",
            maskComposite: "exclude",
          }}
        />
      ) : null}

      <div className="relative z-10 h-full">{children}</div>
    </div>
  );
}

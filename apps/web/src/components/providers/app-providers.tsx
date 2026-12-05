"use client";

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { MotionConfig } from "motion/react";

interface LiveAnnouncerContextValue {
  announce: (message: string) => void;
}

const LiveAnnouncerContext = createContext<LiveAnnouncerContextValue>({
  announce: () => {},
});

/**
 * Returns the polite screen-reader announcement helper.
 */
export function useLiveAnnouncer(): LiveAnnouncerContextValue {
  return useContext(LiveAnnouncerContext);
}

/**
 * Provides global reduced-motion preference and a single polite ARIA live region.
 */
export function AppProviders({ children }: { children: ReactNode }) {
  const [announcement, setAnnouncement] = useState("");
  const frameIdRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (frameIdRef.current !== null) {
        cancelAnimationFrame(frameIdRef.current);
      }
    };
  }, []);

  const announce = useCallback((message: string) => {
    if (frameIdRef.current !== null) {
      cancelAnimationFrame(frameIdRef.current);
    }
    setAnnouncement("");
    frameIdRef.current = requestAnimationFrame(() => {
      frameIdRef.current = null;
      setAnnouncement(message);
    });
  }, []);

  const contextValue = useMemo(() => ({ announce }), [announce]);

  return (
    <MotionConfig reducedMotion="user">
      <LiveAnnouncerContext.Provider value={contextValue}>
        {children}
        <div
          data-testid="live-announcer"
          aria-live="polite"
          aria-atomic="true"
          className="visually-hidden"
        >
          {announcement}
        </div>
      </LiveAnnouncerContext.Provider>
    </MotionConfig>
  );
}

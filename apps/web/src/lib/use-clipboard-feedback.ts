"use client";

import { useCallback, useEffect, useState } from "react";
import { copyTextToClipboard } from "./clipboard";

/**
 * Shared clipboard helper wrapping `copyTextToClipboard` with a 2.5s auto-reset copied state
 * and explicit copy failure fallback messaging.
 */
export function useClipboardFeedback() {
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState<string | null>(null);

  useEffect(() => {
    if (!copied) {
      return;
    }
    const timer = window.setTimeout(() => setCopied(false), 2500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const copy = useCallback(
    async (text: string, failureMessage: string): Promise<boolean> => {
      const didCopy = await copyTextToClipboard(text);
      if (didCopy) {
        setCopyError(null);
        setCopied(true);
        return true;
      }
      setCopyError(failureMessage);
      return false;
    },
    []
  );

  const clearCopyError = useCallback(() => {
    setCopyError(null);
  }, []);

  return { copied, copyError, copy, clearCopyError };
}

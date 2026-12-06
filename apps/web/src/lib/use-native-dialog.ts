"use client";

import { useEffect, useRef, type PointerEvent, type RefObject } from "react";

function isOutsideElementRect(
  clientX: number,
  clientY: number,
  rect: DOMRect
): boolean {
  return (
    clientX < rect.left ||
    clientX > rect.right ||
    clientY < rect.top ||
    clientY > rect.bottom
  );
}

export interface UseNativeDialogOptions {
  isOpen: boolean;
  onClose: () => void;
  triggerRef: RefObject<HTMLButtonElement | null>;
  initialFocusRef: RefObject<HTMLElement | null>;
}

/**
 * Coordinates native top-layer `<dialog showModal()>` open/close state, initial focus,
 * focus restoration to the opener, `closedby="any"` light dismiss, and Safari bounding-rect fallback.
 */
export function useNativeDialog({
  isOpen,
  onClose,
  triggerRef,
  initialFocusRef,
}: UseNativeDialogOptions) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const pointerDownOutsideRef = useRef(false);
  const wasOpenRef = useRef(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }

    if ("closedBy" in HTMLDialogElement.prototype) {
      (dialog as HTMLDialogElement & { closedBy?: string }).closedBy = "any";
    }
  }, []);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }

    let frameId: number | null = null;

    if (isOpen) {
      if (!dialog.open) {
        dialog.showModal();
      }
      wasOpenRef.current = true;
      frameId = requestAnimationFrame(() => {
        initialFocusRef.current?.focus();
      });
    } else {
      if (dialog.open) {
        dialog.close();
      }
      if (wasOpenRef.current) {
        wasOpenRef.current = false;
        if (document.activeElement !== triggerRef.current) {
          frameId = requestAnimationFrame(() => {
            if (document.activeElement !== triggerRef.current) {
              triggerRef.current?.focus();
            }
          });
        }
      }
    }

    return () => {
      if (frameId !== null) {
        cancelAnimationFrame(frameId);
      }
    };
  }, [isOpen, triggerRef, initialFocusRef]);

  function handleDialogClose() {
    if (isOpen) {
      onClose();
    }
  }

  function handlePointerDown(event: PointerEvent<HTMLDialogElement>) {
    if ("closedBy" in HTMLDialogElement.prototype) {
      return;
    }
    const dialog = dialogRef.current;
    if (!dialog || event.target !== dialog) {
      pointerDownOutsideRef.current = false;
      return;
    }
    pointerDownOutsideRef.current = isOutsideElementRect(
      event.clientX,
      event.clientY,
      dialog.getBoundingClientRect()
    );
  }

  function handlePointerUp(event: PointerEvent<HTMLDialogElement>) {
    if ("closedBy" in HTMLDialogElement.prototype) {
      return;
    }
    if (!pointerDownOutsideRef.current) {
      return;
    }
    pointerDownOutsideRef.current = false;
    const dialog = dialogRef.current;
    if (
      dialog &&
      event.target === dialog &&
      isOutsideElementRect(
        event.clientX,
        event.clientY,
        dialog.getBoundingClientRect()
      )
    ) {
      onClose();
    }
  }

  return {
    dialogRef,
    handleDialogClose,
    handlePointerDown,
    handlePointerUp,
  };
}

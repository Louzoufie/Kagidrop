"use client";

import {
  useEffect,
  useId,
  useRef,
  useState,
  type PointerEvent,
} from "react";
import { ImageOff, Maximize2, X, ZoomIn, ZoomOut } from "lucide-react";
import { SecondaryButton } from "@/components/ui/primitives";

export interface HdWatermarkModalProps {
  previewUrl: string;
  filename: string;
}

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

/**
 * Watermarked HD preview card (`<= 1920px`, zero custom CORS headers per `AD-10`)
 * paired with a single-level native `<dialog>` zoom inspector (`Fit` / `100%`).
 */
export function HdWatermarkModal({
  previewUrl,
  filename,
}: HdWatermarkModalProps) {
  const modalId = useId();
  const titleId = useId();
  const [isOpen, setIsOpen] = useState(false);
  const [zoomMode, setZoomMode] = useState<"fit" | "actual">("fit");
  const [imageError, setImageError] = useState(false);
  const [retryCount, setRetryCount] = useState(0);

  const triggerRef = useRef<HTMLButtonElement>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const pointerDownOutsideRef = useRef(false);
  const wasOpenRef = useRef(false);

  useEffect(() => {
    setImageError(false);
    setRetryCount(0);
  }, [previewUrl]);

  function handleRetryImage() {
    setImageError(false);
    setRetryCount((prev) => prev + 1);
  }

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
        closeButtonRef.current?.focus();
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
  }, [isOpen]);

  function handleOpen() {
    setZoomMode("fit");
    setIsOpen(true);
  }

  function handleClose() {
    setIsOpen(false);
  }

  function handleDialogClose() {
    if (isOpen) {
      setIsOpen(false);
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
      setIsOpen(false);
    }
  }

  const previewAlt = `Watermarked pre-payment preview of ${filename}`;

  return (
    <div className="overflow-hidden rounded-[8px] border border-border-hairline bg-bg-deep">
      <div className="relative flex aspect-[16/10] max-h-[340px] w-full items-center justify-center overflow-hidden bg-bg-deep p-3">
        {imageError ? (
          <div className="flex max-w-sm flex-col items-center gap-2 text-center">
            <ImageOff
              size={18}
              strokeWidth={1.5}
              className="text-text-muted"
              aria-hidden="true"
            />
            <p className="text-[13px] leading-[1.45] text-text-secondary">
              Watermarked preview image could not be loaded from blob storage.
            </p>
            <SecondaryButton onClick={handleRetryImage}>
              Retry preview
            </SecondaryButton>
          </div>
        ) : (
          // Standard <img> without crossOrigin or custom headers for R2 simple GET parity (AD-10).
          <img
            key={`card-${previewUrl}-${retryCount}`}
            src={previewUrl}
            alt={previewAlt}
            onError={() => setImageError(true)}
            className="max-h-full max-w-full rounded-[4px] object-contain"
          />
        )}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-hairline bg-bg-surface px-4 py-3">
        <span className="text-[12px] text-text-secondary">
          Watermarked HD preview (diagonal tiled stamp before payment)
        </span>
        <SecondaryButton
          ref={triggerRef}
          data-testid="hd-watermark-trigger"
          aria-haspopup="dialog"
          aria-expanded={isOpen}
          aria-controls={modalId}
          onClick={handleOpen}
        >
          <Maximize2 size={16} strokeWidth={1.5} aria-hidden="true" />
          <span>Inspect full preview</span>
        </SecondaryButton>
      </div>

      <dialog
        ref={dialogRef}
        id={modalId}
        data-testid="hd-watermark-modal"
        aria-labelledby={titleId}
        className="vault-dialog vault-dialog--wide"
        onClose={handleDialogClose}
        onPointerDown={handlePointerDown}
        onPointerUp={handlePointerUp}
      >
        <div className="flex flex-col bg-bg-canvas p-5 sm:p-6">
          <div className="flex flex-wrap items-start justify-between gap-3 border-b border-border-hairline pb-4">
            <div className="min-w-0 flex-1">
              <h2
                id={titleId}
                className="break-words [overflow-wrap:anywhere] text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary"
              >
                Watermarked preview: {filename}
              </h2>
              <p className="mt-1 text-[13px] leading-[1.45] text-text-secondary">
                Pre-payment raster capped at 1,920 px with diagonal tiled watermark
              </p>
            </div>

            <div className="flex shrink-0 items-center gap-2">
              <SecondaryButton
                aria-pressed={zoomMode === "actual"}
                onClick={() =>
                  setZoomMode((prev) => (prev === "fit" ? "actual" : "fit"))
                }
              >
                {zoomMode === "fit" ? (
                  <>
                    <ZoomIn size={16} strokeWidth={1.5} aria-hidden="true" />
                    <span>Zoom 100%</span>
                  </>
                ) : (
                  <>
                    <ZoomOut size={16} strokeWidth={1.5} aria-hidden="true" />
                    <span>Fit frame</span>
                  </>
                )}
              </SecondaryButton>

              <button
                ref={closeButtonRef}
                type="button"
                aria-label="Close watermarked preview"
                onClick={handleClose}
                className="inline-flex min-h-[44px] min-w-[44px] shrink-0 cursor-pointer items-center justify-center rounded-[6px] border border-border-strong bg-bg-raised text-text-primary transition-colors hover:bg-border-hairline md:min-h-[36px] md:min-w-[36px]"
              >
                <X size={16} strokeWidth={1.5} aria-hidden="true" />
              </button>
            </div>
          </div>

          <div
            tabIndex={0}
            role="region"
            aria-label="Watermarked preview canvas"
            className="mt-4 flex max-h-[62dvh] min-h-[240px] overflow-auto rounded-[8px] border border-border-hairline bg-bg-deep p-3 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus-ring"
          >
            {imageError ? (
              <div className="m-auto flex max-w-sm flex-col items-center gap-2 text-center">
                <ImageOff
                  size={18}
                  strokeWidth={1.5}
                  className="text-text-muted"
                  aria-hidden="true"
                />
                <p className="text-[13px] leading-[1.45] text-text-secondary">
                  Watermarked preview image could not be loaded.
                </p>
                <SecondaryButton onClick={handleRetryImage}>
                  Retry preview
                </SecondaryButton>
              </div>
            ) : isOpen ? (
              <img
                key={`modal-${previewUrl}-${retryCount}`}
                src={previewUrl}
                alt={previewAlt}
                onError={() => setImageError(true)}
                className={
                  zoomMode === "fit"
                    ? "m-auto max-h-[56dvh] max-w-full rounded-[4px] object-contain"
                    : "m-auto h-auto max-w-none rounded-[4px]"
                }
              />
            ) : null}
          </div>

          <div className="mt-4 flex items-center justify-between gap-3 border-t border-border-hairline pt-4">
            <span className="font-mono text-[12px] text-text-muted">
              {zoomMode === "fit" ? "View: Fit to window" : "View: 100% scale"}
            </span>
            <SecondaryButton onClick={handleClose}>Close</SecondaryButton>
          </div>
        </div>
      </dialog>
    </div>
  );
}

"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  fetchPublicDrop,
  KagiDropApiError,
  triggerDemoPay,
  type DropStatus,
  type PublicDropMetadataDto,
} from "@/lib/api-client";
import {
  verifyManifest,
  type ManifestVerificationResult,
} from "@/lib/manifest";
import {
  extractSaltFromHash,
  extractSaltFromManualInput,
} from "@/lib/salt";
import { subscribeDropEvents } from "@/lib/sse";
import { STATUS_RANK, type VaultLoadState } from "./buyer-types";

export interface UseBuyerDropSessionOptions {
  dropId: string;
  onManifestInvalidated?: () => void;
}

function isMonotonicRegression(
  prev: PublicDropMetadataDto | null,
  nextStatus: DropStatus,
  reconciledDrop?: PublicDropMetadataDto
): boolean {
  if (!prev) {
    return false;
  }
  const prevRank = STATUS_RANK[prev.status];
  const nextRank = STATUS_RANK[nextStatus];

  if (prev.status === "Settled" || prev.status === "Cancelled") {
    return nextStatus !== prev.status;
  }

  if (prev.status === "Expired" && nextStatus === "Pending") {
    const isGenuineReissue =
      Boolean(reconciledDrop) &&
      (reconciledDrop!.expires_at !== prev.expires_at ||
        reconciledDrop!.hold_invoice !== prev.hold_invoice);
    return !isGenuineReissue;
  }

  return nextRank < prevRank;
}

/**
 * Coordinates Buyer drop hydration, Ed25519 manifest verification, URL case canonicalization
 * preserving `#s`, monotonic SSE + safety reconciliation, and single-flight `demo-pay` locks.
 */
export function useBuyerDropSession({
  dropId,
  onManifestInvalidated,
}: UseBuyerDropSessionOptions) {
  const { announce } = useLiveAnnouncer();

  const [state, setState] = useState<VaultLoadState>({ phase: "loading" });
  const [retryToken, setRetryToken] = useState(0);
  const [urlHash, setUrlHash] = useState("");
  const [hashChecked, setHashChecked] = useState(false);
  const [manualSaltInput, setManualSaltInput] = useState("");
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));

  const [wasHeld, setWasHeld] = useState(false);
  const [isPaying, setIsPaying] = useState(false);
  const [payError, setPayError] = useState<string | null>(null);
  const [payNotice, setPayNotice] = useState<string | null>(null);
  const [ssePaused, setSsePaused] = useState(false);

  const mountedRef = useRef(true);
  const activeDropIdRef = useRef(dropId);
  activeDropIdRef.current = dropId;
  const dropMutationSeqRef = useRef(0);
  const payingRef = useRef(false);
  const payAbortRef = useRef<AbortController | null>(null);
  const refreshAbortRef = useRef<AbortController | null>(null);
  const prevStatusRef = useRef<DropStatus | null>(null);
  const latestDropRef = useRef<PublicDropMetadataDto | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      payAbortRef.current?.abort();
      payAbortRef.current = null;
      refreshAbortRef.current?.abort();
      refreshAbortRef.current = null;
    };
  }, []);

  useEffect(() => {
    const syncHash = () => {
      setUrlHash(window.location.hash);
      setHashChecked(true);
    };

    setManualSaltInput("");
    syncHash();
    window.addEventListener("hashchange", syncHash);
    window.addEventListener("popstate", syncHash);
    return () => {
      window.removeEventListener("hashchange", syncHash);
      window.removeEventListener("popstate", syncHash);
    };
  }, [dropId]);

  const verifyDropPayload = useCallback(
    async (dto: PublicDropMetadataDto): Promise<ManifestVerificationResult> => {
      return verifyManifest({
        manifest: dto.manifest,
        dropMeta: {
          expected_drop_id: dropId,
          drop_id: dto.drop_id,
          net_udt_base: dto.net_udt_base,
          fee_base: dto.fee_base,
          buyer_total_base: dto.buyer_total_base,
          expires_at: dto.expires_at,
        },
      });
    },
    [dropId]
  );

  useEffect(() => {
    let active = true;
    const controller = new AbortController();

    payAbortRef.current?.abort();
    payAbortRef.current = null;
    refreshAbortRef.current?.abort();
    refreshAbortRef.current = null;
    dropMutationSeqRef.current += 1;
    payingRef.current = false;
    prevStatusRef.current = null;
    latestDropRef.current = null;

    setState({ phase: "loading" });
    setWasHeld(false);
    setIsPaying(false);
    setPayError(null);
    setPayNotice(null);
    setSsePaused(false);

    async function loadAndVerify() {
      try {
        const dto = await fetchPublicDrop({
          dropId,
          signal: controller.signal,
        });
        if (!active || controller.signal.aborted) {
          return;
        }

        if (typeof window !== "undefined" && dto.drop_id !== dropId) {
          window.history.replaceState(
            null,
            "",
            `/d/${encodeURIComponent(dto.drop_id)}${window.location.hash}`
          );
        }

        const verification = await verifyDropPayload(dto);
        if (!active || controller.signal.aborted) {
          return;
        }

        latestDropRef.current = dto;
        prevStatusRef.current = dto.status;
        if (dto.status === "Held" || dto.status === "Settled") {
          setWasHeld(true);
        }
        setNowSec(Math.floor(Date.now() / 1000));
        setState({ phase: "ready", drop: dto, verification });
      } catch (err) {
        if (!active || controller.signal.aborted) {
          return;
        }
        if (err instanceof KagiDropApiError && err.status === 404) {
          setState({ phase: "not-found" });
          return;
        }
        const message =
          err instanceof KagiDropApiError
            ? err.message
            : "Unable to reach the KagiDrop server. Check your connection and retry.";
        setState({ phase: "error", message });
      }
    }

    void loadAndVerify();

    return () => {
      active = false;
      controller.abort();
    };
  }, [dropId, retryToken, verifyDropPayload]);

  const activeStatus = state.phase === "ready" ? state.drop.status : null;
  const activeExpiresAt = state.phase === "ready" ? state.drop.expires_at : null;
  useEffect(() => {
    if (
      (activeStatus !== "Pending" && activeStatus !== "Held") ||
      activeExpiresAt === null ||
      !Number.isFinite(activeExpiresAt) ||
      nowSec >= activeExpiresAt
    ) {
      return;
    }

    const remainingMs = (activeExpiresAt - nowSec) * 1000;
    const delayMs =
      remainingMs <= 30_000 ? Math.max(250, remainingMs + 250) : 30_000;

    const timer = window.setTimeout(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, delayMs);

    return () => window.clearTimeout(timer);
  }, [activeStatus, activeExpiresAt, nowSec]);

  const applyDropUpdate = useCallback(
    async ({
      status,
      preimageHex,
      drop: reconciledDrop,
    }: {
      status: DropStatus;
      preimageHex: string | null;
      drop?: PublicDropMetadataDto;
    }) => {
      const targetDropId = dropId;
      const seq = ++dropMutationSeqRef.current;

      if (!mountedRef.current || activeDropIdRef.current !== targetDropId) {
        return;
      }

      let nextVerification: ManifestVerificationResult | null = null;
      if (reconciledDrop) {
        nextVerification = await verifyDropPayload(reconciledDrop);
        if (
          !mountedRef.current ||
          activeDropIdRef.current !== targetDropId ||
          seq !== dropMutationSeqRef.current
        ) {
          return;
        }
      }

      if (nextVerification && !nextVerification.ok) {
        payAbortRef.current?.abort();
        payAbortRef.current = null;
        payingRef.current = false;
        latestDropRef.current = reconciledDrop!;
        onManifestInvalidated?.();
        setIsPaying(false);
        setPayError(null);
        setPayNotice(null);
        setState((prev) =>
          prev.phase === "ready"
            ? {
                phase: "ready",
                drop: reconciledDrop!,
                verification: nextVerification,
              }
            : prev
        );
        return;
      }

      const previousDrop = latestDropRef.current;
      if (isMonotonicRegression(previousDrop, status, reconciledDrop)) {
        return;
      }

      const previousStatus = prevStatusRef.current;
      prevStatusRef.current = status;

      if (status === "Held" || status === "Settled") {
        setWasHeld(true);
      }

      if (status !== "Pending") {
        payAbortRef.current?.abort();
        payAbortRef.current = null;
        payingRef.current = false;
        setIsPaying(false);
        setPayError(null);
        setPayNotice(null);
      }

      if (status !== previousStatus) {
        if (status === "Held") {
          announce("HTLC step 2 of 4: HTLC Locked");
        } else if (status === "Settled") {
          announce("HTLC step 3 of 4: Settled, preimage revealed");
        } else if (status === "Cancelled") {
          announce("Drop cancelled, locked UDT refunded");
        } else if (status === "Expired") {
          announce("Hold Invoice expired before settlement");
        }
      }

      const resolvedPreimage =
        status === "Settled"
          ? (preimageHex ??
            reconciledDrop?.settled_preimage_hex ??
            previousDrop?.settled_preimage_hex ??
            null)
          : (reconciledDrop?.settled_preimage_hex ??
            previousDrop?.settled_preimage_hex ??
            null);

      setState((prev) => {
        if (prev.phase !== "ready") {
          return prev;
        }
        const mergedDrop: PublicDropMetadataDto =
          reconciledDrop && nextVerification
            ? {
                ...reconciledDrop,
                status,
                settled_preimage_hex: resolvedPreimage,
              }
            : {
                ...prev.drop,
                status,
                settled_preimage_hex: resolvedPreimage,
              };
        latestDropRef.current = mergedDrop;
        return {
          phase: "ready",
          drop: mergedDrop,
          verification: nextVerification ?? prev.verification,
        };
      });
    },
    [dropId, announce, verifyDropPayload, onManifestInvalidated]
  );

  const isManifestVerified =
    state.phase === "ready" ? state.verification.ok : false;
  const awaitingSettledPreimage =
    state.phase === "ready" &&
    state.drop.status === "Settled" &&
    !state.drop.settled_preimage_hex;
  const shouldStreamSse =
    state.phase === "ready" &&
    isManifestVerified &&
    (state.drop.status === "Pending" ||
      state.drop.status === "Held" ||
      awaitingSettledPreimage);

  useEffect(() => {
    if (!shouldStreamSse) {
      setSsePaused(false);
      return;
    }

    return subscribeDropEvents({
      dropId,
      initialStatus: prevStatusRef.current ?? "Pending",
      requireSettledPreimage: true,
      onStatus: (ev) => {
        void applyDropUpdate(ev);
      },
      onConnectionChange: ({ paused }) => {
        if (mountedRef.current) {
          setSsePaused(paused);
        }
      },
      onNotFound: () => {
        if (mountedRef.current) {
          setSsePaused(false);
          setState({ phase: "not-found" });
        }
      },
    });
  }, [dropId, shouldStreamSse, applyDropUpdate]);

  // Safety reconciliation if 202 Inflight remains Pending past expected RPC + watcher interval.
  useEffect(() => {
    if (!isPaying || activeStatus !== "Pending") {
      return;
    }

    const targetDropId = dropId;
    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      void (async () => {
        try {
          const fresh = await fetchPublicDrop({
            dropId: targetDropId,
            signal: controller.signal,
          });
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeDropIdRef.current !== targetDropId
          ) {
            return;
          }
          await applyDropUpdate({
            status: fresh.status,
            preimageHex: fresh.settled_preimage_hex,
            drop: fresh,
          });
          if (
            fresh.status === "Pending" &&
            mountedRef.current &&
            activeDropIdRef.current === targetDropId &&
            prevStatusRef.current === "Pending"
          ) {
            setNowSec(Math.floor(Date.now() / 1000));
            payingRef.current = false;
            setIsPaying(false);
            setPayNotice(null);
            setPayError(
              "Demo Buyer Wallet payment did not lock within the expected window. Retry shortly."
            );
          }
        } catch (err) {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            activeDropIdRef.current !== targetDropId
          ) {
            return;
          }
          if (err instanceof KagiDropApiError && err.status === 404) {
            setState({ phase: "not-found" });
            return;
          }
          payingRef.current = false;
          setIsPaying(false);
          if (prevStatusRef.current === "Pending") {
            setPayNotice(null);
            setPayError("Unable to confirm payment status. Retry shortly.");
          }
        }
      })();
    }, 16_000);

    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [isPaying, activeStatus, dropId, applyDropUpdate]);

  const hashSalt = useMemo(() => extractSaltFromHash(urlHash), [urlHash]);
  const manualSalt = useMemo(
    () => extractSaltFromManualInput(manualSaltInput),
    [manualSaltInput]
  );
  const effectiveSalt = hashSalt.ok ? hashSalt : manualSalt;
  const showSaltGuard = hashChecked && !hashSalt.ok;

  const handleRetry = useCallback(() => {
    setRetryToken((prev) => prev + 1);
  }, []);

  const handleRefreshMetadata = useCallback(async () => {
    const targetDropId = dropId;
    refreshAbortRef.current?.abort();
    const controller = new AbortController();
    refreshAbortRef.current = controller;

    try {
      const fresh = await fetchPublicDrop({
        dropId: targetDropId,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        activeDropIdRef.current !== targetDropId
      ) {
        return;
      }
      setNowSec(Math.floor(Date.now() / 1000));
      await applyDropUpdate({
        status: fresh.status,
        preimageHex: fresh.settled_preimage_hex,
        drop: fresh,
      });
    } catch (err) {
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        activeDropIdRef.current !== targetDropId
      ) {
        return;
      }
      if (err instanceof KagiDropApiError && err.status === 404) {
        setState({ phase: "not-found" });
      }
    } finally {
      if (refreshAbortRef.current === controller) {
        refreshAbortRef.current = null;
      }
    }
  }, [dropId, applyDropUpdate]);

  const handleDemoPay = useCallback(async () => {
    if (
      state.phase !== "ready" ||
      !state.verification.ok ||
      !effectiveSalt.ok ||
      state.drop.status !== "Pending" ||
      state.drop.expires_at <= nowSec ||
      payingRef.current
    ) {
      return;
    }

    const targetDropId = dropId;
    payingRef.current = true;
    setIsPaying(true);
    setPayError(null);
    setPayNotice(null);

    payAbortRef.current?.abort();
    const controller = new AbortController();
    payAbortRef.current = controller;

    try {
      await triggerDemoPay({
        dropId: targetDropId,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        activeDropIdRef.current !== targetDropId ||
        prevStatusRef.current !== "Pending"
      ) {
        return;
      }

      setPayNotice(
        "Demo Buyer Wallet payment submitted. Watching Fiber settlement..."
      );
      announce("Demo Buyer Wallet payment submitted");
    } catch (err) {
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        activeDropIdRef.current !== targetDropId
      ) {
        return;
      }

      if (err instanceof KagiDropApiError) {
        if (err.status === 404) {
          payingRef.current = false;
          setIsPaying(false);
          setState({ phase: "not-found" });
          return;
        }
        if (err.status === 409) {
          const isAlreadyInflight = err.code === "ALREADY_INFLIGHT";
          if (prevStatusRef.current === "Pending") {
            setPayError(null);
            setPayNotice(
              isAlreadyInflight
                ? "Payment is already in flight. Reconciling live status..."
                : "Drop status updated before payment could start. Reconciling..."
            );
          }

          let keepPayLocked = false;
          try {
            const fresh = await fetchPublicDrop({
              dropId: targetDropId,
              signal: controller.signal,
            });
            if (
              !mountedRef.current ||
              controller.signal.aborted ||
              activeDropIdRef.current !== targetDropId
            ) {
              return;
            }
            setNowSec(Math.floor(Date.now() / 1000));
            await applyDropUpdate({
              status: fresh.status,
              preimageHex: fresh.settled_preimage_hex,
              drop: fresh,
            });
            if (isAlreadyInflight && fresh.status === "Pending") {
              keepPayLocked = true;
            }
          } catch {
            if (isAlreadyInflight && prevStatusRef.current === "Pending") {
              keepPayLocked = true;
            }
          } finally {
            if (
              mountedRef.current &&
              activeDropIdRef.current === targetDropId
            ) {
              payingRef.current = keepPayLocked;
              setIsPaying(keepPayLocked);
            }
          }
          return;
        }

        payingRef.current = false;
        setIsPaying(false);
        if (prevStatusRef.current === "Pending") {
          setPayNotice(null);
          setPayError(err.message);
        }
        return;
      }

      payingRef.current = false;
      setIsPaying(false);
      if (prevStatusRef.current === "Pending") {
        setPayNotice(null);
        setPayError(
          "Unable to reach KagiDrop payment endpoint. Your #s link is preserved — retry shortly."
        );
      }
    }
  }, [state, effectiveSalt.ok, nowSec, dropId, announce, applyDropUpdate]);

  return {
    state,
    nowSec,
    wasHeld,
    isPaying,
    payError,
    payNotice,
    ssePaused,
    shouldStreamSse,
    manualSaltInput,
    setManualSaltInput,
    hashSalt,
    manualSalt,
    effectiveSalt,
    showSaltGuard,
    handleRetry,
    handleRefreshMetadata,
    handleDemoPay,
    applyDropUpdate,
  };
}

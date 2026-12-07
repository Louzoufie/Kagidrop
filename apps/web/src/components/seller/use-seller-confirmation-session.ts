"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  cancelAtomicDrop,
  fetchPublicDrop,
  KagiDropApiError,
  reissueAtomicDrop,
  type PublicDropMetadataDto,
} from "@/lib/api-client";
import {
  applyPublicDropToSellerSession,
  applyReissueToSellerSession,
  canSellerCancelDrop,
  canSellerReissueDrop,
  isAbortError,
  mapCancelDropError,
  mapReissueDropError,
  resolveSellerCanReissue,
  shouldApplySellerSseUpdate,
} from "@/lib/seller-confirmation";
import {
  buildDeliveryLink,
  isValidDropStatus,
  saveSellerDropSession,
  type SellerDropSessionRecord,
} from "@/lib/seller-session";
import { subscribeDropEvents } from "@/lib/sse";
import { useClipboardFeedback } from "@/lib/use-clipboard-feedback";

export type SellerActiveAction = "cancel" | "reissue" | null;

type ReconcileMetadataResult =
  | { outcome: "aborted" }
  | { outcome: "not_found" }
  | { outcome: "synced"; dto: PublicDropMetadataDto }
  | { outcome: "error"; error: unknown };

export interface UseSellerConfirmationSessionInput {
  record: SellerDropSessionRecord;
  canReissueEnabled: boolean;
  onRecordUpdated: (nextRecord: SellerDropSessionRecord) => void;
}

/**
 * Encapsulates Seller confirmation SSE synchronization, expiry countdown/reconciliation,
 * clipboard feedback, and single-flight Cancel / Reissue lifecycle mutations.
 */
export function useSellerConfirmationSession({
  record,
  canReissueEnabled,
  onRecordUpdated,
}: UseSellerConfirmationSessionInput) {
  const { announce } = useLiveAnnouncer();
  const [origin, setOrigin] = useState("");
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const { copied, copyError, copy, clearCopyError } = useClipboardFeedback();
  const [activeAction, setActiveAction] = useState<SellerActiveAction>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [sseDisconnected, setSseDisconnected] = useState(false);
  const [notFoundNotice, setNotFoundNotice] = useState(false);
  const [perDropCanReissue, setPerDropCanReissue] = useState<boolean | null>(
    null
  );
  const [expiredSyncing, setExpiredSyncing] = useState(
    record.status === "Expired"
  );
  const [lastHeldDropId, setLastHeldDropId] = useState<string | null>(
    record.status === "Held" || record.status === "Settled"
      ? record.drop_id
      : null
  );

  const mountedRef = useRef(true);
  const latestRecordRef = useRef(record);
  latestRecordRef.current = record;
  const actionAbortRef = useRef<AbortController | null>(null);

  const actionBusy = activeAction !== null;
  const dropCanReissue = resolveSellerCanReissue(
    record.status,
    perDropCanReissue,
    canReissueEnabled
  );
  const isLocallyExpired =
    record.status === "Pending" &&
    Number.isFinite(record.expires_at) &&
    nowSec >= record.expires_at;

  useEffect(() => {
    setPerDropCanReissue(null);
    setActiveAction(null);
  }, [record.drop_id]);

  useEffect(() => {
    return () => {
      actionAbortRef.current?.abort();
      actionAbortRef.current = null;
    };
  }, [record.drop_id]);

  useEffect(() => {
    setNotFoundNotice(false);
    setActionError(null);
    clearCopyError();
    if (record.status === "Held" || record.status === "Settled") {
      setLastHeldDropId(record.drop_id);
    } else if (record.status === "Pending") {
      setLastHeldDropId((prev) => (prev === record.drop_id ? null : prev));
    }
  }, [record.drop_id, record.status, clearCopyError]);

  const wasHeld =
    record.status === "Held" ||
    record.status === "Settled" ||
    lastHeldDropId === record.drop_id;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (typeof window !== "undefined" && window.location?.origin) {
      setOrigin(window.location.origin);
    }
  }, []);

  const commitUpdatedRecord = useCallback(
    (updated: SellerDropSessionRecord, announceStatus?: string) => {
      latestRecordRef.current = updated;
      saveSellerDropSession(updated);
      onRecordUpdated(updated);
      if (announceStatus) {
        announce(announceStatus);
      }
    },
    [onRecordUpdated, announce]
  );

  const reconcileDropMetadata = useCallback(
    async (
      targetDropId: string,
      signal: AbortSignal
    ): Promise<ReconcileMetadataResult> => {
      try {
        const dto = await fetchPublicDrop({
          dropId: targetDropId,
          signal,
          surface: "seller",
        });
        if (
          !mountedRef.current ||
          signal.aborted ||
          latestRecordRef.current.drop_id !== targetDropId
        ) {
          return { outcome: "aborted" };
        }
        setPerDropCanReissue(dto.can_reissue);
        const current = latestRecordRef.current;
        if (
          dto.status !== current.status ||
          dto.hold_invoice !== current.hold_invoice ||
          dto.expires_at !== current.expires_at
        ) {
          const updated = applyPublicDropToSellerSession(current, dto);
          commitUpdatedRecord(
            updated,
            dto.status !== current.status
              ? `Atomic Drop status updated to ${dto.status}`
              : undefined
          );
        }
        return { outcome: "synced", dto };
      } catch (err) {
        if (
          !mountedRef.current ||
          signal.aborted ||
          isAbortError(err) ||
          latestRecordRef.current.drop_id !== targetDropId
        ) {
          return { outcome: "aborted" };
        }
        if (err instanceof KagiDropApiError && err.status === 404) {
          setPerDropCanReissue(false);
          setNotFoundNotice(true);
          setActionError(null);
          return { outcome: "not_found" };
        }
        return { outcome: "error", error: err };
      }
    },
    [commitUpdatedRecord]
  );

  const shouldStream =
    !notFoundNotice &&
    (record.status === "Pending" || record.status === "Held");

  useEffect(() => {
    if (!shouldStream) {
      setSseDisconnected(false);
      return;
    }
    const currentSec = Math.floor(Date.now() / 1000);
    setNowSec(currentSec);
    if (
      !Number.isFinite(record.expires_at) ||
      currentSec >= record.expires_at
    ) {
      return;
    }
    const remainingMs = (record.expires_at - currentSec) * 1000;
    const delayMs =
      remainingMs <= 30_000 ? Math.max(250, remainingMs + 250) : 30_000;
    const timer = window.setTimeout(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, delayMs);
    return () => window.clearTimeout(timer);
  }, [shouldStream, record.expires_at, nowSec]);

  // Reconcile server metadata on `"Expired"` (per-drop `can_reissue` + server-side expiry/purge)
  // and immediately after local `expires_at` elapses on `"Pending"` so Cancel locks and Expiry syncs promptly.
  useEffect(() => {
    const shouldReconcileExpiry =
      record.status === "Expired" ||
      (record.status === "Pending" && isLocallyExpired);
    if (!shouldReconcileExpiry) {
      if (record.status !== "Expired") {
        setPerDropCanReissue(null);
      }
      setExpiredSyncing(false);
      return;
    }

    if (record.status === "Expired") {
      setExpiredSyncing(true);
    }
    const controller = new AbortController();
    const targetDropId = record.drop_id;

    void (async () => {
      try {
        await reconcileDropMetadata(targetDropId, controller.signal);
      } finally {
        if (
          mountedRef.current &&
          !controller.signal.aborted &&
          latestRecordRef.current.drop_id === targetDropId
        ) {
          setExpiredSyncing(false);
        }
      }
    })();

    return () => {
      controller.abort();
    };
  }, [
    record.drop_id,
    record.status,
    isLocallyExpired,
    reconcileDropMetadata,
  ]);

  // Resilient SSE subscription wired via shared `lib/sse.ts` (`GET /api/drops/:id/events`).
  useEffect(() => {
    if (!shouldStream) {
      setSseDisconnected(false);
      return;
    }

    return subscribeDropEvents({
      dropId: record.drop_id,
      initialStatus: latestRecordRef.current.status,
      requireSettledPreimage: false,
      onStatus: ({ status: nextStatus, drop }) => {
        if (drop && typeof drop.can_reissue === "boolean") {
          setPerDropCanReissue(drop.can_reissue);
        }
        const current = latestRecordRef.current;
        if (!shouldApplySellerSseUpdate(current, nextStatus, drop)) {
          return;
        }
        setActionError(null);
        clearCopyError();
        const updated = drop
          ? applyPublicDropToSellerSession(current, drop)
          : {
              ...current,
              status: nextStatus,
            };
        commitUpdatedRecord(
          updated,
          nextStatus !== current.status
            ? `Atomic Drop status updated to ${nextStatus}`
            : undefined
        );
      },
      onConnectionChange: ({ paused }) => {
        setSseDisconnected(paused);
      },
      onNotFound: () => {
        setSseDisconnected(false);
        setActionError(null);
        clearCopyError();
        setPerDropCanReissue(false);
        setNotFoundNotice(true);
      },
    });
  }, [
    record.drop_id,
    shouldStream,
    commitUpdatedRecord,
    clearCopyError,
  ]);

  const deliveryLink = useMemo(
    () => buildDeliveryLink(origin, record.drop_id, record.salt_b64url),
    [origin, record.drop_id, record.salt_b64url]
  );

  const previewLink = useMemo(
    () => buildDeliveryLink("", record.drop_id, record.salt_b64url),
    [record.drop_id, record.salt_b64url]
  );

  const hasSellerToken = record.seller_token.trim().length > 0;
  const canCancel = canSellerCancelDrop({
    status: record.status,
    sellerToken: record.seller_token,
    actionBusy,
    notFoundNotice,
    isLocallyExpired,
  });
  const canReissue = canSellerReissueDrop({
    status: record.status,
    sellerToken: record.seller_token,
    canReissue: dropCanReissue,
    actionBusy: actionBusy || expiredSyncing,
    notFoundNotice,
  });
  const showReissueAction =
    record.status === "Expired" && dropCanReissue && hasSellerToken;
  const isTerminalClosed =
    notFoundNotice ||
    record.status === "Cancelled" ||
    record.status === "Expired";
  const cancelNoticeText = notFoundNotice
    ? null
    : record.status === "Held"
      ? "Cancel is locked while Buyer TLC settlement is in flight"
      : isLocallyExpired
        ? "Hold Invoice window elapsed — syncing final state"
        : record.status === "Pending" && !hasSellerToken
          ? "Cancel requires the original Seller browser session"
          : null;

  async function handleCopyDeliveryLink() {
    if (isTerminalClosed) {
      return;
    }
    const urlToCopy =
      origin || typeof window === "undefined"
        ? deliveryLink.fullUrl
        : buildDeliveryLink(
            window.location.origin,
            record.drop_id,
            record.salt_b64url
          ).fullUrl;

    const didCopy = await copy(
      urlToCopy,
      "Browser clipboard permission was denied. Copy the link text manually from the box above."
    );
    if (didCopy) {
      setActionError(null);
      announce("Copied delivery link");
    }
  }

  async function handleCancelDrop() {
    if (!canCancel) return;
    const targetDropId = record.drop_id;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;

    setActiveAction("cancel");
    setActionError(null);
    try {
      const res = await cancelAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }
      const nextStatus = isValidDropStatus(res.status) ? res.status : "Cancelled";
      commitUpdatedRecord(
        {
          ...latestRecordRef.current,
          status: nextStatus,
        },
        "Atomic Drop cancelled"
      );
    } catch (err) {
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        isAbortError(err) ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }

      const outcome = mapCancelDropError(err);
      if (outcome.notFound) {
        setPerDropCanReissue(false);
        setNotFoundNotice(true);
        setActionError(null);
        return;
      }

      if (outcome.shouldReconcile) {
        const synced = await reconcileDropMetadata(targetDropId, controller.signal);
        if (synced.outcome === "aborted" || synced.outcome === "not_found") {
          return;
        }
        if (synced.outcome === "synced" && synced.dto.status !== "Pending") {
          setActionError(null);
          return;
        }
      }

      setActionError(outcome.message);
    } finally {
      if (actionAbortRef.current === controller) {
        actionAbortRef.current = null;
        if (mountedRef.current) {
          setActiveAction(null);
        }
      }
    }
  }

  async function handleReissueInvoice() {
    if (!canReissue) return;
    const targetDropId = record.drop_id;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;

    setActiveAction("reissue");
    setActionError(null);
    try {
      const res = await reissueAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }
      setPerDropCanReissue(null);
      commitUpdatedRecord(
        applyReissueToSellerSession(latestRecordRef.current, res),
        "Hold Invoice regenerated"
      );
    } catch (err) {
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        isAbortError(err) ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }

      const outcome = mapReissueDropError(err);
      if (outcome.disableReissue) {
        setPerDropCanReissue(false);
      }
      if (outcome.notFound) {
        setNotFoundNotice(true);
        setActionError(null);
        return;
      }

      if (outcome.shouldReconcile) {
        const synced = await reconcileDropMetadata(targetDropId, controller.signal);
        if (synced.outcome === "aborted" || synced.outcome === "not_found") {
          return;
        }
        if (synced.outcome === "synced" && synced.dto.status !== "Expired") {
          setActionError(null);
          return;
        }
      }

      setActionError(outcome.message);
    } finally {
      if (actionAbortRef.current === controller) {
        actionAbortRef.current = null;
        if (mountedRef.current) {
          setActiveAction(null);
        }
      }
    }
  }

  return {
    nowSec,
    copied,
    copyError,
    activeAction,
    actionBusy,
    actionError,
    sseDisconnected,
    shouldStream,
    notFoundNotice,
    wasHeld,
    deliveryLink,
    previewLink,
    hasSellerToken,
    canCancel,
    canReissue,
    showReissueAction,
    isTerminalClosed,
    cancelNoticeText,
    handleCopyDeliveryLink,
    handleCancelDrop,
    handleReissueInvoice,
  };
}

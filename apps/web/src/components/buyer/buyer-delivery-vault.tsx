"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { Download, FileQuestion, Lock, RefreshCw, ShieldAlert } from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import { BlenderStateVignette } from "@/components/ui/blender-state-vignette";
import {
  PRIMARY_BUTTON_CLASSES,
  PrimaryButton,
  SECONDARY_BUTTON_CLASSES,
  SecondaryButton,
  Skeleton,
  StatusBanner,
} from "@/components/ui/primitives";
import {
  fetchPublicDrop,
  SellerApiError,
  triggerDemoPay,
  type DropStatus,
  type PublicDropMetadataDto,
} from "@/lib/api-client";
import { formatFileSize, type AcceptedFileType } from "@/lib/file-validation";
import {
  verifyManifest,
  type ManifestVerificationResult,
} from "@/lib/manifest";
import { extractSaltFromHash, parseSaltBase64Url } from "@/lib/salt";
import { subscribeDropEvents } from "@/lib/sse";
import {
  decryptAndVerifyCiphertext,
  fetchCiphertextBytes,
  triggerVerifiedDownload,
  WebCryptoError,
  type WebCryptoErrorCode,
} from "@/lib/webcrypto";
import { formatShortHash } from "@/lib/zip-filter";
import { DecryptedText } from "./decrypted-text";
import { HdWatermarkModal } from "./hd-watermark-modal";
import {
  formatBuyerExpiryLabel,
  HoldInvoiceCard,
} from "./hold-invoice-card";
import {
  HtlcProgressRail,
  type HtlcDecryptionPhase,
} from "./htlc-progress-rail";
import { ManifestDrawer } from "./manifest-drawer";
import {
  ManualOfflineDecryptDrawer,
  type ManualOfflineDecryptSuccess,
} from "./manual-offline-decrypt-drawer";
import { MissingSaltGuard } from "./missing-salt-guard";
import { TrustBadgesRow } from "./trust-badges-row";
import { ViralFooter } from "./viral-footer";
import { ZipTreeInspector } from "./zip-tree-inspector";

const MOBILE_OOM_THRESHOLD_BYTES = 52_428_800;

export interface BuyerDeliveryVaultProps {
  dropId: string;
}

type VaultLoadState =
  | { phase: "loading" }
  | { phase: "not-found" }
  | { phase: "error"; message: string }
  | {
      phase: "ready";
      drop: PublicDropMetadataDto;
      verification: ManifestVerificationResult;
    };

type DecryptState =
  | { status: "idle" }
  | { status: "decrypting" }
  | {
      status: "decrypted";
      plaintextBytes: Uint8Array<ArrayBuffer>;
      plaintextSha256: string;
      filename: string;
      fileType: AcceptedFileType;
    }
  | {
      status: "failed";
      message: string;
      code: WebCryptoErrorCode;
      source: "auto" | "manual";
    };

/**
 * Client orchestrator for `/d/[id]#s=...`:
 * - Hydrates `GET /api/drops/:id` (`no-store`) and verifies `Ed25519` + RFC 8785 JCS manifest
 * - Extracts `#s` strictly from `window.location.hash` (never transmitted to server)
 * - Streams live HTLC transitions (`Pending -> Held -> Settled / Cancelled / Expired`) via `lib/sse.ts`
 * - Executes single-flight `POST /api/drops/:id/demo-pay` (`409`/`429`/`502`/`503` guarded)
 * - Runs native `SubtleCrypto` `HKDF-SHA256` + `AES-256-GCM` + `SHA-256` gate and deferred `10s` Blob URL cleanup
 */
export function BuyerDeliveryVault({ dropId }: BuyerDeliveryVaultProps) {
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
  const [decryptRetryToken, setDecryptRetryToken] = useState(0);
  const [decryptState, setDecryptState] = useState<DecryptState>({
    status: "idle",
  });

  const mountedRef = useRef(true);
  const activeDropIdRef = useRef(dropId);
  activeDropIdRef.current = dropId;
  const dropMutationSeqRef = useRef(0);
  const payingRef = useRef(false);
  const payAbortRef = useRef<AbortController | null>(null);
  const autoDecryptAbortRef = useRef<AbortController | null>(null);
  const manualSyncAbortRef = useRef<AbortController | null>(null);
  const autoDecryptKeyRef = useRef<string | null>(null);
  const decryptStatusRef = useRef<DecryptState["status"]>("idle");
  decryptStatusRef.current = decryptState.status;
  const prevStatusRef = useRef<DropStatus | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      payAbortRef.current?.abort();
      payAbortRef.current = null;
      autoDecryptAbortRef.current?.abort();
      autoDecryptAbortRef.current = null;
      manualSyncAbortRef.current?.abort();
      manualSyncAbortRef.current = null;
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
    autoDecryptAbortRef.current?.abort();
    autoDecryptAbortRef.current = null;
    manualSyncAbortRef.current?.abort();
    manualSyncAbortRef.current = null;
    dropMutationSeqRef.current += 1;
    payingRef.current = false;
    autoDecryptKeyRef.current = null;
    decryptStatusRef.current = "idle";
    prevStatusRef.current = null;

    setState({ phase: "loading" });
    setWasHeld(false);
    setIsPaying(false);
    setPayError(null);
    setPayNotice(null);
    setSsePaused(false);
    setDecryptRetryToken(0);
    setDecryptState({ status: "idle" });

    async function loadAndVerify() {
      try {
        const dto = await fetchPublicDrop({
          dropId,
          signal: controller.signal,
        });
        if (!active || controller.signal.aborted) {
          return;
        }

        const verification = await verifyDropPayload(dto);
        if (!active || controller.signal.aborted) {
          return;
        }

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
        if (err instanceof SellerApiError && err.status === 404) {
          setState({ phase: "not-found" });
          return;
        }
        const message =
          err instanceof SellerApiError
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
        autoDecryptAbortRef.current?.abort();
        autoDecryptAbortRef.current = null;
        autoDecryptKeyRef.current = null;
        decryptStatusRef.current = "idle";
        payingRef.current = false;
        setIsPaying(false);
        setPayError(null);
        setPayNotice(null);
        setDecryptState({ status: "idle" });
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

      const previousStatus = prevStatusRef.current;
      prevStatusRef.current = status;

      if (status === "Held" || status === "Settled") {
        setWasHeld(true);
      }

      if (status !== "Pending") {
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

      setState((prev) => {
        if (prev.phase !== "ready") {
          return prev;
        }
        if (reconciledDrop && nextVerification) {
          return {
            phase: "ready",
            drop: reconciledDrop,
            verification: nextVerification,
          };
        }
        return {
          ...prev,
          drop: {
            ...prev.drop,
            status,
            settled_preimage_hex:
              status === "Settled"
                ? (preimageHex ?? prev.drop.settled_preimage_hex)
                : prev.drop.settled_preimage_hex,
          },
        };
      });
    },
    [dropId, announce, verifyDropPayload]
  );

  const isManifestVerified =
    state.phase === "ready" ? state.verification.ok : false;
  const shouldStreamSse =
    state.phase === "ready" &&
    isManifestVerified &&
    (state.drop.status === "Pending" || state.drop.status === "Held");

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
          if (err instanceof SellerApiError && err.status === 404) {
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
    () => parseSaltBase64Url(manualSaltInput.trim()),
    [manualSaltInput]
  );
  const effectiveSalt = hashSalt.ok ? hashSalt : manualSalt;
  const showSaltGuard = hashChecked && !hashSalt.ok;

  const settledPreimageHex =
    state.phase === "ready" ? state.drop.settled_preimage_hex : null;
  const activeCiphertextUrl =
    state.phase === "ready" ? state.drop.ciphertext_url : null;
  const activePlaintextSha256 =
    state.phase === "ready" ? state.drop.manifest.plaintext_sha256 : null;
  const activePlaintextSizeBytes =
    state.phase === "ready" ? state.drop.manifest.plaintext_size_bytes : null;
  const activeCiphertextSha256 =
    state.phase === "ready" ? state.drop.manifest.ciphertext_sha256 : null;
  const activeFilename =
    state.phase === "ready" ? state.drop.manifest.filename : null;
  const activeFileType =
    state.phase === "ready" ? state.drop.manifest.file_type : null;

  const runAutoDecrypt = useCallback(
    async ({
      ciphertextUrl,
      preimageHex,
      saltB64url,
      plaintextSha256,
      plaintextSizeBytes,
      ciphertextSha256,
      filename,
      fileType,
      signal,
    }: {
      ciphertextUrl: string;
      preimageHex: string;
      saltB64url: string;
      plaintextSha256: string;
      plaintextSizeBytes: number;
      ciphertextSha256: string;
      filename: string;
      fileType: AcceptedFileType;
      signal: AbortSignal;
    }) => {
      decryptStatusRef.current = "decrypting";
      setDecryptState({ status: "decrypting" });
      try {
        const ciphertextBytes = await fetchCiphertextBytes({
          ciphertextUrl,
          signal,
        });
        if (!mountedRef.current || signal.aborted) {
          return;
        }

        const result = await decryptAndVerifyCiphertext({
          ciphertextBytes,
          preimageHex,
          saltB64url,
          expectedPlaintextSha256: plaintextSha256,
          expectedPlaintextSizeBytes: plaintextSizeBytes,
          expectedCiphertextSha256: ciphertextSha256,
        });
        if (!mountedRef.current || signal.aborted) {
          return;
        }

        triggerVerifiedDownload({
          plaintextBytes: result.plaintextBytes,
          filename,
          fileType,
        });

        decryptStatusRef.current = "decrypted";
        setDecryptState({
          status: "decrypted",
          plaintextBytes: result.plaintextBytes,
          plaintextSha256: result.plaintextSha256,
          filename,
          fileType,
        });
        announce("Decryption complete, SHA-256 verified");
      } catch (err) {
        if (!mountedRef.current || signal.aborted) {
          return;
        }
        if (err instanceof DOMException && err.name === "AbortError") {
          return;
        }
        const webErr =
          err instanceof WebCryptoError
            ? err
            : new WebCryptoError(
                "decrypt-auth-failed",
                "Local WebCrypto decryption failed. Retry or use Manual Offline Decrypt."
              );
        decryptStatusRef.current = "failed";
        setDecryptState({
          status: "failed",
          message: webErr.message,
          code: webErr.code,
          source: "auto",
        });
      }
    },
    [announce]
  );

  const effectiveSaltStr = effectiveSalt.ok ? effectiveSalt.saltB64url : "";

  useEffect(() => {
    if (
      state.phase !== "ready" ||
      !isManifestVerified ||
      activeStatus !== "Settled" ||
      !settledPreimageHex ||
      !effectiveSalt.ok ||
      !activeCiphertextUrl ||
      activePlaintextSha256 === null ||
      activePlaintextSizeBytes === null ||
      activeCiphertextSha256 === null ||
      activeFilename === null ||
      activeFileType === null
    ) {
      return;
    }

    if (decryptStatusRef.current === "decrypted") {
      return;
    }

    const attemptKey = `${dropId}:${settledPreimageHex}:${effectiveSaltStr}:${decryptRetryToken}`;
    if (autoDecryptKeyRef.current === attemptKey) {
      return;
    }
    autoDecryptKeyRef.current = attemptKey;

    autoDecryptAbortRef.current?.abort();
    const controller = new AbortController();
    autoDecryptAbortRef.current = controller;

    void runAutoDecrypt({
      ciphertextUrl: activeCiphertextUrl,
      preimageHex: settledPreimageHex,
      saltB64url: effectiveSaltStr,
      plaintextSha256: activePlaintextSha256,
      plaintextSizeBytes: activePlaintextSizeBytes,
      ciphertextSha256: activeCiphertextSha256,
      filename: activeFilename,
      fileType: activeFileType,
      signal: controller.signal,
    });

    return () => {
      controller.abort();
      if (autoDecryptAbortRef.current === controller) {
        autoDecryptAbortRef.current = null;
      }
      if (
        autoDecryptKeyRef.current === attemptKey &&
        decryptStatusRef.current !== "decrypted"
      ) {
        autoDecryptKeyRef.current = null;
        decryptStatusRef.current = "idle";
        setDecryptState((prev) =>
          prev.status === "decrypting" ? { status: "idle" } : prev
        );
      }
    };
  }, [
    state.phase,
    isManifestVerified,
    activeStatus,
    settledPreimageHex,
    effectiveSalt.ok,
    effectiveSaltStr,
    activeCiphertextUrl,
    activePlaintextSha256,
    activePlaintextSizeBytes,
    activeCiphertextSha256,
    activeFilename,
    activeFileType,
    dropId,
    decryptRetryToken,
    runAutoDecrypt,
  ]);

  const handleRetry = useCallback(() => {
    setRetryToken((prev) => prev + 1);
  }, []);

  const handleRetryAutoDecrypt = useCallback(() => {
    if (
      state.phase !== "ready" ||
      !state.verification.ok ||
      state.drop.status !== "Settled" ||
      !state.drop.settled_preimage_hex ||
      !effectiveSalt.ok
    ) {
      return;
    }
    autoDecryptKeyRef.current = null;
    decryptStatusRef.current = "idle";
    setDecryptState({ status: "idle" });
    setDecryptRetryToken((prev) => prev + 1);
  }, [state, effectiveSalt.ok]);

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

      if (err instanceof SellerApiError) {
        if (err.status === 404) {
          payingRef.current = false;
          setIsPaying(false);
          setState({ phase: "not-found" });
          return;
        }
        if (err.status === 409) {
          if (prevStatusRef.current === "Pending") {
            setPayError(null);
            setPayNotice(
              err.code === "ALREADY_INFLIGHT"
                ? "Payment is already in flight. Reconciling live status..."
                : "Drop status updated before payment could start. Reconciling..."
            );
          }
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
          } catch {
            // Keep warning notice; active SSE stream continues reconciling.
          } finally {
            if (
              mountedRef.current &&
              activeDropIdRef.current === targetDropId
            ) {
              payingRef.current = false;
              setIsPaying(false);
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

  const handleManualRedownload = useCallback(() => {
    if (decryptState.status !== "decrypted") {
      return;
    }
    triggerVerifiedDownload({
      plaintextBytes: decryptState.plaintextBytes,
      filename: decryptState.filename,
      fileType: decryptState.fileType,
    });
    announce("Downloading verified file");
  }, [decryptState, announce]);

  const handleManualDecryptSuccess = useCallback(
    (result: ManualOfflineDecryptSuccess) => {
      if (state.phase !== "ready" || !state.verification.ok) {
        return;
      }
      const targetDropId = dropId;
      const { manifest } = state.drop;

      autoDecryptAbortRef.current?.abort();
      autoDecryptAbortRef.current = null;
      decryptStatusRef.current = "decrypted";
      if (state.drop.settled_preimage_hex && effectiveSaltStr) {
        autoDecryptKeyRef.current = `${targetDropId}:${state.drop.settled_preimage_hex}:${effectiveSaltStr}:${decryptRetryToken}`;
      }

      triggerVerifiedDownload({
        plaintextBytes: result.plaintextBytes,
        filename: manifest.filename,
        fileType: manifest.file_type,
      });
      setDecryptState({
        status: "decrypted",
        plaintextBytes: result.plaintextBytes,
        plaintextSha256: result.plaintextSha256,
        filename: manifest.filename,
        fileType: manifest.file_type,
      });
      announce("Decryption complete, SHA-256 verified");

      if (state.drop.status !== "Settled") {
        manualSyncAbortRef.current?.abort();
        const syncController = new AbortController();
        manualSyncAbortRef.current = syncController;

        void (async () => {
          try {
            const fresh = await fetchPublicDrop({
              dropId: targetDropId,
              signal: syncController.signal,
            });
            if (
              mountedRef.current &&
              !syncController.signal.aborted &&
              activeDropIdRef.current === targetDropId
            ) {
              await applyDropUpdate({
                status: fresh.status,
                preimageHex: fresh.settled_preimage_hex,
                drop: fresh,
              });
            }
          } catch {
            // Ignore background sync failure after verified local decryption.
          } finally {
            if (manualSyncAbortRef.current === syncController) {
              manualSyncAbortRef.current = null;
            }
          }
        })();
      }
    },
    [state, dropId, effectiveSaltStr, decryptRetryToken, announce, applyDropUpdate]
  );

  const handleManualDecryptFailure = useCallback((error: WebCryptoError) => {
    setDecryptState((prev) => {
      if (
        prev.status === "decrypted" ||
        (prev.status === "failed" && prev.source === "auto")
      ) {
        return prev;
      }
      decryptStatusRef.current = "failed";
      return {
        status: "failed",
        message: error.message,
        code: error.code,
        source: "manual",
      };
    });
  }, []);

  if (state.phase === "loading") {
    return (
      <>
        <HtlcProgressRail
          status={null}
          wasHeld={false}
          decryptionState="idle"
        />
        <main
          id="main-content"
          tabIndex={-1}
          aria-busy="true"
          className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
        >
          <h1 className="visually-hidden">Loading Atomic Drop delivery</h1>
          <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
            <Skeleton className="h-4 w-28" />
            <Skeleton className="h-7 w-72 max-w-full" />
            <Skeleton className="h-4 w-56 max-w-full" />
          </div>

          <div className="mt-6 grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
            <div className="space-y-4 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
              <Skeleton className="h-8 w-full max-w-md" />
              <Skeleton className="h-72 w-full" />
              <Skeleton className="h-11 w-full" />
            </div>
            <div className="space-y-4 bg-bg-deep p-5 sm:p-6">
              <Skeleton className="h-20 w-full" />
              <Skeleton className="h-32 w-full" />
              <Skeleton className="h-11 w-full" />
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  if (state.phase === "not-found") {
    return (
      <>
        <main
          id="main-content"
          tabIndex={-1}
          className="mx-auto max-w-[1360px] px-4 py-12 md:px-6"
        >
          <div className="max-w-xl rounded-[12px] border border-border-hairline bg-bg-surface p-6">
            <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
              <FileQuestion
                size={16}
                strokeWidth={1.5}
                className="text-accent-brass"
                aria-hidden="true"
              />
              <span className="font-mono">404 · Drop unavailable</span>
            </div>
            <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
              Drop not found or expired
            </h1>
            <p className="mt-2 text-[14px] leading-[1.5] text-text-secondary">
              Drop{" "}
              <span className="break-all font-mono text-text-primary">
                {dropId}
              </span>{" "}
              does not exist or was purged after the 7-day retention TTL.
            </p>
            <div className="mt-6 flex flex-wrap items-center gap-3">
              <Link href="/" className={PRIMARY_BUTTON_CLASSES}>
                Create a new Atomic Drop
              </Link>
              <Link href="/dashboard" className={SECONDARY_BUTTON_CLASSES}>
                Open LSP Dashboard
              </Link>
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  if (state.phase === "error") {
    return (
      <>
        <main
          id="main-content"
          tabIndex={-1}
          className="mx-auto max-w-[1360px] px-4 py-10 md:px-6"
        >
          <div className="max-w-2xl space-y-5">
            <div className="space-y-1">
              <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
                Unable to load Atomic Drop
              </h1>
              <p className="break-all font-mono text-[12px] text-text-muted">
                Drop ID: {dropId}
              </p>
            </div>

            <StatusBanner
              variant="destructive"
              role="alert"
              title="Metadata fetch failed"
            >
              <p className="text-[13px] leading-[1.45]">{state.message}</p>
            </StatusBanner>

            <div className="flex flex-wrap items-center gap-3">
              <SecondaryButton onClick={handleRetry}>
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Retry</span>
              </SecondaryButton>
              <Link href="/" className={SECONDARY_BUTTON_CLASSES}>
                Return to Seller Studio
              </Link>
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  const { drop, verification } = state;
  const manifestVerified = verification.ok;
  const { manifest } = drop;
  const isLocallyExpired =
    drop.status === "Pending" &&
    Number.isFinite(drop.expires_at) &&
    drop.expires_at <= nowSec;
  const isClosedDrop =
    drop.status === "Cancelled" ||
    drop.status === "Expired" ||
    isLocallyExpired;

  const railDecryptionPhase: HtlcDecryptionPhase =
    decryptState.status === "decrypted"
      ? "decrypted"
      : decryptState.status === "failed"
        ? "failed"
        : decryptState.status === "decrypting"
          ? "decrypting"
          : "idle";

  const effectiveRailStatus: DropStatus =
    decryptState.status === "decrypted" ? "Settled" : drop.status;

  const expiryLabel = formatBuyerExpiryLabel(
    drop.status,
    drop.expires_at,
    nowSec
  );
  const typeSummary =
    manifest.file_type === "zip"
      ? `ZIP · ${manifest.zip_entries_count} entries`
      : manifest.file_type.toUpperCase();

  const showMobileOomBanner =
    manifestVerified &&
    manifest.plaintext_size_bytes > MOBILE_OOM_THRESHOLD_BYTES &&
    !isClosedDrop &&
    decryptState.status !== "decrypted";

  const vignetteUnlocked = decryptState.status === "decrypted";
  const vignetteError = !manifestVerified || decryptState.status === "failed";

  return (
    <>
      <HtlcProgressRail
        status={effectiveRailStatus}
        wasHeld={wasHeld}
        decryptionState={railDecryptionPhase}
        isLocallyExpired={isLocallyExpired && decryptState.status !== "decrypted"}
      />
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        {/* Header Summary */}
        <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
            {manifestVerified ? (
              <Lock
                size={16}
                strokeWidth={1.5}
                className="text-accent-brass"
                aria-hidden="true"
              />
            ) : (
              <ShieldAlert
                size={18}
                strokeWidth={1.5}
                className="text-status-destructive"
                aria-hidden="true"
              />
            )}
            <span>
              {manifestVerified
                ? "Verified Atomic Drop"
                : "Attestation verification failed"}
            </span>
          </div>

          <h1 className="break-words [overflow-wrap:anywhere] text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
            {manifestVerified ? manifest.filename : "Unverified drop package"}
          </h1>

          {manifestVerified ? (
            <p className="min-w-0 break-words font-mono text-[13px] text-text-secondary">
              {formatFileSize(manifest.plaintext_size_bytes)} · {typeSummary} ·{" "}
              {expiryLabel}
            </p>
          ) : (
            <p className="min-w-0 break-all font-mono text-[12px] text-text-muted">
              Drop ID: {drop.drop_id}
            </p>
          )}
        </div>

        {!manifestVerified ? (
          <div className="mt-6">
            <StatusBanner
              variant="destructive"
              role="alert"
              title="Manifest verification failed — payment and preview blocked"
            >
              <p className="text-[13px] leading-[1.45]">
                {verification.message} Do not pay or download files from an
                unverified manifest.
              </p>
            </StatusBanner>
          </div>
        ) : null}

        <div className="mt-6 grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
          {/* Left Column: Trust Badges, Verifiable Preview, Collapsed Manifest Drawer */}
          <div className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              Pre-payment inspection
            </h2>

            {manifestVerified ? (
              <>
                <TrustBadgesRow />

                {manifest.file_type === "zip" ? (
                  <ZipTreeInspector
                    entries={manifest.zip_entries}
                    totalCount={manifest.zip_entries_count}
                  />
                ) : (
                  <HdWatermarkModal
                    previewUrl={drop.preview_url}
                    filename={manifest.filename}
                  />
                )}
              </>
            ) : (
              <div className="rounded-[8px] border border-status-destructive bg-status-destructive-subtle p-4 text-[13px] leading-[1.5] text-status-destructive-ink">
                Trust badges, preview image, and archive tree are suppressed
                because the Attestation Manifest signature or pinned key check
                failed.
              </div>
            )}

            <ManifestDrawer manifest={manifest} verification={verification} />
          </div>

          {/* Right Column: State Vignette, Salt Guard, UDT Hold Invoice & Pay, Offline Decrypt */}
          <aside
            aria-label="Settlement and payment verification"
            className="flex flex-col gap-4 bg-bg-deep p-5 sm:p-6"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              UDT Hold Invoice
            </h2>

            <BlenderStateVignette
              status={
                isLocallyExpired && decryptState.status !== "decrypted"
                  ? "Expired"
                  : effectiveRailStatus
              }
              unlocked={vignetteUnlocked}
              errorState={vignetteError}
            />

            {manifestVerified && drop.status === "Cancelled" ? (
              <StatusBanner
                variant="destructive"
                role="alert"
                title="Atomic Drop cancelled"
              >
                <p className="text-[13px] leading-[1.45]">
                  This Hold Invoice was cancelled and 100% of any locked UDT
                  remains safely in the Buyer channel.
                </p>
              </StatusBanner>
            ) : manifestVerified &&
              (drop.status === "Expired" || isLocallyExpired) &&
              decryptState.status !== "decrypted" ? (
              <StatusBanner
                variant="warning"
                role="status"
                title="Hold Invoice expired"
              >
                <p className="text-[13px] leading-[1.45]">
                  The 24-hour invoice window elapsed before settlement. Ask the
                  Seller to reissue or recreate the drop.
                </p>
              </StatusBanner>
            ) : manifestVerified &&
              drop.status === "Held" &&
              decryptState.status !== "decrypted" ? (
              <StatusBanner
                variant="warning"
                role="status"
                title="Payment locked in flight"
              >
                <p className="text-[13px] leading-[1.45]">
                  A Fiber TLC is currently held for this invoice while
                  settlement finalizes.
                </p>
              </StatusBanner>
            ) : manifestVerified &&
              drop.status === "Settled" &&
              !effectiveSalt.ok &&
              decryptState.status === "idle" ? (
              <StatusBanner
                variant="positive"
                role="status"
                title="Hold Invoice settled"
              >
                <p className="text-[13px] leading-[1.45]">
                  Preimage revealed. Paste the #s salt below or expand Manual
                  Offline Decrypt to verify and save the file.
                </p>
              </StatusBanner>
            ) : manifestVerified &&
              drop.status === "Settled" &&
              !settledPreimageHex &&
              effectiveSalt.ok &&
              decryptState.status === "idle" ? (
              <StatusBanner
                variant="warning"
                role="status"
                title="Hold Invoice settled — awaiting preimage sync"
              >
                <p className="text-[13px] leading-[1.45]">
                  Settlement succeeded, but the revealed preimage is still
                  syncing. Retry shortly or paste Preimage (K) inside Manual
                  Offline Decrypt.
                </p>
              </StatusBanner>
            ) : null}

            {manifestVerified && decryptState.status === "decrypting" ? (
              <StatusBanner
                variant="positive"
                role="status"
                title="Hold Invoice settled — decrypting locally"
              >
                <p className="text-[13px] leading-[1.45]">
                  Preimage revealed. Deriving AES-256-GCM key via WebCrypto and
                  verifying SHA-256 integrity.
                </p>
              </StatusBanner>
            ) : null}

            {manifestVerified && decryptState.status === "decrypted" ? (
              <div className="space-y-3">
                <StatusBanner
                  variant="positive"
                  role="status"
                  title="Vault Unlocked · SHA-256 Verified"
                >
                  <p className="text-[13px] leading-[1.45]">
                    Preimage K combined with #s via SubtleCrypto HKDF-SHA256.
                  </p>
                  <div className="mt-2">
                    <span
                      title={decryptState.plaintextSha256}
                      className="font-mono text-[12px] font-medium text-status-positive"
                    >
                      SHA-256:{" "}
                      <DecryptedText
                        active={true}
                        text={formatShortHash(decryptState.plaintextSha256)}
                      />{" "}
                      (Match)
                    </span>
                  </div>
                </StatusBanner>

                <PrimaryButton
                  data-testid="download-verified-btn"
                  onClick={handleManualRedownload}
                  className="w-full"
                >
                  <Download size={16} strokeWidth={1.5} aria-hidden="true" />
                  <span>Download Verified File</span>
                </PrimaryButton>
              </div>
            ) : null}

            {manifestVerified &&
            decryptState.status === "failed" &&
            decryptState.source === "auto" ? (
              <StatusBanner
                variant="destructive"
                role="alert"
                title="Decryption or integrity check failed"
              >
                <p className="text-[13px] leading-[1.45]">
                  {decryptState.message}
                </p>
                {drop.status === "Settled" &&
                drop.settled_preimage_hex &&
                effectiveSalt.ok ? (
                  <div className="mt-3">
                    <SecondaryButton onClick={handleRetryAutoDecrypt}>
                      <RefreshCw
                        size={16}
                        strokeWidth={1.5}
                        aria-hidden="true"
                      />
                      <span>Retry local decrypt</span>
                    </SecondaryButton>
                  </div>
                ) : null}
              </StatusBanner>
            ) : null}

            {ssePaused && shouldStreamSse ? (
              <StatusBanner variant="warning" role="status">
                <p className="text-[12px]">
                  Live stream paused — reconnecting...
                </p>
              </StatusBanner>
            ) : null}

            {manifestVerified &&
            showSaltGuard &&
            !isClosedDrop &&
            decryptState.status !== "decrypted" ? (
              <MissingSaltGuard
                dropId={drop.drop_id}
                filename={manifest.filename}
                dropStatus={drop.status}
                hashReason={hashSalt.ok ? "missing" : hashSalt.reason}
                manualSaltValue={manualSaltInput}
                manualSaltResult={manualSalt}
                onManualSaltChange={setManualSaltInput}
              />
            ) : null}

            {showMobileOomBanner ? (
              <StatusBanner
                data-testid="mobile-oom-banner"
                variant="warning"
                role="status"
                title={`Large file on mobile (${formatFileSize(manifest.plaintext_size_bytes)})`}
                className="md:hidden"
              >
                <p className="text-[13px] leading-[1.45]">
                  Files above <span className="font-mono">50 MB</span> may hit
                  mobile browser memory limits during WebCrypto decryption.
                  Desktop recommended.
                </p>
              </StatusBanner>
            ) : null}

            <HoldInvoiceCard
              netUdtBase={drop.net_udt_base}
              feeBase={drop.fee_base}
              buyerTotalBase={drop.buyer_total_base}
              holdInvoice={drop.hold_invoice}
              expiresAt={drop.expires_at}
              nowSec={nowSec}
              status={drop.status}
              manifestVerified={manifestVerified}
              saltValid={effectiveSalt.ok}
              isPaying={isPaying}
              onDemoPay={handleDemoPay}
              payError={payError}
              payNotice={payNotice}
            />

            <ManualOfflineDecryptDrawer
              dropId={drop.drop_id}
              manifestVerified={manifestVerified}
              ciphertextUrl={drop.ciphertext_url}
              manifest={manifest}
              settledPreimageHex={drop.settled_preimage_hex}
              activeSaltB64url={
                effectiveSalt.ok ? effectiveSalt.saltB64url : null
              }
              onDecryptSuccess={handleManualDecryptSuccess}
              onDecryptFailure={handleManualDecryptFailure}
            />

            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-hairline pt-3 text-[12px] text-text-muted">
              <span>#s fragment read client-side only</span>
              <span className="font-mono">
                {manifestVerified ? "Ed25519 verified" : "Verification failed"}
              </span>
            </div>
          </aside>
        </div>
      </main>
      <ViralFooter />
    </>
  );
}

"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  fetchPublicDrop,
  type DropStatus,
  type PublicDropMetadataDto,
} from "@/lib/api-client";
import type { AcceptedFileType } from "@/lib/file-validation";
import {
  AES_GCM_NONCE_BYTES,
  AES_GCM_TAG_BYTES,
  decryptAndVerifyCiphertext,
  fetchCiphertextBytes,
  triggerVerifiedDownload,
  WebCryptoError,
} from "@/lib/webcrypto";
import type { ManualOfflineDecryptSuccess } from "./manual-offline-decrypt-drawer";
import type { DecryptState, VaultLoadState } from "./buyer-types";

export interface UseAutoDecryptOptions {
  dropId: string;
  state: VaultLoadState;
  effectiveSaltStr: string;
  saltValid: boolean;
  applyDropUpdate: (update: {
    status: DropStatus;
    preimageHex: string | null;
    drop?: PublicDropMetadataDto;
  }) => Promise<boolean | void>;
}

/**
 * Automates WebCrypto `HKDF-SHA256` + `AES-256-GCM` decryption + `SHA-256` gate when a verified
 * drop settles and `#s` is present, while coordinating cleanly with `ManualOfflineDecryptDrawer`.
 */
export function useAutoDecrypt({
  dropId,
  state,
  effectiveSaltStr,
  saltValid,
  applyDropUpdate,
}: UseAutoDecryptOptions) {
  const { announce } = useLiveAnnouncer();

  const [decryptRetryToken, setDecryptRetryToken] = useState(0);
  const [decryptState, setDecryptState] = useState<DecryptState>({
    status: "idle",
  });

  const mountedRef = useRef(true);
  const activeDropIdRef = useRef(dropId);
  activeDropIdRef.current = dropId;
  const autoDecryptAbortRef = useRef<AbortController | null>(null);
  const manualSyncAbortRef = useRef<AbortController | null>(null);
  const autoDecryptKeyRef = useRef<string | null>(null);
  const decryptStatusRef = useRef<DecryptState["status"]>("idle");
  decryptStatusRef.current = decryptState.status;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      autoDecryptAbortRef.current?.abort();
      autoDecryptAbortRef.current = null;
      manualSyncAbortRef.current?.abort();
      manualSyncAbortRef.current = null;
    };
  }, []);

  const resetDecryptState = useCallback(() => {
    autoDecryptAbortRef.current?.abort();
    autoDecryptAbortRef.current = null;
    manualSyncAbortRef.current?.abort();
    manualSyncAbortRef.current = null;
    autoDecryptKeyRef.current = null;
    decryptStatusRef.current = "idle";
    setDecryptRetryToken(0);
    setDecryptState({ status: "idle" });
  }, []);

  useEffect(() => {
    resetDecryptState();
  }, [dropId, resetDecryptState]);

  const isManifestVerified =
    state.phase === "ready" ? state.verification.ok : false;
  const activeStatus = state.phase === "ready" ? state.drop.status : null;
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
        const expectedByteLength =
          plaintextSizeBytes + AES_GCM_NONCE_BYTES + AES_GCM_TAG_BYTES;
        const ciphertextBytes = await fetchCiphertextBytes({
          ciphertextUrl,
          signal,
          expectedByteLength,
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

  useEffect(() => {
    if (
      state.phase !== "ready" ||
      !isManifestVerified ||
      activeStatus !== "Settled" ||
      !settledPreimageHex ||
      !saltValid ||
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
    saltValid,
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

  const handleRetryAutoDecrypt = useCallback(() => {
    if (
      state.phase !== "ready" ||
      !state.verification.ok ||
      state.drop.status !== "Settled" ||
      !state.drop.settled_preimage_hex ||
      !saltValid
    ) {
      return;
    }
    autoDecryptKeyRef.current = null;
    decryptStatusRef.current = "idle";
    setDecryptState({ status: "idle" });
    setDecryptRetryToken((prev) => prev + 1);
  }, [state, saltValid]);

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
    [
      state,
      dropId,
      effectiveSaltStr,
      decryptRetryToken,
      announce,
      applyDropUpdate,
    ]
  );

  const handleManualDecryptFailure = useCallback(
    (error: WebCryptoError) => {
      if (activeStatus !== "Settled") {
        return;
      }
      setDecryptState((prev) => {
        if (
          prev.status === "decrypted" ||
          prev.status === "decrypting" ||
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
    },
    [activeStatus]
  );

  return {
    decryptState,
    resetDecryptState,
    handleRetryAutoDecrypt,
    handleManualRedownload,
    handleManualDecryptSuccess,
    handleManualDecryptFailure,
  };
}

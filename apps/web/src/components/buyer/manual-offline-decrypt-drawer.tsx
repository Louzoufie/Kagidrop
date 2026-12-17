"use client";

import {
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
} from "react";
import { ChevronDown, KeyRound, LockOpen } from "lucide-react";
import { SecondaryButton, StatusBanner } from "@/components/ui/primitives";
import type { AttestationManifest } from "@/lib/api-client";
import { parseSaltBase64Url } from "@/lib/salt";
import {
  AES_GCM_NONCE_BYTES,
  AES_GCM_TAG_BYTES,
  decryptAndVerifyCiphertext,
  fetchCiphertextBytes,
  normalizePreimageHex,
  WebCryptoError,
} from "@/lib/webcrypto";

export interface ManualOfflineDecryptSuccess {
  plaintextBytes: Uint8Array<ArrayBuffer>;
  plaintextSha256: string;
}

export interface ManualOfflineDecryptDrawerProps {
  dropId: string;
  manifestVerified: boolean;
  ciphertextUrl: string;
  manifest: AttestationManifest;
  settledPreimageHex: string | null;
  activeSaltB64url: string | null;
  onDecryptSuccess: (result: ManualOfflineDecryptSuccess) => void;
  onDecryptFailure: (error: WebCryptoError) => void;
}

/**
 * Collapsible offline recovery drawer (`FR-12`, `AD-11`, `AC #4`) allowing Buyers
 * recovering later, re-verifying locally, or settling on a self-hosted deployment
 * to decrypt with `Preimage (K)` + `#s`.
 */
export function ManualOfflineDecryptDrawer({
  dropId,
  manifestVerified,
  ciphertextUrl,
  manifest,
  settledPreimageHex,
  activeSaltB64url,
  onDecryptSuccess,
  onDecryptFailure,
}: ManualOfflineDecryptDrawerProps) {
  const toggleId = useId();
  const panelId = useId();
  const preimageId = useId();
  const preimageHintId = useId();
  const preimageErrorId = useId();
  const saltId = useId();
  const saltHintId = useId();
  const saltErrorId = useId();

  const [isOpen, setIsOpen] = useState(false);
  const [preimageInput, setPreimageInput] = useState(settledPreimageHex ?? "");
  const [saltInput, setSaltInput] = useState(activeSaltB64url ?? "");
  const [preimageError, setPreimageError] = useState<string | null>(null);
  const [saltError, setSaltError] = useState<string | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitSuccess, setSubmitSuccess] = useState(false);
  const [isDecrypting, setIsDecrypting] = useState(false);

  const preimageEditedRef = useRef(false);
  const saltEditedRef = useRef(false);
  const preimageInputRef = useRef<HTMLInputElement>(null);
  const saltInputRef = useRef<HTMLInputElement>(null);
  const decryptAbortRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      decryptAbortRef.current?.abort();
      decryptAbortRef.current = null;
    };
  }, []);

  useEffect(() => {
    decryptAbortRef.current?.abort();
    decryptAbortRef.current = null;
    preimageEditedRef.current = false;
    saltEditedRef.current = false;
    setIsOpen(false);
    setPreimageInput(settledPreimageHex ?? "");
    setSaltInput(activeSaltB64url ?? "");
    setPreimageError(null);
    setSaltError(null);
    setSubmitError(null);
    setSubmitSuccess(false);
    setIsDecrypting(false);
  }, [dropId]);

  useEffect(() => {
    if (!manifestVerified) {
      decryptAbortRef.current?.abort();
      decryptAbortRef.current = null;
      setIsDecrypting(false);
      setIsOpen(false);
    }
  }, [manifestVerified]);

  useEffect(() => {
    if (!preimageEditedRef.current && settledPreimageHex) {
      setPreimageInput(settledPreimageHex);
      setPreimageError(null);
    }
  }, [settledPreimageHex]);

  useEffect(() => {
    if (!saltEditedRef.current) {
      setSaltInput(activeSaltB64url ?? "");
      setSaltError(null);
    }
  }, [activeSaltB64url]);

  function validatePreimageField(rawValue: string): string | null {
    try {
      normalizePreimageHex(rawValue);
      return null;
    } catch (err) {
      return err instanceof WebCryptoError
        ? err.message
        : "Preimage (K) must be 64 hexadecimal characters.";
    }
  }

  function validateSaltField(rawValue: string): string | null {
    const trimmed = rawValue.trim();
    if (trimmed.length === 0) {
      return "Enter the 22-character unpadded base64url #s salt.";
    }
    const parsed = parseSaltBase64Url(trimmed);
    return parsed.ok ? null : parsed.message;
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!manifestVerified || isDecrypting) {
      return;
    }

    const nextPreimageErr = validatePreimageField(preimageInput);
    const nextSaltErr = validateSaltField(saltInput);

    setPreimageError(nextPreimageErr);
    setSaltError(nextSaltErr);
    setSubmitError(null);
    setSubmitSuccess(false);

    if (nextPreimageErr) {
      preimageInputRef.current?.focus();
      return;
    }
    if (nextSaltErr) {
      saltInputRef.current?.focus();
      return;
    }

    decryptAbortRef.current?.abort();
    const controller = new AbortController();
    decryptAbortRef.current = controller;

    setIsDecrypting(true);

    try {
      const expectedByteLength =
        manifest.plaintext_size_bytes +
        AES_GCM_NONCE_BYTES +
        AES_GCM_TAG_BYTES;
      const ciphertextBytes = await fetchCiphertextBytes({
        ciphertextUrl,
        signal: controller.signal,
        expectedByteLength,
      });
      if (!mountedRef.current || controller.signal.aborted) {
        return;
      }

      const result = await decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: preimageInput,
        saltB64url: saltInput.trim(),
        expectedPlaintextSha256: manifest.plaintext_sha256,
        expectedPlaintextSizeBytes: manifest.plaintext_size_bytes,
        expectedCiphertextSha256: manifest.ciphertext_sha256,
      });
      if (!mountedRef.current || controller.signal.aborted) {
        return;
      }

      setSubmitError(null);
      setSubmitSuccess(true);
      onDecryptSuccess({
        plaintextBytes: result.plaintextBytes,
        plaintextSha256: result.plaintextSha256,
      });
    } catch (err) {
      if (!mountedRef.current || controller.signal.aborted) {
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
              "Local WebCrypto decryption failed. Verify Preimage (K), #s salt, and network connectivity."
            );
      setSubmitError(webErr.message);
      onDecryptFailure(webErr);
    } finally {
      if (mountedRef.current && decryptAbortRef.current === controller) {
        decryptAbortRef.current = null;
        setIsDecrypting(false);
      }
    }
  }

  return (
    <div className="rounded-[8px] border border-border-strong bg-bg-surface">
      <button
        id={toggleId}
        type="button"
        data-testid="manual-decrypt-toggle"
        aria-expanded={isOpen}
        aria-controls={panelId}
        disabled={!manifestVerified}
        onClick={() => setIsOpen((prev) => !prev)}
        className="flex min-h-[44px] w-full cursor-pointer items-center justify-between gap-3 rounded-[8px] px-4 py-3 text-left text-[13px] transition-colors motion-reduce:transition-none hover:bg-bg-raised disabled:cursor-not-allowed disabled:text-text-muted disabled:hover:bg-transparent"
      >
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <KeyRound
            size={16}
            strokeWidth={1.5}
            className="shrink-0 text-accent-brass"
            aria-hidden="true"
          />
          <div className="min-w-0 flex-1">
            <span className="block font-medium text-text-primary">
              Manual Offline Decrypt
            </span>
            <span className="block text-[12px] text-text-secondary">
              {manifestVerified
                ? "Recover or re-verify locally with Preimage (K) + #s (or after settling on a self-hosted deployment)"
                : "Blocked until Attestation Manifest verifies"}
            </span>
          </div>
        </div>

        <ChevronDown
          size={16}
          strokeWidth={1.5}
          aria-hidden="true"
          className={`shrink-0 text-text-secondary transition-transform duration-200 motion-reduce:transition-none ${
            isOpen ? "rotate-180" : ""
          }`}
        />
      </button>

      <div
        id={panelId}
        hidden={!isOpen}
        className={
          isOpen
            ? "border-t border-border-hairline p-4"
            : "hidden"
        }
      >
        <form onSubmit={handleSubmit} noValidate className="space-y-4">
          <div className="flex flex-col gap-2">
            <label
              htmlFor={preimageId}
              className="text-[13px] font-medium text-text-primary"
            >
              Preimage (K)
            </label>
            <p
              id={preimageHintId}
              className="text-[12px] leading-[1.35] text-text-muted"
            >
              64-character hex secret (optional 0x prefix)
            </p>
            <input
              ref={preimageInputRef}
              id={preimageId}
              data-testid="manual-preimage-input"
              type="text"
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              enterKeyHint="next"
              value={preimageInput}
              placeholder="0x or 64-character lowercase hex"
              aria-invalid={preimageError ? "true" : "false"}
              aria-describedby={
                preimageError
                  ? `${preimageHintId} ${preimageErrorId}`
                  : preimageHintId
              }
              onChange={(event) => {
                preimageEditedRef.current = true;
                setPreimageInput(event.target.value);
                if (preimageError) {
                  setPreimageError(null);
                }
                if (submitError) {
                  setSubmitError(null);
                }
                if (submitSuccess) {
                  setSubmitSuccess(false);
                }
              }}
              onBlur={() => {
                if (preimageEditedRef.current && preimageInput.trim().length > 0) {
                  setPreimageError(validatePreimageField(preimageInput));
                }
              }}
              className={`min-h-[44px] w-full rounded-[8px] border bg-bg-deep px-3 py-2 font-mono text-[16px] text-text-primary placeholder:text-text-muted md:min-h-[40px] md:text-[13px] ${
                preimageError ? "border-status-destructive" : "border-border-strong"
              }`}
            />
            {preimageError ? (
              <p
                id={preimageErrorId}
                role="alert"
                className="text-[12px] leading-[1.4] text-status-destructive-ink"
              >
                {preimageError}
              </p>
            ) : null}
          </div>

          <div className="flex flex-col gap-2">
            <label
              htmlFor={saltId}
              className="text-[13px] font-medium text-text-primary"
            >
              #s decryption salt
            </label>
            <p
              id={saltHintId}
              className="text-[12px] leading-[1.35] text-text-muted"
            >
              22-character unpadded base64url salt
            </p>
            <input
              ref={saltInputRef}
              id={saltId}
              data-testid="manual-decrypt-salt-input"
              type="text"
              autoComplete="off"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              enterKeyHint="done"
              value={saltInput}
              placeholder="k9P2mV8xQ4rT7nB1wZ5cAA"
              aria-invalid={saltError ? "true" : "false"}
              aria-describedby={
                saltError ? `${saltHintId} ${saltErrorId}` : saltHintId
              }
              onChange={(event) => {
                saltEditedRef.current = true;
                setSaltInput(event.target.value);
                if (saltError) {
                  setSaltError(null);
                }
                if (submitError) {
                  setSubmitError(null);
                }
                if (submitSuccess) {
                  setSubmitSuccess(false);
                }
              }}
              onBlur={() => {
                if (saltEditedRef.current && saltInput.trim().length > 0) {
                  setSaltError(validateSaltField(saltInput));
                }
              }}
              className={`min-h-[44px] w-full rounded-[8px] border bg-bg-deep px-3 py-2 font-mono text-[16px] text-text-primary placeholder:text-text-muted md:min-h-[40px] md:text-[13px] ${
                saltError ? "border-status-destructive" : "border-border-strong"
              }`}
            />
            {saltError ? (
              <p
                id={saltErrorId}
                role="alert"
                className="text-[12px] leading-[1.4] text-status-destructive-ink"
              >
                {saltError}
              </p>
            ) : null}
          </div>

          {submitError ? (
            <StatusBanner
              data-testid="manual-decrypt-error"
              variant="destructive"
              role="alert"
              title="Offline decryption failed"
            >
              <p className="text-[13px] leading-[1.45]">{submitError}</p>
            </StatusBanner>
          ) : null}

          {submitSuccess ? (
            <StatusBanner
              data-testid="manual-decrypt-success"
              variant="positive"
              role="status"
              title="Decryption complete · SHA-256 verified"
            >
              <p className="text-[13px] leading-[1.45]">
                File decrypted and SHA-256 verified locally. Click Download Verified File above to save it.
              </p>
            </StatusBanner>
          ) : null}

          <SecondaryButton
            type="submit"
            data-testid="manual-decrypt-submit-btn"
            disabled={!manifestVerified || isDecrypting}
            aria-busy={isDecrypting ? "true" : undefined}
            className="w-full"
          >
            <LockOpen size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>
              {isDecrypting
                ? "Decrypting and verifying locally..."
                : "Decrypt & Verify Locally"}
            </span>
          </SecondaryButton>
        </form>
      </div>
    </div>
  );
}

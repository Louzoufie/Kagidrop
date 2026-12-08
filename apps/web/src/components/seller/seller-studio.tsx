"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { Loader2, Lock } from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  PrimaryButton,
  Skeleton,
  StatusBanner,
} from "@/components/ui/primitives";
import {
  createAtomicDrop,
  fetchDemoDrops,
  fetchPublicConfig,
  KagiDropApiError,
  type DemoDropItemDto,
  type PublicConfigDto,
} from "@/lib/api-client";
import { getDemoDropsPollDelayMs } from "@/lib/demo-drops";
import { isAbortError } from "@/lib/seller-confirmation";
import {
  ACCEPTED_TYPES_LABEL,
  DEFAULT_MAX_UPLOAD_BYTES,
  formatByteLimit,
  formatFileSize,
  validateBrowserFile,
} from "@/lib/file-validation";
import { formatUdtTwoDecimals, parseNetPriceToBase } from "@/lib/pricing";
import {
  clearActiveSellerDropPointer,
  loadActiveSellerDropSession,
  loadSellerDropSession,
  saveSellerDropSession,
  type SellerDropSessionRecord,
} from "@/lib/seller-session";
import { BlenderHeroSlot } from "./blender-assets";
import { DemoDropCards } from "./demo-drop-cards";
import { Dropzone, SelectedFileChip, type ValidatedFileState } from "./dropzone";
import { FeeLedger, NetPriceInput } from "./pricing-panel";
import { SellerConfirmation } from "./seller-confirmation";

const DEFAULT_CONFIG: PublicConfigDto = {
  max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
  rebalancer_mode: "auto",
  can_reissue_enabled: false,
  network_currency: "Fibt",
};

/**
 * Interactive Seller Drop Studio (`/`) handling adaptive config loading, magic-byte + byte-cap
 * file selection, live `ceil(1.5%)` fee calculation, single-flight upload, and confirmation hand-off.
 */
export function SellerStudio() {
  const { announce } = useLiveAnnouncer();

  const [configLoaded, setConfigLoaded] = useState(false);
  const [config, setConfig] = useState<PublicConfigDto>(DEFAULT_CONFIG);
  const [configWarning, setConfigWarning] = useState<string | null>(null);
  const [sessionNotice, setSessionNotice] = useState<string | null>(null);

  const [demoDrops, setDemoDrops] = useState<DemoDropItemDto[]>([]);
  const [demoDropsLoaded, setDemoDropsLoaded] = useState(false);
  const [demoDropsError, setDemoDropsError] = useState<string | null>(null);

  const [selectedFile, setSelectedFile] = useState<ValidatedFileState | null>(null);
  const [fileError, setFileError] = useState<string | null>(null);

  const [priceInput, setPriceInput] = useState("");
  const [priceTouched, setPriceTouched] = useState(false);

  const [isSubmitting, setIsSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);

  const [confirmedDrop, setConfirmedDrop] =
    useState<SellerDropSessionRecord | null>(null);

  const mountedRef = useRef(true);
  const submittingRef = useRef(false);
  const fileSelectSeqRef = useRef(0);
  const uploadAbortRef = useRef<AbortController | null>(null);
  const restoredSessionRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    let active = true;

    // Restore active or URL-referenced sessionStorage confirmation state immediately without waiting for /api/config.
    if (typeof window !== "undefined") {
      const params = new URLSearchParams(window.location.search);
      const queryDropId = params.get("drop");
      const restored = queryDropId
        ? loadSellerDropSession(queryDropId)
        : loadActiveSellerDropSession();
      if (restored) {
        restoredSessionRef.current = true;
        setConfirmedDrop(restored);
      } else if (queryDropId) {
        setSessionNotice(
          `Session backup for ${queryDropId} is not present in this browser tab. Re-open the original Seller tab or create a new drop below.`
        );
      }
    }

    async function loadRuntimeConfig() {
      try {
        const remoteConfig = await fetchPublicConfig();
        if (!active) return;
        setConfig(remoteConfig);
        setConfigWarning(null);
      } catch {
        if (!active) return;
        setConfigWarning(
          `Runtime configuration endpoint is unreachable; using ${formatByteLimit(
            DEFAULT_MAX_UPLOAD_BYTES
          )} local fallback cap (hosted Cut #3 deployments cap uploads at 50 MB).`
        );
      } finally {
        if (active) {
          setConfigLoaded(true);
        }
      }
    }

    void loadRuntimeConfig();
    return () => {
      active = false;
      mountedRef.current = false;
      uploadAbortRef.current?.abort();
      uploadAbortRef.current = null;
    };
  }, []);

  const hasConfirmedDrop = confirmedDrop !== null;
  useEffect(() => {
    if (hasConfirmedDrop || restoredSessionRef.current) {
      return;
    }

    let cancelled = false;
    let pausedByPageHide = false;
    let pollTimer: ReturnType<typeof setTimeout> | null = null;
    let activeController: AbortController | null = null;
    let inFlight = false;

    const clearTimer = () => {
      if (pollTimer !== null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
    };

    const scheduleNext = (delayMs: number) => {
      clearTimer();
      if (cancelled || pausedByPageHide) return;
      if (
        typeof document !== "undefined" &&
        document.visibilityState === "hidden"
      ) {
        return;
      }
      pollTimer = setTimeout(() => {
        void pollOnce();
      }, delayMs);
    };

    async function pollOnce() {
      if (cancelled || inFlight) return;
      inFlight = true;
      activeController?.abort();
      const controller = new AbortController();
      activeController = controller;

      let count = 0;
      let hadError = false;
      let retryAfterSecs: number | undefined;
      try {
        const res = await fetchDemoDrops({ signal: controller.signal });
        if (cancelled) return;
        count = res.drops.length;
        setDemoDrops(res.drops);
        setDemoDropsError(null);
      } catch (err) {
        if (cancelled || (isAbortError(err) && controller.signal.aborted)) {
          return;
        }
        hadError = true;
        if (err instanceof KagiDropApiError) {
          retryAfterSecs = err.retryAfterSecs;
          setDemoDropsError(
            `Demo drops unavailable (${err.code}). File upload remains ready.`
          );
        } else if (isAbortError(err)) {
          setDemoDropsError(
            "Demo drops request timed out. File upload remains ready."
          );
        } else {
          setDemoDropsError(
            "Demo drops endpoint is unreachable. File upload remains ready."
          );
        }
      } finally {
        inFlight = false;
        if (activeController === controller) {
          activeController = null;
        }
        if (!cancelled && !pausedByPageHide) {
          setDemoDropsLoaded(true);
          scheduleNext(getDemoDropsPollDelayMs(count, hadError, retryAfterSecs));
        }
      }
    }

    const handleVisibilityChange = () => {
      if (typeof document === "undefined" || cancelled) {
        return;
      }
      if (document.visibilityState === "hidden") {
        clearTimer();
        return;
      }
      if (document.visibilityState === "visible") {
        clearTimer();
        void pollOnce();
      }
    };

    const handlePageHide = (event: PageTransitionEvent) => {
      if (event.persisted) {
        pausedByPageHide = true;
        clearTimer();
        activeController?.abort();
        activeController = null;
        return;
      }
      stopOnUnload();
    };

    const handlePageShow = (event: PageTransitionEvent) => {
      if (!cancelled && pausedByPageHide && event.persisted) {
        pausedByPageHide = false;
        clearTimer();
        void pollOnce();
      }
    };

    const stopOnUnload = () => {
      cancelled = true;
      pausedByPageHide = false;
      clearTimer();
      activeController?.abort();
      activeController = null;
    };

    void pollOnce();
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }
    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", handlePageHide);
      window.addEventListener("pageshow", handlePageShow);
    }

    return () => {
      stopOnUnload();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", handleVisibilityChange);
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("pagehide", handlePageHide);
        window.removeEventListener("pageshow", handlePageShow);
      }
    };
  }, [hasConfirmedDrop]);

  const parsedPrice = parseNetPriceToBase(priceInput);
  const trimmedPrice = priceInput.trim();
  const hasPriceText = trimmedPrice.length > 0;
  const isTrailingDecimalEntry =
    !priceTouched && /^\d+\.$/.test(trimmedPrice);
  const showPriceError =
    !parsedPrice.ok &&
    (priceTouched || (hasPriceText && !isTrailingDecimalEntry));
  const assertivePriceError = !parsedPrice.ok && priceTouched;
  const priceErrorMessage = !parsedPrice.ok ? parsedPrice.error : undefined;

  const canCreateDrop =
    configLoaded &&
    selectedFile !== null &&
    parsedPrice.ok &&
    !isSubmitting;

  const handleFileSelected = useCallback(
    async (rawFile: File) => {
      if (submittingRef.current) return;
      const seq = ++fileSelectSeqRef.current;
      setFileError(null);
      setSubmitError(null);

      try {
        const validation = await validateBrowserFile(
          rawFile,
          config.max_upload_bytes
        );

        if (
          !mountedRef.current ||
          seq !== fileSelectSeqRef.current ||
          submittingRef.current
        ) {
          return;
        }

        if (!validation.ok) {
          setSelectedFile(null);
          setFileError(validation.message);
          return;
        }

        setSelectedFile({
          file: rawFile,
          fileType: validation.fileType,
          cleanName: validation.cleanName,
          sizeBytes: validation.sizeBytes,
        });
        announce(`Selected ${validation.cleanName}`);
      } catch {
        if (mountedRef.current && seq === fileSelectSeqRef.current) {
          setSelectedFile(null);
          setFileError(
            `Unable to read selected item. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${formatByteLimit(config.max_upload_bytes)}.`
          );
        }
      }
    },
    [config.max_upload_bytes, announce]
  );

  const handleMultiFileRejected = useCallback(() => {
    if (submittingRef.current) return;
    fileSelectSeqRef.current += 1;
    setSelectedFile(null);
    setFileError(
      `Select one deliverable file per Atomic Drop. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${formatByteLimit(config.max_upload_bytes)}.`
    );
  }, [config.max_upload_bytes]);

  function handleRemoveFile() {
    if (submittingRef.current) return;
    fileSelectSeqRef.current += 1;
    setSelectedFile(null);
    setFileError(null);
    announce("Removed selected file");
  }

  async function handleCreateDrop() {
    setPriceTouched(true);
    if (
      !selectedFile ||
      !parsedPrice.ok ||
      isSubmitting ||
      submittingRef.current
    ) {
      return;
    }

    submittingRef.current = true;
    setIsSubmitting(true);
    setSubmitError(null);
    announce("Attesting in RAM and issuing Hold Invoice");

    const controller = new AbortController();
    uploadAbortRef.current = controller;

    try {
      const response = await createAtomicDrop({
        file: selectedFile.file,
        cleanName: selectedFile.cleanName,
        netUdtBase: parsedPrice.pricing.netUdtBase,
        maxUploadBytes: config.max_upload_bytes,
        signal: controller.signal,
      });
      if (!mountedRef.current) {
        return;
      }

      const sessionRecord: SellerDropSessionRecord = {
        drop_id: response.drop_id,
        hold_invoice: response.hold_invoice,
        seller_token: response.seller_token,
        salt_b64url: response.salt_b64url,
        expires_at: response.expires_at,
        status: "Pending",
        net_udt_base: parsedPrice.pricing.netUdtBase.toString(),
        fee_base: parsedPrice.pricing.feeBase.toString(),
        buyer_total_base: parsedPrice.pricing.buyerTotalBase.toString(),
        manifest: response.manifest,
      };

      const saved = saveSellerDropSession(sessionRecord);
      setSessionNotice(
        saved
          ? null
          : "Browser sessionStorage is unavailable. Copy your delivery link before closing this tab."
      );
      setConfirmedDrop(sessionRecord);

      if (typeof window !== "undefined") {
        const nextUrl = new URL(window.location.href);
        nextUrl.searchParams.set("drop", response.drop_id);
        nextUrl.hash = "";
        window.history.replaceState(null, "", nextUrl.toString());
      }

      announce("Atomic Drop created. Copy your zero-knowledge delivery link");
    } catch (err) {
      if (!mountedRef.current) {
        return;
      }
      if (err instanceof KagiDropApiError) {
        setSubmitError(err.message);
      } else {
        setSubmitError(
          "Upload failed due to a network interruption. Your selected file and price are preserved."
        );
      }
    } finally {
      if (uploadAbortRef.current === controller) {
        uploadAbortRef.current = null;
      }
      submittingRef.current = false;
      if (mountedRef.current) {
        setIsSubmitting(false);
      }
    }
  }

  function handleRecreateDrop() {
    clearActiveSellerDropPointer();
    restoredSessionRef.current = false;
    fileSelectSeqRef.current += 1;
    setConfirmedDrop(null);
    setDemoDrops([]);
    setDemoDropsLoaded(false);
    setDemoDropsError(null);
    setSelectedFile(null);
    setFileError(null);
    setSubmitError(null);
    setSessionNotice(null);
    setPriceTouched(false);

    if (typeof window !== "undefined") {
      const nextUrl = new URL(window.location.href);
      nextUrl.searchParams.delete("drop");
      nextUrl.hash = "";
      window.history.replaceState(null, "", nextUrl.toString());
    }
  }

  if (confirmedDrop) {
    return (
      <div className="space-y-4">
        {configWarning ? (
          <StatusBanner variant="warning" role="status">
            <p className="text-[13px]">{configWarning}</p>
          </StatusBanner>
        ) : null}
        {sessionNotice ? (
          <StatusBanner variant="warning" role="status">
            <p className="text-[13px]">{sessionNotice}</p>
          </StatusBanner>
        ) : null}
        <SellerConfirmation
          record={confirmedDrop}
          canReissueEnabled={config.can_reissue_enabled}
          onRecordUpdated={setConfirmedDrop}
          onRecreateDrop={handleRecreateDrop}
        />
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {configWarning ? (
        <StatusBanner variant="warning" role="status">
          <p className="text-[13px]">{configWarning}</p>
        </StatusBanner>
      ) : null}

      {sessionNotice ? (
        <StatusBanner variant="warning" role="status">
          <p className="text-[13px]">{sessionNotice}</p>
        </StatusBanner>
      ) : null}

      <div
        data-testid="seller-studio-workbench"
        className="grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]"
      >
        {/* Left Creation Column */}
        {!configLoaded ? (
          <div
            data-testid="seller-creation-skeleton"
            aria-busy="true"
            className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              Package &amp; pricing
            </h2>
            <Skeleton className="h-44 w-full" />
            <Skeleton className="h-11 w-full" />
            <Skeleton className="h-28 w-full" />
            <Skeleton className="h-11 w-full" />
          </div>
        ) : (
          <div className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              Package &amp; pricing
            </h2>
            <Dropzone
              maxUploadBytes={config.max_upload_bytes}
              disabled={isSubmitting}
              onFileSelected={handleFileSelected}
              onMultiFileRejected={handleMultiFileRejected}
            />

            {fileError ? (
              <StatusBanner variant="destructive" role="alert">
                <p className="text-[13px]">{fileError}</p>
              </StatusBanner>
            ) : null}

            {selectedFile ? (
              <SelectedFileChip
                selected={selectedFile}
                maxUploadBytes={config.max_upload_bytes}
                disabled={isSubmitting}
                onRemove={handleRemoveFile}
              />
            ) : null}

            <NetPriceInput
              value={priceInput}
              disabled={isSubmitting}
              showError={showPriceError}
              assertiveError={assertivePriceError}
              errorMessage={priceErrorMessage}
              onChange={setPriceInput}
              onBlur={() => setPriceTouched(true)}
            />

            <FeeLedger parsed={parsedPrice} hasInput={hasPriceText} />

            {submitError ? (
              <StatusBanner variant="destructive" role="alert">
                <p className="text-[13px]">{submitError}</p>
              </StatusBanner>
            ) : null}

            <PrimaryButton
              data-testid="create-drop-btn"
              disabled={!canCreateDrop}
              aria-busy={isSubmitting ? "true" : undefined}
              onClick={handleCreateDrop}
              className="w-full"
            >
              {isSubmitting ? (
                <>
                  <Loader2
                    size={16}
                    strokeWidth={1.5}
                    className="animate-spin motion-reduce:animate-none"
                    aria-hidden="true"
                  />
                  <span>Attesting in RAM &amp; issuing Hold Invoice...</span>
                </>
              ) : (
                <>
                  <Lock size={16} strokeWidth={1.5} aria-hidden="true" />
                  <span>Create Atomic Drop</span>
                </>
              )}
            </PrimaryButton>
          </div>
        )}

        {/* Right Pre-Seeded Demo Drops & Atomic Flow Visual */}
        <aside
          aria-label="Pre-seeded demo drops and atomic delivery flow"
          className="flex flex-col gap-5 bg-bg-deep p-5 sm:p-6"
        >
          <DemoDropCards
            drops={demoDrops}
            loading={!demoDropsLoaded}
            errorMessage={demoDropsError}
          />

          <div className="flex flex-col gap-4 border-t border-border-hairline pt-5">
            {!configLoaded ? (
              <>
                <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
                  How atomic delivery works
                </h2>
                <Skeleton className="h-[348px] w-full" />
              </>
            ) : (
              <>
                <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
                  How atomic delivery works
                </h2>
                <BlenderHeroSlot
                  filename={selectedFile?.cleanName}
                  fileSizeLabel={
                    selectedFile ? formatFileSize(selectedFile.sizeBytes) : undefined
                  }
                  netUdtLabel={
                    parsedPrice.ok
                      ? formatUdtTwoDecimals(parsedPrice.pricing.netUdtBase)
                      : undefined
                  }
                  buyerTotalLabel={
                    parsedPrice.ok
                      ? formatUdtTwoDecimals(parsedPrice.pricing.buyerTotalBase)
                      : undefined
                  }
                />
              </>
            )}
          </div>
        </aside>
      </div>
    </div>
  );
}

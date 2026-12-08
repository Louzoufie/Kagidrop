/**
 * Shared resilient SSE client for `GET /api/drops/:id/events` (`FR-9`, `AD-7`).
 * Drives both Buyer `/d/[id]` (`HtlcProgressRail`) and Seller `/` (`SellerStatusRail`),
 * combining immediate status snapshot delivery, heartbeat keepalive tolerance,
 * `1s -> 2s -> 4s -> 8s -> 15s` exponential backoff, and `GET /api/drops/:id` reconciliation.
 */

import {
  fetchPublicDrop,
  isValidDropStatus,
  KagiDropApiError,
  type DropStatus,
  type FetchLike,
  type PublicDropMetadataDto,
} from "./api-client.ts";

const LOWERCASE_HEX_64_RE = /^[0-9a-f]{64}$/;
const MAX_BACKOFF_MS = 15_000;
const BASE_BACKOFF_MS = 1_000;

export interface DropSseStatusEvent {
  status: DropStatus;
  preimageHex: string | null;
  drop?: PublicDropMetadataDto;
}

export interface DropSseConnectionState {
  connected: boolean;
  paused: boolean;
  consecutiveFailures: number;
}

export interface SseEventSourceLike {
  onopen: ((ev: unknown) => void) | null;
  onerror: ((ev: unknown) => void) | null;
  addEventListener: (
    type: string,
    listener: (ev: { data?: string }) => void
  ) => void;
  close: () => void;
}

export type SseEventSourceFactory = (url: string) => SseEventSourceLike;

export interface SubscribeDropEventsOptions {
  dropId: string;
  initialStatus?: DropStatus;
  requireSettledPreimage?: boolean;
  onStatus: (event: DropSseStatusEvent) => void;
  onConnectionChange?: (state: DropSseConnectionState) => void;
  onNotFound?: () => void;
  eventSourceFactory?: SseEventSourceFactory;
  fetchImpl?: FetchLike;
  setTimeoutFn?: (
    callback: () => void,
    ms: number
  ) => ReturnType<typeof setTimeout>;
  clearTimeoutFn?: (id: ReturnType<typeof setTimeout>) => void;
}

function isCanonicalPreimageHex(value: unknown): value is string {
  return typeof value === "string" && LOWERCASE_HEX_64_RE.test(value);
}

function isTerminalForStream(
  status: DropStatus,
  preimageHex: string | null,
  requireSettledPreimage: boolean
): boolean {
  if (status === "Cancelled" || status === "Expired") {
    return true;
  }
  if (status === "Settled") {
    return !requireSettledPreimage || preimageHex !== null;
  }
  return false;
}

function resolveEventSourceFactory(
  customFactory?: SseEventSourceFactory
): SseEventSourceFactory | null {
  if (customFactory) {
    return customFactory;
  }
  if (
    typeof globalThis !== "undefined" &&
    typeof globalThis.EventSource === "function"
  ) {
    return (url) =>
      new globalThis.EventSource(url) as unknown as SseEventSourceLike;
  }
  return null;
}

/**
 * Computes capped exponential backoff (`1s -> 2s -> 4s -> 8s -> 15s` cap).
 */
export function computeSseBackoffMs(consecutiveFailures: number): number {
  const exponent = Math.min(Math.max(0, consecutiveFailures - 1), 4);
  return Math.min(MAX_BACKOFF_MS, BASE_BACKOFF_MS * 2 ** exponent);
}

function isWebKitEngine(): boolean {
  const ua = globalThis.navigator?.userAgent ?? "";
  return (
    /AppleWebKit\//i.test(ua) &&
    !/Chrome\/|Chromium\/|CriOS\/|Edg\/|OPR\/|Firefox\/|FxiOS\//i.test(ua)
  );
}

/**
 * Subscribes to live status deltas for `dropId`, returning an unmount/cleanup callback.
 */
export function subscribeDropEvents({
  dropId,
  initialStatus,
  requireSettledPreimage = true,
  onStatus,
  onConnectionChange,
  onNotFound,
  eventSourceFactory,
  fetchImpl = fetch,
  setTimeoutFn = (cb, ms) => setTimeout(cb, ms),
  clearTimeoutFn = (id) => clearTimeout(id),
}: SubscribeDropEventsOptions): () => void {
  const createEventSource = resolveEventSourceFactory(eventSourceFactory);
  if (!createEventSource || !dropId.trim()) {
    return () => {};
  }

  let closed = false;
  let pausedByPageHide = false;
  let source: SseEventSourceLike | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let pollAbort: AbortController | null = null;
  let consecutiveFailures = 0;
  let lastStatus: DropStatus | undefined = initialStatus;
  let lastPreimageHex: string | null = null;

  const notifyConnection = (connected: boolean) => {
    onConnectionChange?.({
      connected,
      paused: !connected && consecutiveFailures >= 2,
      consecutiveFailures,
    });
  };

  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      clearTimeoutFn(retryTimer);
      retryTimer = null;
    }
  };

  const stopCleanly = () => {
    closed = true;
    clearRetryTimer();
    pollAbort?.abort();
    pollAbort = null;
    source?.close();
    source = null;
    consecutiveFailures = 0;
    notifyConnection(false);
  };

  const emitStatus = (
    status: DropStatus,
    preimageHex: string | null,
    drop?: PublicDropMetadataDto
  ) => {
    if (status === lastStatus && preimageHex === lastPreimageHex && !drop) {
      return;
    }
    lastStatus = status;
    lastPreimageHex = preimageHex;
    onStatus({ status, preimageHex, drop });
  };

  const scheduleReconnect = () => {
    if (closed || pausedByPageHide) {
      return;
    }
    clearRetryTimer();
    const delayMs = computeSseBackoffMs(consecutiveFailures);
    retryTimer = setTimeoutFn(() => {
      retryTimer = null;
      connect();
    }, delayMs);
  };

  const reconcileViaFetch = async () => {
    pollAbort?.abort();
    const controller = new AbortController();
    pollAbort = controller;

    try {
      const dto = await fetchPublicDrop({
        dropId,
        signal: controller.signal,
        surface: requireSettledPreimage ? "buyer" : "seller",
        fetchImpl,
      });
      if (closed || controller.signal.aborted) {
        return;
      }

      const reconciledPreimage = isCanonicalPreimageHex(dto.settled_preimage_hex)
        ? dto.settled_preimage_hex
        : null;

      if (
        dto.status === "Settled" &&
        requireSettledPreimage &&
        reconciledPreimage === null
      ) {
        scheduleReconnect();
        return;
      }

      emitStatus(dto.status, reconciledPreimage, dto);

      if (
        isTerminalForStream(
          dto.status,
          reconciledPreimage,
          requireSettledPreimage
        )
      ) {
        stopCleanly();
        return;
      }

      scheduleReconnect();
    } catch (err) {
      if (closed || controller.signal.aborted) {
        return;
      }
      if (err instanceof KagiDropApiError && err.status === 404) {
        stopCleanly();
        onNotFound?.();
        return;
      }
      scheduleReconnect();
    }
  };

  const connect = () => {
    if (closed) {
      return;
    }
    source?.close();
    const es = createEventSource(`/api/drops/${encodeURIComponent(dropId)}/events`);
    source = es;

    es.onopen = () => {
      if (closed || source !== es) {
        return;
      }
      consecutiveFailures = 0;
      notifyConnection(true);
    };

    es.addEventListener("heartbeat", () => {
      if (closed || source !== es) {
        return;
      }
      if (consecutiveFailures !== 0) {
        consecutiveFailures = 0;
        notifyConnection(true);
      }
    });

    es.addEventListener("status", (event) => {
      if (closed || source !== es || typeof event.data !== "string") {
        return;
      }
      let parsed: { status?: unknown; preimage_hex?: unknown };
      try {
        parsed = JSON.parse(event.data) as {
          status?: unknown;
          preimage_hex?: unknown;
        };
      } catch {
        return;
      }

      if (!isValidDropStatus(parsed.status)) {
        return;
      }

      const nextStatus = parsed.status;
      const validPreimage = isCanonicalPreimageHex(parsed.preimage_hex)
        ? parsed.preimage_hex
        : null;

      // Never accept an incomplete Settled frame without reconciled preimage when preimage is required.
      if (
        nextStatus === "Settled" &&
        requireSettledPreimage &&
        validPreimage === null
      ) {
        es.close();
        source = null;
        consecutiveFailures += 1;
        notifyConnection(false);
        void reconcileViaFetch();
        return;
      }

      consecutiveFailures = 0;
      notifyConnection(true);
      emitStatus(
        nextStatus,
        nextStatus === "Settled" ? validPreimage : null
      );

      if (
        isTerminalForStream(nextStatus, validPreimage, requireSettledPreimage)
      ) {
        stopCleanly();
      }
    });

    es.onerror = () => {
      if (closed || source !== es) {
        return;
      }
      es.close();
      source = null;
      consecutiveFailures += 1;
      notifyConnection(false);
      void reconcileViaFetch();
    };
  };

  connect();

  const pauseForBfcache = () => {
    pausedByPageHide = true;
    clearRetryTimer();
    pollAbort?.abort();
    pollAbort = null;
    source?.close();
    source = null;
  };

  const stopOnUnload = () => {
    closed = true;
    pausedByPageHide = false;
    clearRetryTimer();
    pollAbort?.abort();
    pollAbort = null;
    source?.close();
    source = null;
  };

  const handlePageHide = (event?: { persisted?: boolean }) => {
    if (event?.persisted) {
      pauseForBfcache();
      return;
    }
    stopOnUnload();
  };

  const handlePageShow = (event?: { persisted?: boolean }) => {
    if (!closed && pausedByPageHide && event?.persisted) {
      pausedByPageHide = false;
      connect();
    }
  };

  const attachBeforeUnload = isWebKitEngine();

  if (
    typeof globalThis.window !== "undefined" &&
    typeof globalThis.window.addEventListener === "function"
  ) {
    globalThis.window.addEventListener("pagehide", handlePageHide);
    globalThis.window.addEventListener("pageshow", handlePageShow);
    if (attachBeforeUnload) {
      // WebKit aborts open EventSource sockets before firing `pagehide` during full navigation.
      globalThis.window.addEventListener("beforeunload", pauseForBfcache);
    }
  }

  return () => {
    stopOnUnload();
    if (
      typeof globalThis.window !== "undefined" &&
      typeof globalThis.window.removeEventListener === "function"
    ) {
      globalThis.window.removeEventListener("pagehide", handlePageHide);
      globalThis.window.removeEventListener("pageshow", handlePageShow);
      if (attachBeforeUnload) {
        globalThis.window.removeEventListener("beforeunload", pauseForBfcache);
      }
    }
  };
}

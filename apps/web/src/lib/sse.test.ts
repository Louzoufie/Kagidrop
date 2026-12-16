import test from "node:test";
import assert from "node:assert/strict";
import { KagiDropApiError, type DropStatus, type PublicDropMetadataDto } from "./api-client.ts";
import {
  subscribeDropEvents,
  type DropSseConnectionState,
  type DropSseStatusEvent,
  type SseEventSourceLike,
} from "./sse.ts";

class MockEventSource implements SseEventSourceLike {
  readonly url: string;
  onopen: ((ev: unknown) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  closed = false;
  private listeners = new Map<string, Array<(ev: { data?: string }) => void>>();

  constructor(url: string) {
    this.url = url;
  }

  addEventListener(type: string, listener: (ev: { data?: string }) => void): void {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  emitOpen(): void {
    this.onopen?.({});
  }

  emitEvent(type: string, data: string): void {
    const handlers = this.listeners.get(type) ?? [];
    for (const handler of handlers) {
      handler({ data });
    }
  }

  emitError(): void {
    this.onerror?.({});
  }

  close(): void {
    this.closed = true;
  }
}

function makePublicDropDto(
  status: DropStatus,
  settledPreimageHex: string | null = null
): PublicDropMetadataDto {
  return {
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    status,
    is_demo: true,
    hold_invoice: "fibt1example",
    preview_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/preview",
    ciphertext_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/ciphertext",
    net_udt_base: "150000000",
    fee_base: "2250000",
    buyer_total_base: "152250000",
    expires_at: 1_800_000_000,
    can_reissue: false,
    settled_preimage_hex: settledPreimageHex,
    manifest: {
      version: "1.0",
      drop_id: "kd_01JE0ABC1234567890XYZ123",
      file_type: "png",
      filename: "hero.png",
      plaintext_size_bytes: 1024,
      plaintext_sha256: "a".repeat(64),
      ciphertext_sha256: "b".repeat(64),
      preview_sha256: "c".repeat(64),
      payment_hash: "d".repeat(64),
      hash_algorithm: "sha256",
      udt_amount: "150000000",
      expiry_unix: 1_800_000_000,
      zip_entries_count: 0,
      zip_entries: [],
      worker_pubkey_ed25519: "e".repeat(64),
      worker_signature: "f".repeat(128),
    },
  };
}

async function flushMicrotasks(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 10));
}

test("subscribeDropEvents handles snapshot, Pending -> Held -> Settled with preimage_hex, ignores heartbeats, and closes cleanly", () => {
  const sources: MockEventSource[] = [];
  const receivedStatuses: DropSseStatusEvent[] = [];
  const connectionStates: DropSseConnectionState[] = [];
  const preimageHex = "ab".repeat(32);

  const unsubscribe = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    onStatus: (ev) => receivedStatuses.push(ev),
    onConnectionChange: (st) => connectionStates.push(st),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () => {
      throw new Error("Should not call fetch when stream stays healthy");
    },
  });

  assert.equal(sources.length, 1);
  assert.equal(sources[0].url, "/api/drops/kd_01JE0ABC1234567890XYZ123/events");

  sources[0].emitOpen();
  sources[0].emitEvent("status", JSON.stringify({ status: "Pending", preimage_hex: null }));
  sources[0].emitEvent("heartbeat", "{}");
  sources[0].emitEvent("status", JSON.stringify({ status: "Held", preimage_hex: null }));
  sources[0].emitEvent("heartbeat", "{}");
  sources[0].emitEvent("status", JSON.stringify({ status: "Settled", preimage_hex: preimageHex }));

  assert.deepEqual(
    receivedStatuses.map((s) => ({ status: s.status, preimageHex: s.preimageHex })),
    [
      { status: "Pending", preimageHex: null },
      { status: "Held", preimageHex: null },
      { status: "Settled", preimageHex },
    ]
  );
  assert.equal(sources[0].closed, true);
  assert.equal(connectionStates[connectionStates.length - 1]?.paused, false);

  unsubscribe();
});

test("subscribeDropEvents reconciles via fetchPublicDrop when Settled SSE frame lacks valid preimage_hex", async () => {
  const sources: MockEventSource[] = [];
  const receivedStatuses: DropSseStatusEvent[] = [];
  const settledPreimage = "cd".repeat(32);
  let fetchCalls = 0;

  const unsubscribe = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    onStatus: (ev) => receivedStatuses.push(ev),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () => {
      fetchCalls += 1;
      return new Response(
        JSON.stringify(makePublicDropDto("Settled", settledPreimage)),
        { status: 200 }
      );
    },
  });

  sources[0].emitOpen();
  sources[0].emitEvent("status", JSON.stringify({ status: "Settled", preimage_hex: null }));
  assert.equal(receivedStatuses.length, 0);

  await flushMicrotasks();
  assert.equal(fetchCalls, 1);
  assert.equal(receivedStatuses.length, 1);
  assert.equal(receivedStatuses[0].status, "Settled");
  assert.equal(receivedStatuses[0].preimageHex, settledPreimage);
  assert.equal(sources[0].closed, true);
  unsubscribe();
});

test("subscribeDropEvents reconciles missed Settled transition on onerror via fetchPublicDrop", async () => {
  const sources: MockEventSource[] = [];
  const receivedStatuses: DropSseStatusEvent[] = [];
  const preimage = "ef".repeat(32);
  let scheduledTimers = 0;

  const unsubscribe = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    initialStatus: "Pending",
    onStatus: (ev) => receivedStatuses.push(ev),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () =>
      new Response(JSON.stringify(makePublicDropDto("Settled", preimage)), {
        status: 200,
      }),
    setTimeoutFn: (fn, ms) => {
      scheduledTimers += 1;
      return setTimeout(fn, ms);
    },
  });

  sources[0].emitError();
  assert.equal(sources[0].closed, true);

  await flushMicrotasks();
  assert.equal(receivedStatuses.length, 1);
  assert.equal(receivedStatuses[0].status, "Settled");
  assert.equal(receivedStatuses[0].preimageHex, preimage);
  assert.equal(scheduledTimers, 0);
  unsubscribe();
});

test("subscribeDropEvents applies exponential backoff 1s -> 2s -> 4s -> 8s -> 15s cap and pauses stream after 2 failures", async () => {
  const sources: MockEventSource[] = [];
  const connectionStates: DropSseConnectionState[] = [];
  const delays: number[] = [];
  const pendingCallbacks: Array<() => void> = [];

  const unsubscribe = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    onStatus: () => {},
    onConnectionChange: (st) => connectionStates.push(st),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () =>
      new Response(JSON.stringify(makePublicDropDto("Pending", null)), {
        status: 200,
      }),
    setTimeoutFn: (fn, ms) => {
      delays.push(ms);
      pendingCallbacks.push(fn);
      return pendingCallbacks.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeoutFn: () => {},
  });

  for (let i = 0; i < 6; i += 1) {
    sources[i].emitError();
    await flushMicrotasks();
    pendingCallbacks[i]();
  }

  assert.deepEqual(delays, [1000, 2000, 4000, 8000, 15000, 15000]);
  assert.equal(connectionStates[0]?.paused, false);
  assert.equal(connectionStates[1]?.paused, true);
  assert.equal(connectionStates[1]?.consecutiveFailures, 2);

  // Opening the fresh 7th stream resets failure counter & paused banner
  const latest = sources[sources.length - 1];
  latest.emitOpen();
  assert.equal(connectionStates[connectionStates.length - 1]?.paused, false);
  assert.equal(connectionStates[connectionStates.length - 1]?.consecutiveFailures, 0);

  unsubscribe();
});

test("subscribeDropEvents stops cleanly on 404 and cancels timers/EventSource/fetch on unmount cleanup", async () => {
  const sources: MockEventSource[] = [];
  let notFoundCalls = 0;
  let scheduledCount = 0;

  const unsubscribe404 = subscribeDropEvents({
    dropId: "kd_missing",
    onStatus: () => {},
    onNotFound: () => {
      notFoundCalls += 1;
    },
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () =>
      new Response(
        JSON.stringify({ error: { code: "NOT_FOUND", message: "Drop not found" } }),
        { status: 404 }
      ),
    setTimeoutFn: () => {
      scheduledCount += 1;
      return 1 as unknown as ReturnType<typeof setTimeout>;
    },
  });

  sources[0].emitError();
  await flushMicrotasks();
  assert.equal(notFoundCalls, 1);
  assert.equal(scheduledCount, 0);
  unsubscribe404();

  // Unmount cleanup cancels pending timer, aborts fetch, and closes EventSource
  const sourcesCleanup: MockEventSource[] = [];
  let clearedTimerId: unknown = null;
  let observedAbort = false;

  const unsubscribeCleanup = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    onStatus: () => {},
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sourcesCleanup.push(es);
      return es;
    },
    fetchImpl: async (_url, init) => {
      init?.signal?.addEventListener("abort", () => {
        observedAbort = true;
      });
      return new Response(JSON.stringify(makePublicDropDto("Pending", null)), {
        status: 200,
      });
    },
    setTimeoutFn: () => 42 as unknown as ReturnType<typeof setTimeout>,
    clearTimeoutFn: (id) => {
      clearedTimerId = id;
    },
  });

  sourcesCleanup[0].emitError();
  await flushMicrotasks();
  unsubscribeCleanup();
  assert.equal(sourcesCleanup[0].closed, true);
  assert.equal(clearedTimerId, 42);

  // Abort during in-flight reconciliation on cleanup
  const sourcesAbort: MockEventSource[] = [];
  let rejectFetch: (err: unknown) => void = () => {};
  const unsubscribeInflight = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    onStatus: () => {
      throw new assert.AssertionError({ message: "Should not emit after unmount" });
    },
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sourcesAbort.push(es);
      return es;
    },
    fetchImpl: (_url, init) =>
      new Promise<Response>((_resolve, reject) => {
        rejectFetch = reject;
        init?.signal?.addEventListener("abort", () => {
          observedAbort = true;
        });
      }),
  });

  sourcesAbort[0].emitError();
  unsubscribeInflight();
  assert.equal(observedAbort, true);
  rejectFetch(new KagiDropApiError(500, "ABORTED", "Aborted"));
  await flushMicrotasks();
});


test("subscribeDropEvents terminates on Cancelled/Expired and supports Seller requireSettledPreimage: false", async () => {
  const sources: MockEventSource[] = [];
  const sellerEvents: DropSseStatusEvent[] = [];

  const unsubSeller = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890SELLER",
    requireSettledPreimage: false,
    onStatus: (ev) => sellerEvents.push(ev),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
  });

  sources[0].emitOpen();
  sources[0].emitEvent("status", JSON.stringify({ status: "Settled", preimage_hex: null }));
  assert.equal(sellerEvents.length, 1);
  assert.equal(sellerEvents[0].status, "Settled");
  assert.equal(sources[0].closed, true);
  unsubSeller();

  const buyerSources: MockEventSource[] = [];
  const buyerEvents: DropSseStatusEvent[] = [];
  const unsubCancel = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890CANCEL",
    onStatus: (ev) => buyerEvents.push(ev),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      buyerSources.push(es);
      return es;
    },
  });

  buyerSources[0].emitOpen();
  buyerSources[0].emitEvent("status", JSON.stringify({ status: "Cancelled", preimage_hex: null }));
  assert.equal(buyerEvents.length, 1);
  assert.equal(buyerEvents[0].status, "Cancelled");
  assert.equal(buyerSources[0].closed, true);
  unsubCancel();
});

test("subscribeDropEvents recovers after transient reconcileViaFetch 503/network failures, ignores malformed status, resets on heartbeat, and withholds incomplete Settled", async () => {
  const sources: MockEventSource[] = [];
  const receivedStatuses: DropSseStatusEvent[] = [];
  const connectionStates: DropSseConnectionState[] = [];
  const scheduledCallbacks: Array<() => void> = [];
  const settledPreimage = "12".repeat(32);
  let fetchStep = 0;

  const unsubscribe = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890RETRY",
    initialStatus: "Pending",
    requireSettledPreimage: true,
    onStatus: (ev) => receivedStatuses.push(ev),
    onConnectionChange: (st) => connectionStates.push(st),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () => {
      fetchStep += 1;
      if (fetchStep === 1) {
        return new Response("Unavailable", { status: 503 });
      }
      if (fetchStep === 2) {
        throw new TypeError("network reset");
      }
      if (fetchStep === 3) {
        return new Response(JSON.stringify(makePublicDropDto("Settled", null)), {
          status: 200,
        });
      }
      return new Response(
        JSON.stringify(makePublicDropDto("Settled", settledPreimage)),
        { status: 200 }
      );
    },
    setTimeoutFn: (fn) => {
      scheduledCallbacks.push(fn);
      return scheduledCallbacks.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeoutFn: () => {},
  });

  // Malformed status payloads are ignored cleanly
  sources[0].emitOpen();
  sources[0].emitEvent("status", "{not-json");
  sources[0].emitEvent("status", JSON.stringify({ status: "UnknownStatus", preimage_hex: null }));
  assert.equal(receivedStatuses.length, 0);

  // Failure 1 -> 503 during reconcileViaFetch still schedules reconnect
  sources[0].emitError();
  await flushMicrotasks();
  assert.equal(scheduledCallbacks.length, 1);
  scheduledCallbacks[0]();

  // Failure 2 -> network throw during reconcileViaFetch pauses stream & still schedules reconnect
  sources[1].emitError();
  await flushMicrotasks();
  assert.equal(connectionStates[connectionStates.length - 1]?.paused, true);
  assert.equal(scheduledCallbacks.length, 2);
  scheduledCallbacks[1]();

  // Heartbeat resets consecutiveFailures and paused notice
  sources[2].emitEvent("heartbeat", "{}");
  assert.equal(connectionStates[connectionStates.length - 1]?.paused, false);
  assert.equal(connectionStates[connectionStates.length - 1]?.consecutiveFailures, 0);

  // Failure 3 -> reconcileViaFetch returns Settled without preimage_hex: must NOT emit or stop reconnecting
  sources[2].emitError();
  await flushMicrotasks();
  assert.equal(receivedStatuses.length, 0);
  assert.equal(scheduledCallbacks.length, 3);
  scheduledCallbacks[2]();

  // Failure 4 -> reconcileViaFetch returns Settled with preimage_hex: emits and stops cleanly
  sources[3].emitError();
  await flushMicrotasks();
  assert.equal(receivedStatuses.length, 1);
  assert.equal(receivedStatuses[0].status, "Settled");
  assert.equal(receivedStatuses[0].preimageHex, settledPreimage);
  unsubscribe();
});

test("subscribeDropEvents Seller mode (requireSettledPreimage: false) reconciles Settled even with null settled_preimage_hex", async () => {
  const sources: MockEventSource[] = [];
  const sellerEvents: DropSseStatusEvent[] = [];

  const unsub = subscribeDropEvents({
    dropId: "kd_01JE0ABC1234567890SELLNULL",
    initialStatus: "Pending",
    requireSettledPreimage: false,
    onStatus: (ev) => sellerEvents.push(ev),
    eventSourceFactory: (url) => {
      const es = new MockEventSource(url);
      sources.push(es);
      return es;
    },
    fetchImpl: async () =>
      new Response(JSON.stringify(makePublicDropDto("Settled", null)), {
        status: 200,
      }),
    setTimeoutFn: () => 1 as unknown as ReturnType<typeof setTimeout>,
    clearTimeoutFn: () => {},
  });

  sources[0].emitOpen();
  sources[0].emitError();
  await flushMicrotasks();

  assert.equal(sellerEvents.length, 1);
  assert.equal(sellerEvents[0].status, "Settled");
  assert.equal(sellerEvents[0].preimageHex, null);
  assert.equal(sources[0].closed, true);
  unsub();
});

test("subscribeDropEvents pauses cleanly on bfcache pagehide, resumes on pageshow, and closes permanently on non-persisted pagehide", () => {
  const listeners = new Map<string, Set<(ev: { persisted?: boolean }) => void>>();
  const previousWindow = globalThis.window;
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      addEventListener(type: string, cb: (ev: { persisted?: boolean }) => void) {
        let set = listeners.get(type);
        if (!set) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(cb);
      },
      removeEventListener(type: string, cb: (ev: { persisted?: boolean }) => void) {
        listeners.get(type)?.delete(cb);
      },
    },
  });

  const sources: MockEventSource[] = [];
  let unsub: (() => void) | null = null;
  try {
    unsub = subscribeDropEvents({
      dropId: "kd_01JE0ABC1234567890PAGEHIDE",
      onStatus: () => {},
      eventSourceFactory: (url) => {
        const es = new MockEventSource(url);
        sources.push(es);
        return es;
      },
    });

    assert.equal(sources.length, 1);
    assert.equal(sources[0].closed, false);
    assert.equal(listeners.has("beforeunload"), false);

    for (const cb of listeners.get("pagehide") ?? []) {
      cb({ persisted: true });
    }
    assert.equal(sources[0].closed, true);

    for (const cb of listeners.get("pageshow") ?? []) {
      cb({ persisted: true });
    }
    assert.equal(sources.length, 2);
    assert.equal(sources[1].closed, false);

    for (const cb of listeners.get("pagehide") ?? []) {
      cb({ persisted: false });
    }
    assert.equal(sources[1].closed, true);

    for (const cb of listeners.get("pageshow") ?? []) {
      cb({ persisted: true });
    }
    assert.equal(sources.length, 2);
  } finally {
    unsub?.();
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: previousWindow,
    });
  }
});

test("subscribeDropEvents attaches beforeunload pause only on WebKit engines without breaking pageshow restore", () => {
  const listeners = new Map<string, Set<(ev: { persisted?: boolean }) => void>>();
  const prevWindow = globalThis.window;
  const prevNavigatorDesc = Object.getOwnPropertyDescriptor(globalThis, "navigator");

  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      addEventListener(type: string, cb: (ev: { persisted?: boolean }) => void) {
        let set = listeners.get(type);
        if (!set) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(cb);
      },
      removeEventListener(type: string, cb: (ev: { persisted?: boolean }) => void) {
        listeners.get(type)?.delete(cb);
      },
    },
  });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      userAgent:
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15",
    },
  });

  const sources: MockEventSource[] = [];
  let unsub: (() => void) | null = null;
  try {
    unsub = subscribeDropEvents({
      dropId: "kd_01JE0ABC1234567890WEBKIT",
      onStatus: () => {},
      eventSourceFactory: (url) => {
        const es = new MockEventSource(url);
        sources.push(es);
        return es;
      },
    });

    assert.equal(listeners.has("beforeunload"), true);
    for (const cb of listeners.get("beforeunload") ?? []) {
      cb({});
    }
    assert.equal(sources[0].closed, true);

    for (const cb of listeners.get("pageshow") ?? []) {
      cb({ persisted: true });
    }
    assert.equal(sources.length, 2);
    assert.equal(sources[1].closed, false);
  } finally {
    unsub?.();
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: prevWindow,
    });
    if (prevNavigatorDesc) {
      Object.defineProperty(globalThis, "navigator", prevNavigatorDesc);
    }
  }
});

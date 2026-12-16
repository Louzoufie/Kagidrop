import test from "node:test";
import assert from "node:assert/strict";
import { copyTextToClipboard } from "./clipboard.ts";

test("copyTextToClipboard uses navigator.clipboard.writeText when available and falls back safely", async () => {
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  const originalDocument = Object.getOwnPropertyDescriptor(globalThis, "document");

  try {
    let copiedValue = "";
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        clipboard: {
          writeText: async (value: string) => {
            copiedValue = value;
          },
        },
      },
    });
    assert.equal(await copyTextToClipboard("fibt1example"), true);
    assert.equal(copiedValue, "fibt1example");

    // When async clipboard rejects and no DOM exists, returns false without throwing
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        clipboard: {
          writeText: async () => {
            throw new Error("denied");
          },
        },
      },
    });
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: undefined,
    });
    assert.equal(await copyTextToClipboard("fibt1example"), false);

    // Falls back to textarea + execCommand("copy") inside active dialog[open] and restores focus
    let appendedIntoDialog = false;
    let removedFromDialog = false;
    let bodyAppendCalled = false;
    let restoredFocusOptions: FocusOptions | undefined;
    const previousFocus = {
      focus: (options?: FocusOptions) => {
        restoredFocusOptions = options;
      },
    };
    const fakeTextarea = {
      value: "",
      style: { position: "", top: "", left: "", opacity: "" },
      setAttribute: () => {},
      select: () => {},
      setSelectionRange: () => {},
    };
    const fakeDialog = {
      appendChild: () => {
        appendedIntoDialog = true;
      },
      removeChild: () => {
        removedFromDialog = true;
      },
    };
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: {
        activeElement: previousFocus,
        querySelector: (selector: string) =>
          selector === "dialog[open]" ? fakeDialog : null,
        body: {
          appendChild: () => {
            bodyAppendCalled = true;
          },
          removeChild: () => {},
        },
        createElement: () => fakeTextarea,
        execCommand: (cmd: string) => cmd === "copy",
      },
    });
    assert.equal(await copyTextToClipboard("fibt1fallback"), true);
    assert.equal(fakeTextarea.value, "fibt1fallback");
    assert.equal(fakeTextarea.style.top, "0");
    assert.equal(appendedIntoDialog, true);
    assert.equal(removedFromDialog, true);
    assert.equal(bodyAppendCalled, false);
    assert.deepEqual(restoredFocusOptions, { preventScroll: true });

    // Cleans up textarea and restores focus even when execCommand throws
    let cleanedUpAfterThrow = false;
    let restoredAfterThrow = false;
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: {
        activeElement: {
          focus: () => {
            restoredAfterThrow = true;
          },
        },
        querySelector: () => null,
        body: {
          appendChild: () => {},
          removeChild: () => {
            cleanedUpAfterThrow = true;
          },
        },
        createElement: () => fakeTextarea,
        execCommand: () => {
          throw new Error("copy blocked");
        },
      },
    });
    assert.equal(await copyTextToClipboard("fibt1throws"), false);
    assert.equal(cleanedUpAfterThrow, true);
    assert.equal(restoredAfterThrow, true);
  } finally {
    if (originalNavigator) {
      Object.defineProperty(globalThis, "navigator", originalNavigator);
    } else {
      delete (globalThis as { navigator?: unknown }).navigator;
    }
    if (originalDocument) {
      Object.defineProperty(globalThis, "document", originalDocument);
    } else {
      delete (globalThis as { document?: unknown }).document;
    }
  }
});

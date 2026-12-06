/**
 * Cross-browser clipboard copy helper supporting `navigator.clipboard.writeText`
 * and non-HTTPS `textarea` + `document.execCommand("copy")` fallback (`epic-2-retro-item-11`).
 */
export async function copyTextToClipboard(text: string): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to legacy textarea selection copy for restricted/non-HTTPS contexts.
    }
  }

  if (typeof document !== "undefined" && document.body) {
    const activeElement = document.activeElement as HTMLElement | null;
    const container =
      (typeof document.querySelector === "function"
        ? document.querySelector("dialog[open]")
        : null) ?? document.body;

    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.top = "0";
    textarea.style.left = "-9999px";
    textarea.style.opacity = "0";
    container.appendChild(textarea);
    textarea.select();
    textarea.setSelectionRange(0, text.length);

    try {
      return document.execCommand("copy");
    } catch {
      return false;
    } finally {
      container.removeChild(textarea);
      if (activeElement && typeof activeElement.focus === "function") {
        activeElement.focus({ preventScroll: true });
      }
    }
  }

  return false;
}

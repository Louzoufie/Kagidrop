import type { DropStatus } from "@/lib/api-client";

/**
 * Right-column pre-rendered Key-Capsule visual slot with reduced-motion fallback.
 * Zero WebGL/Three.js so browser RAM stays reserved for 250 MB encryption/decryption.
 */
export function BlenderHeroSlot() {
  return (
    <section
      aria-label="Key-Capsule studio hardware preview"
      className="flex flex-col gap-3 rounded-[12px] border border-border-hairline bg-bg-surface p-4"
    >
      <div className="relative flex h-[184px] items-center justify-center overflow-hidden rounded-[8px] border border-border-hairline bg-bg-canvas">
        <span className="absolute top-3 right-3 z-10 rounded-[4px] border border-border-hairline bg-bg-raised px-2 py-1 font-mono text-[12px] text-text-muted">
          Hardware preview
        </span>
        <picture className="h-full w-full">
          <source
            media="(prefers-reduced-motion: reduce)"
            srcSet="/assets/kagi-capsule-hero-static.webp"
            type="image/webp"
          />
          <img
            src="/assets/kagi-capsule-hero.webp"
            alt=""
            width={768}
            height={432}
            decoding="async"
            className="h-full w-full object-cover"
          />
        </picture>
      </div>
      <div className="flex flex-wrap items-center justify-between gap-2 text-[12px] text-text-secondary">
        <span>Machined Key-Capsule escrow hardware</span>
        <span className="font-mono text-text-muted">Zero 3D GPU overhead</span>
      </div>
    </section>
  );
}

/**
 * Pre-rendered vault state thumbnail (`Vault Locked` vs. `Vault Unlocked`) paired with
 * explicit non-color state text (`DESIGN.md` / `EXPERIENCE.md`).
 */
export function BlenderStateVignette({ status }: { status: DropStatus }) {
  const isUnlocked = status === "Settled";
  const imageSrc = isUnlocked
    ? "/assets/kagi-vault-unlocked.webp"
    : "/assets/kagi-vault-locked.webp";

  let heading = "Vault Locked · Awaiting Buyer payment";
  let description =
    "Encrypted package stays locked until atomic settlement completes.";

  if (status === "Held") {
    heading = "Vault Locked · Payment Reserved";
    description =
      "Buyer funds are reserved in flight and awaiting final settlement verification.";
  } else if (status === "Settled") {
    heading = "Vault Unlocked · Settled";
    description =
      "Settlement is complete and the decryption key was delivered to the Buyer.";
  } else if (status === "Cancelled") {
    heading = "Vault Closed · Cancelled";
    description =
      "Drop was cancelled cleanly and zero funds were settled.";
  } else if (status === "Expired") {
    heading = "Vault Locked · Expired";
    description =
      "The 24-hour invoice window elapsed before settlement.";
  }

  return (
    <div
      data-testid="blender-state-vignette"
      className="flex items-center gap-4 rounded-[12px] border border-border-hairline bg-bg-surface p-4"
    >
      <div className="flex h-16 w-16 shrink-0 items-center justify-center overflow-hidden rounded-[8px] border border-border-strong bg-bg-canvas">
        <img
          src={imageSrc}
          alt=""
          width={128}
          height={128}
          decoding="async"
          className="h-16 w-16 object-cover"
        />
      </div>
      <div className="min-w-0 flex-1">
        <p className="text-[14px] font-medium leading-[1.35] text-text-primary">
          {heading}
        </p>
        <p className="mt-1 text-[12px] leading-[1.4] text-text-secondary">
          {description}
        </p>
      </div>
    </div>
  );
}

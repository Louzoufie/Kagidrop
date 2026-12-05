import type { ButtonHTMLAttributes, HTMLAttributes, ReactNode, Ref } from "react";
import { AlertCircle, AlertTriangle, CheckCircle2 } from "lucide-react";

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  ref?: Ref<HTMLButtonElement>;
};

function joinClasses(...parts: Array<string | undefined | false>): string {
  return parts.filter(Boolean).join(" ");
}

/**
 * High-emphasis primary action button with tactile top bevel and single-flight disabled styling.
 */
export function PrimaryButton({
  className,
  type = "button",
  children,
  ...props
}: ButtonProps) {
  return (
    <button
      type={type}
      className={joinClasses(
        "inline-flex min-h-[44px] items-center justify-center gap-2 rounded-[8px] border border-transparent bg-[#EDEDED] px-4 py-2 text-[14px] font-medium leading-[1.25] text-[#141415] shadow-[inset_0_1px_0_rgba(255,255,255,0.22)] transition-colors enabled:hover:bg-[#FFFFFF] disabled:cursor-not-allowed disabled:border-[#29292C] disabled:bg-[#232325] disabled:text-[#8E8E95] disabled:shadow-none",
        className
      )}
      {...props}
    >
      {children}
    </button>
  );
}

/**
 * Secondary utility button enforcing 44x44px hit targets below 768px.
 */
export function SecondaryButton({
  className,
  type = "button",
  children,
  ...props
}: ButtonProps) {
  return (
    <button
      type={type}
      className={joinClasses(
        "inline-flex min-h-[44px] min-w-[44px] items-center justify-center gap-2 rounded-[6px] border border-[#656569] bg-[#232325] px-3.5 py-2 text-[13px] font-medium leading-[1.25] text-[#EDEDED] transition-colors enabled:hover:bg-[#29292C] disabled:cursor-not-allowed disabled:border-[#29292C] disabled:text-[#8E8E95] md:min-h-[36px] md:min-w-0 md:py-1.5",
        className
      )}
      {...props}
    >
      {children}
    </button>
  );
}

/**
 * Outlined destructive action button enforcing WCAG AA ink contrast and 44x44px mobile targets.
 */
export function DestructiveOutlineButton({
  className,
  type = "button",
  children,
  ...props
}: ButtonProps) {
  return (
    <button
      type={type}
      className={joinClasses(
        "inline-flex min-h-[44px] min-w-[44px] items-center justify-center gap-2 rounded-[8px] border border-[#E5484D] bg-[#2A1617] px-3.5 py-2 text-[13px] font-medium leading-[1.25] text-[#F28B8E] transition-colors enabled:hover:bg-[#361B1C] disabled:cursor-not-allowed disabled:border-[#29292C] disabled:bg-[#232325] disabled:text-[#8E8E95] md:min-h-[36px] md:min-w-0 md:py-1.5",
        className
      )}
      {...props}
    >
      {children}
    </button>
  );
}

export type StatusBannerVariant = "warning" | "destructive" | "positive";

export interface StatusBannerProps extends HTMLAttributes<HTMLDivElement> {
  variant: StatusBannerVariant;
  title?: string;
  role?: "alert" | "status";
  "data-testid"?: string;
  children: ReactNode;
}

const BANNER_STYLES: Record<
  StatusBannerVariant,
  { container: string; iconColor: string }
> = {
  warning: {
    container: "border-[#C8922E] bg-[#2B2416] text-[#EDEDED]",
    iconColor: "text-[#E2A83B]",
  },
  destructive: {
    container: "border-[#E5484D] bg-[#2A1617] text-[#F28B8E]",
    iconColor: "text-[#E5484D]",
  },
  positive: {
    container: "border-[#4CC38A] bg-[#14261E] text-[#EDEDED]",
    iconColor: "text-[#4CC38A]",
  },
};

function renderBannerIcon(variant: StatusBannerVariant, iconColor: string) {
  if (variant === "destructive") {
    return (
      <AlertCircle
        size={18}
        strokeWidth={1.5}
        className={joinClasses("mt-0.5 shrink-0", iconColor)}
        aria-hidden="true"
      />
    );
  }
  if (variant === "positive") {
    return (
      <CheckCircle2
        size={18}
        strokeWidth={1.5}
        className={joinClasses("mt-0.5 shrink-0", iconColor)}
        aria-hidden="true"
      />
    );
  }
  return (
    <AlertTriangle
      size={18}
      strokeWidth={1.5}
      className={joinClasses("mt-0.5 shrink-0", iconColor)}
      aria-hidden="true"
    />
  );
}

/**
 * Shared inline alert container supporting warning, destructive, and positive states.
 */
export function StatusBanner({
  variant,
  title,
  role,
  className,
  "data-testid": testId = "status-banner",
  children,
  ...props
}: StatusBannerProps) {
  const styles = BANNER_STYLES[variant];
  const resolvedRole = role ?? (variant === "destructive" ? "alert" : "status");

  return (
    <div
      role={resolvedRole}
      data-testid={testId}
      className={joinClasses(
        "flex items-start gap-3 rounded-[8px] border px-4 py-3 text-[14px] leading-[1.5]",
        styles.container,
        className
      )}
      {...props}
    >
      {renderBannerIcon(variant, styles.iconColor)}
      <div className="min-w-0 flex-1">
        {title ? (
          <p className="font-medium text-[#EDEDED]">{title}</p>
        ) : null}
        <div className={title ? "mt-0.5" : undefined}>{children}</div>
      </div>
    </div>
  );
}

/**
 * Static layout-matched loading placeholder with zero pulse or shimmer animations.
 */
export function Skeleton({
  className,
  ...props
}: HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      aria-hidden="true"
      className={joinClasses(
        "rounded-[8px] border border-[#29292C] bg-[#232325]",
        className
      )}
      {...props}
    />
  );
}

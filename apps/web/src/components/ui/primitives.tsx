import type { ButtonHTMLAttributes, HTMLAttributes, ReactNode, Ref } from "react";
import { AlertCircle, AlertTriangle, CheckCircle2 } from "lucide-react";

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  ref?: Ref<HTMLButtonElement>;
};

export const PRIMARY_BUTTON_CLASSES =
  "inline-flex min-h-[44px] min-w-[44px] cursor-pointer items-center justify-center gap-2 rounded-[8px] border border-transparent bg-cta-primary px-4 py-2 text-[14px] font-medium leading-[1.25] text-cta-primary-ink shadow-[inset_0_1px_0_rgba(255,255,255,0.22)] transition-colors motion-reduce:transition-none enabled:hover:bg-cta-primary-hover disabled:cursor-not-allowed disabled:border-border-hairline disabled:bg-bg-raised disabled:text-text-muted disabled:shadow-none md:min-w-0";

export const SECONDARY_BUTTON_CLASSES =
  "inline-flex min-h-[44px] min-w-[44px] cursor-pointer items-center justify-center gap-2 rounded-[6px] border border-border-strong bg-bg-raised px-4 py-2 text-[13px] font-medium leading-[1.25] text-text-primary transition-colors motion-reduce:transition-none enabled:hover:bg-border-hairline disabled:cursor-not-allowed disabled:border-border-hairline disabled:text-text-muted md:min-h-[36px] md:min-w-0 md:py-2";

export const DESTRUCTIVE_OUTLINE_BUTTON_CLASSES =
  "inline-flex min-h-[44px] min-w-[44px] cursor-pointer items-center justify-center gap-2 rounded-[8px] border border-status-destructive bg-status-destructive-subtle px-4 py-2 text-[13px] font-medium leading-[1.25] text-status-destructive-ink transition-colors motion-reduce:transition-none enabled:hover:bg-status-destructive-hover disabled:cursor-not-allowed disabled:border-border-hairline disabled:bg-bg-raised disabled:text-text-muted md:min-h-[36px] md:min-w-0 md:py-2";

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
      className={joinClasses(PRIMARY_BUTTON_CLASSES, className)}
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
      className={joinClasses(SECONDARY_BUTTON_CLASSES, className)}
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
      className={joinClasses(DESTRUCTIVE_OUTLINE_BUTTON_CLASSES, className)}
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
    container: "border-status-warning-border bg-accent-brass-subtle text-text-primary",
    iconColor: "text-accent-brass",
  },
  destructive: {
    container: "border-status-destructive bg-status-destructive-subtle text-status-destructive-ink",
    iconColor: "text-status-destructive",
  },
  positive: {
    container: "border-status-positive bg-status-positive-subtle text-text-primary",
    iconColor: "text-status-positive",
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
          <p
            className={
              variant === "destructive"
                ? "font-medium text-status-destructive-ink"
                : "font-medium text-text-primary"
            }
          >
            {title}
          </p>
        ) : null}
        <div className={title ? "mt-1" : undefined}>{children}</div>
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
        "rounded-[8px] border border-border-hairline bg-bg-raised",
        className
      )}
      {...props}
    />
  );
}

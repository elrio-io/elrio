// A button, or a link that looks like one. One primary per page.
import type { ButtonHTMLAttributes, ReactNode } from "react";
import { Link } from "react-router";
import { cx } from "../../lib/cx";

export type ButtonVariant = "primary" | "secondary" | "quiet";

const LOOK: Record<ButtonVariant, string> = {
  primary: "bg-accent text-on-accent hover:opacity-90",
  secondary: "border border-line-strong bg-surface text-ink hover:bg-subtle",
  quiet: "text-link hover:bg-subtle",
};

const BASE =
  "inline-flex items-center justify-center gap-1.5 rounded-md px-3 py-1.5 font-medium whitespace-nowrap disabled:cursor-not-allowed disabled:opacity-50";

export function Button({
  variant = "secondary",
  to,
  href,
  download,
  className,
  children,
  ...rest
}: {
  variant?: ButtonVariant;
  /** A page of the interface. */
  to?: string;
  /** Anything else, such as a file to save with `download`. */
  href?: string;
  download?: boolean;
  children: ReactNode;
} & ButtonHTMLAttributes<HTMLButtonElement>) {
  const classes = cx(BASE, LOOK[variant], className);
  if (href) {
    return (
      <a data-component="Button" href={href} download={download} aria-label={rest["aria-label"]} className={classes}>
        {children}
      </a>
    );
  }
  if (to) {
    return (
      <Link data-component="Button" to={to} aria-label={rest["aria-label"]} className={classes}>
        {children}
      </Link>
    );
  }
  return (
    <button data-component="Button" type="button" className={classes} {...rest}>
      {children}
    </button>
  );
}

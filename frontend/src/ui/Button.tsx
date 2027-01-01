import type { JSX } from "@solidjs/web";
import { omit } from "solid-js";
import { Button as ButtonPrimitive, buttonVariants, type ButtonProps as ButtonPrimitiveProps } from "~/components/ui/button";
import { Spinner } from "~/components/ui/spinner";
import { cn } from "~/lib/utils";

const variants = {
  primary: "default",
  secondary: "outline",
  ghost: "ghost",
  danger: "destructive",
  "danger-confirm": "default",
} as const;

export interface ButtonStyle {
  variant?: keyof typeof variants;
  size?: "regular" | "dense";
}

const base = "h-auto min-w-11 whitespace-normal px-4 py-2 leading-snug focus-visible:ring-0";
const sizes = {
  regular: "min-h-11 text-base",
  dense: "min-h-11 px-3 pointer-fine:min-h-10 pointer-fine:min-w-10",
};
const overrides = {
  primary: "hover:bg-primary/90",
  secondary: "border-input bg-card hover:bg-accent hover:text-accent-foreground dark:bg-card dark:hover:bg-accent",
  ghost: "text-primary hover:bg-accent hover:text-accent-foreground dark:hover:bg-accent",
  danger: "bg-destructive-surface hover:bg-destructive-surface hover:ring-1 hover:ring-destructive dark:bg-destructive-surface dark:hover:bg-destructive-surface",
  "danger-confirm": "bg-destructive text-destructive-foreground hover:bg-destructive/90",
};

const adjustments = (style: ButtonStyle, extra?: string) =>
  cn(base, sizes[style.size ?? "regular"], overrides[style.variant ?? "primary"], extra);

export function buttonClass(style: ButtonStyle, extra?: string) {
  return cn(buttonVariants({ variant: variants[style.variant ?? "primary"] }), adjustments(style, extra));
}

export type ButtonProps = Omit<ButtonPrimitiveProps, "class" | "variant" | "size" | "children"> & ButtonStyle & {
  children?: JSX.Element;
  class?: string;
  loading?: boolean;
};

/** Use danger-confirm only inside the final destructive confirmation dialog. */
export function Button(props: ButtonProps) {
  return (
    <ButtonPrimitive {...omit(props, "variant", "size", "loading", "class", "disabled", "children")}
      variant={variants[props.variant ?? "primary"]}
      class={adjustments({ variant: props.variant, size: props.size }, props.class)}
      disabled={!!props.disabled || !!props.loading} aria-busy={props.loading ? "true" : undefined}>
      {props.loading && <span aria-hidden="true"><Spinner role="presentation" /></span>}
      {props.children}
    </ButtonPrimitive>
  );
}

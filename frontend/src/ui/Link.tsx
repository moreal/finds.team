import type { JSX } from "@solidjs/web";
import { omit } from "solid-js";
import { cn } from "~/lib/utils";
import { buttonClass } from "./Button";

const looks = {
  inline: "inline-flex min-h-11 items-center gap-1.5 text-primary underline underline-offset-4 hover:decoration-2",
  quiet: "text-inherit no-underline hover:underline underline-offset-4",
  chip: "inline-flex min-h-11 items-center gap-1.5 rounded-full border border-border bg-card px-4 text-sm font-medium text-foreground no-underline hover:border-primary hover:text-primary pointer-fine:min-h-10",
  button: buttonClass({ variant: "primary" }),
  "button-secondary": buttonClass({ variant: "secondary" }),
};

export type LinkProps = Omit<JSX.AnchorHTMLAttributes<HTMLAnchorElement>, "class"> & {
  href: string;
  class?: string;
  look?: keyof typeof looks;
};

export function Link(props: LinkProps) {
  return (
    <a {...omit(props, "class", "rel", "look", "children")}
      class={cn("rounded-sm", looks[props.look ?? "inline"], props.class)}
      rel={props.target === "_blank" ? `${props.rel ?? ""} noopener noreferrer`.trim() : props.rel}>
      {props.children}
      {props.target === "_blank" && <span class="sr-only"> (새 창)</span>}
    </a>
  );
}

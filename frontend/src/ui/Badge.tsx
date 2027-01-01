import type { JSX } from "@solidjs/web";
import { omit } from "solid-js";
import { Badge as BadgePrimitive } from "~/components/ui/badge";
import { cn } from "~/lib/utils";

const tones = {
  neutral: "bg-secondary text-secondary-foreground",
  outline: "border-border bg-transparent text-muted-foreground",
  action: "bg-accent text-accent-foreground",
  success: "bg-success-surface text-success",
  warning: "bg-warning-surface text-warning",
  danger: "bg-destructive-surface text-destructive",
};

export type BadgeProps = Omit<JSX.HTMLAttributes<HTMLSpanElement>, "class"> & { class?: string; tone?: keyof typeof tones };

export function Badge(props: BadgeProps) {
  return <BadgePrimitive {...omit(props, "tone", "class")} data-tone={props.tone ?? "neutral"}
    class={cn("h-auto px-2.5 py-1 text-sm leading-tight whitespace-normal", tones[props.tone ?? "neutral"], props.class)} />;
}

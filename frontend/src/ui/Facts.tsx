import type { JSX } from "@solidjs/web";
import { For } from "solid-js";
import { cn } from "~/lib/utils";

export function Facts(props: { items: readonly (readonly [label: string, value: JSX.Element])[]; class?: string }) {
  return (
    <dl class={cn("grid grid-cols-[repeat(auto-fit,minmax(8rem,1fr))] gap-4", props.class)}>
      <For each={props.items.filter(([, value]) => value != null && value !== "")}>{([label, value]) => (
        <div><dt class="text-sm text-muted-foreground">{label}</dt><dd class="font-medium tabular-nums">{value}</dd></div>
      )}</For>
    </dl>
  );
}

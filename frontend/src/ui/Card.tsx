import type { JSX } from "@solidjs/web";
import { createUniqueId } from "solid-js";
import { Card as CardPrimitive } from "~/components/ui/card";
import { cn } from "~/lib/utils";

export const cardClass = "gap-4 overflow-visible rounded-xl px-5 py-5 text-base shadow-none sm:px-6";

export function Section(props: { title: string; description?: string; class?: string; children?: JSX.Element }) {
  const id = createUniqueId();
  return (
    <section aria-labelledby={id}>
      <CardPrimitive class={cn(cardClass, props.class)}>
        <div class="grid gap-1">
          <h2 id={id} class="text-xl">{props.title}</h2>
          {props.description && <p class="text-muted-foreground">{props.description}</p>}
        </div>
        {props.children}
      </CardPrimitive>
    </section>
  );
}

export function Card(props: { class?: string; children?: JSX.Element }) {
  return <CardPrimitive class={cn(cardClass, props.class)}>{props.children}</CardPrimitive>;
}

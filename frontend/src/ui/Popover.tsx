import type { JSX } from "@solidjs/web";
import { Popover as PopoverRoot, PopoverContent, PopoverTitle, PopoverTrigger } from "~/components/ui/popover";
import { buttonClass } from "./Button";

export interface PopoverProps { trigger: string; title: string; children?: JSX.Element }

export function Popover(props: PopoverProps) {
  return (
    <PopoverRoot>
      <PopoverTrigger class={buttonClass({ variant: "secondary" })}>{props.trigger}</PopoverTrigger>
      <PopoverContent align="start" sideOffset={4} class="text-base">
        <PopoverTitle class="text-lg font-semibold">{props.title}</PopoverTitle>
        {props.children}
      </PopoverContent>
    </PopoverRoot>
  );
}

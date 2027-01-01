import { Tooltip as TooltipRoot, TooltipContent, TooltipTrigger } from "~/components/ui/tooltip";
import { buttonClass } from "./Button";

export interface TooltipProps { label: string; content: string }

export function Tooltip(props: TooltipProps) {
  return (
    <TooltipRoot>
      <TooltipTrigger class={buttonClass({ variant: "ghost" })}>{props.label}</TooltipTrigger>
      <TooltipContent class="text-sm">{props.content}</TooltipContent>
    </TooltipRoot>
  );
}

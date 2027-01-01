import type { JSX } from "@solidjs/web";
import {
  Dialog as DialogRoot, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger,
} from "~/components/ui/dialog";
import { buttonClass } from "./Button";

export interface DialogProps {
  title: string;
  closeLabel: string;
  trigger?: string;
  description?: string;
  children?: JSX.Element;
  actions?: JSX.Element;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function Dialog(props: DialogProps) {
  return (
    <DialogRoot open={props.open} onOpenChange={open => props.onOpenChange?.(open)}>
      {props.trigger && <DialogTrigger class={buttonClass({ variant: "secondary" })}>{props.trigger}</DialogTrigger>}
      <DialogContent showCloseButton={false} class="max-h-[calc(100dvh-2rem)] overflow-y-auto text-base sm:max-w-lg">
        <DialogHeader>
          <DialogTitle class="text-xl">{props.title}</DialogTitle>
          {props.description && <DialogDescription class="text-base">{props.description}</DialogDescription>}
        </DialogHeader>
        {props.children}
        <DialogFooter>
          <DialogClose class={buttonClass({ variant: "secondary" })}>{props.closeLabel}</DialogClose>
          {props.actions}
        </DialogFooter>
      </DialogContent>
    </DialogRoot>
  );
}

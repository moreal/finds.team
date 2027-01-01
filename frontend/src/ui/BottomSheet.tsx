import type { JSX } from "@solidjs/web";
import { Sheet as SheetRoot, SheetClose, SheetContent, SheetHeader, SheetTitle, SheetTrigger } from "~/components/ui/sheet";
import { buttonClass } from "./Button";
import { CloseIcon } from "./icons";

export interface BottomSheetProps {
  trigger: JSX.Element;
  triggerLabel: string;
  title: string;
  closeLabel: string;
  children?: JSX.Element;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}

export function BottomSheet(props: BottomSheetProps) {
  return (
    <SheetRoot open={props.open} onOpenChange={open => props.onOpenChange?.(open)}>
      <SheetTrigger class={buttonClass({ variant: "secondary" }, "w-full")} aria-label={props.triggerLabel}>{props.trigger}</SheetTrigger>
      <SheetContent side="bottom" showCloseButton={false} class="max-h-[85dvh] overflow-y-auto rounded-t-xl text-base">
        <SheetHeader class="sticky top-0 z-10 flex-row items-center justify-between border-b bg-popover px-4 py-2">
          <SheetTitle class="text-lg">{props.title}</SheetTitle>
          <SheetClose class={buttonClass({ variant: "ghost" }, "px-2")} aria-label={props.closeLabel}><CloseIcon class="size-5" /></SheetClose>
        </SheetHeader>
        <div class="px-4 pb-6">{props.children}</div>
      </SheetContent>
    </SheetRoot>
  );
}

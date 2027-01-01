import type { JSX } from "@solidjs/web";
import { Alert as AlertPrimitive } from "~/components/ui/alert";

export function Alert(props: { children: JSX.Element }) {
  return <AlertPrimitive variant="destructive" class="border-destructive/40 bg-destructive-surface text-base [&_a]:text-destructive">{props.children}</AlertPrimitive>;
}

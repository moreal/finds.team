import { Checkbox as CheckboxPrimitive } from "~/components/ui/checkbox";

export function Checkbox(props: { checked: boolean; onCheckedChange: (checked: boolean) => void }) {
  return <CheckboxPrimitive class="size-6 border-input bg-card" checked={props.checked} onCheckedChange={checked => props.onCheckedChange(checked === true)} />;
}

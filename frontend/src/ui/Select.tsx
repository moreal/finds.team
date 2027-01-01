import { createUniqueId, For, onSettled } from "solid-js";
import { Field, FieldLabel } from "~/components/ui/field";
import { NativeSelect, NativeSelectOption } from "~/components/ui/native-select";
import { cn } from "~/lib/utils";

export interface SelectOption { value: string; label: string }
export interface SelectProps {
  label: string;
  options: readonly SelectOption[];
  value: string;
  name?: string;
  class?: string;
  hideLabel?: boolean;
  disabled?: boolean;
  required?: boolean;
  onChange?: (value: string) => void;
}

export function Select(props: SelectProps) {
  const id = createUniqueId();
  return (
    <Field class={cn("gap-2", props.class)}>
      <FieldLabel for={id} class={cn("text-base", props.hideLabel && "sr-only")}>{props.label}</FieldLabel>
      <NativeSelect id={id} name={props.name} disabled={props.disabled} required={props.required} value={props.value}
        class="w-full [&>select]:h-auto [&>select]:min-h-11 [&>select]:bg-card [&>select]:pl-3 [&>select]:text-base [&>select]:shadow-none [&>select]:focus-visible:ring-0 dark:[&>select]:bg-card"
        onChange={(event) => {
          if (!props.onChange) return;
          const select = event.currentTarget;
          props.onChange(select.value);
          onSettled(() => { if (select.isConnected) select.value = props.value; });
        }}>
        <For each={props.options}>{option => (
          <NativeSelectOption value={option.value} selected={option.value === props.value}>{option.label}</NativeSelectOption>
        )}</For>
      </NativeSelect>
    </Field>
  );
}

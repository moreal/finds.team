import { createMemo, createSignal, createUniqueId, omit } from "solid-js";
import { Field, FieldDescription, FieldError, FieldLabel } from "~/components/ui/field";
import { Input, type InputProps } from "~/components/ui/input";
import { cn } from "~/lib/utils";

export const controlClass = "h-auto min-h-11 border-input bg-card px-3 py-2 text-base shadow-none focus-visible:border-ring focus-visible:ring-0 md:text-base dark:bg-card";

export type TextFieldProps = Omit<InputProps, "class" | "value" | "onValueChange"> & {
  label: string;
  hint?: string;
  error?: string;
  class?: string;
  hideLabel?: boolean;
  value?: string;
  onValueChange?: (value: string) => void;
};

export function TextField(props: TextFieldProps) {
  const generatedId = createUniqueId();
  const id = () => props.id || generatedId;
  const supplied = createMemo(() => props.value ?? "");
  const [draft, setDraft] = createSignal(() => supplied());
  const descriptions = () => [props["aria-describedby"], props.hint && `${id()}-hint`, props.error && `${id()}-error`].filter(Boolean).join(" ") || undefined;
  return (
    <Field class="gap-2">
      <FieldLabel for={id()} class={cn("text-base", props.hideLabel && "sr-only")}>{props.label}</FieldLabel>
      <Input {...omit(props, "label", "hint", "error", "class", "hideLabel", "id", "value", "onValueChange", "aria-describedby", "aria-invalid")}
        id={id()} value={draft()} onValueChange={value => { setDraft(value); props.onValueChange?.(value); }}
        class={cn(controlClass, props.class)} aria-invalid={props.error ? "true" : props["aria-invalid"]} aria-describedby={descriptions()} />
      {props.hint && <FieldDescription id={`${id()}-hint`}>{props.hint}</FieldDescription>}
      {props.error && <FieldError id={`${id()}-error`}>{props.error}</FieldError>}
    </Field>
  );
}

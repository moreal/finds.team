import type { JSX } from "@solidjs/web";
import { createSignal, createUniqueId, For, onSettled } from "solid-js";
import {
  Combobox as ComboboxRoot, ComboboxContent, ComboboxEmpty, ComboboxInput, ComboboxItem, ComboboxList, ComboboxTrigger,
} from "~/components/ui/combobox";
import { Field, FieldDescription, FieldLabel } from "~/components/ui/field";
import { InputGroupAddon } from "~/components/ui/input-group";
import { TextField } from "./TextField";

export interface ComboboxOption { value: string; label: string }

interface ComboboxFieldProps {
  label: string;
  options: readonly ComboboxOption[];
  hint?: string;
  placeholder?: string;
  disabled?: boolean;
  emptyMessage?: string;
  statusMessage?: string;
  onServerSearch?: (query: string, details: { composing?: boolean; reason?: string }) => void;
  onOpen?: () => void;
  beforeHydration?: JSX.Element;
}

export interface ComboboxProps extends ComboboxFieldProps {
  value: string;
  onChange: (value: string) => void;
}

export interface MultiComboboxProps extends ComboboxFieldProps {
  values: readonly string[];
  onChange: (values: string[]) => void;
}

function announce(change: { type: string; count?: number; label?: string; loading?: boolean }) {
  if (change.type === "removed") return `${change.label} 해제됨`;
  if (change.loading) return "불러오는 중";
  return change.count ? `결과 ${change.count}개` : "검색 결과가 없어요.";
}

function createHydrated() {
  const [hydrated, setHydrated] = createSignal(false);
  onSettled(() => { setHydrated(true); });
  return hydrated;
}

function ComboboxParts(props: ComboboxFieldProps & { inputId: string }) {
  return (
    <>
      <Field class="gap-2">
        <FieldLabel for={props.inputId} class="text-base">{props.label}</FieldLabel>
        <ComboboxInput id={props.inputId} showTrigger={false} disabled={props.disabled} placeholder={props.placeholder}
          aria-describedby={props.hint ? `${props.inputId}-hint` : undefined}
          class="h-auto min-h-11 w-full border-input bg-card shadow-none dark:bg-card [&_input]:min-h-11 [&_input]:px-3 [&_input]:text-base">
          <InputGroupAddon align="inline-end">
            <ComboboxTrigger disabled={props.disabled} aria-label={`${props.label} 목록 열기`} class="size-11 pointer-fine:size-10" />
          </InputGroupAddon>
        </ComboboxInput>
        {props.hint && <FieldDescription id={`${props.inputId}-hint`}>{props.hint}</FieldDescription>}
      </Field>
      <ComboboxContent class="min-w-(--anchor-width)">
        {props.statusMessage && <p class="px-3 py-2 text-muted-foreground" role="status">{props.statusMessage}</p>}
        <ComboboxEmpty class="text-base">{props.statusMessage ? "" : props.emptyMessage ?? "검색 결과가 없어요."}</ComboboxEmpty>
        <ComboboxList>
          <For each={props.options}>{option => (
            <ComboboxItem value={option.value} label={option.label} class="min-h-11 pl-3 text-base pointer-fine:min-h-9">{option.label}</ComboboxItem>
          )}</For>
        </ComboboxList>
      </ComboboxContent>
    </>
  );
}

const fieldBeforeHydration = (props: ComboboxFieldProps) => props.beforeHydration ?? <TextField label={props.label} hint={props.hint} placeholder={props.placeholder} disabled />;

/** Searchable, single selection. The parent owns the committed value. */
export function Combobox(props: ComboboxProps) {
  const inputId = createUniqueId();
  const hydrated = createHydrated();
  const labelOf = (value: string) => props.options.find(option => option.value === value)?.label ?? value;
  return (
    <>
      {hydrated()
        ? <ComboboxRoot<string> value={props.value || null} onValueChange={value => props.onChange(value ?? "")} itemToLabel={labelOf} disabled={props.disabled}
            autoHighlight filter={props.onServerSearch ? false : "contains"} onQueryChange={props.onServerSearch} announcement={announce}
            onOpenChange={open => { if (open) props.onOpen?.(); }}>
            <ComboboxParts {...props} inputId={inputId} />
          </ComboboxRoot>
        : fieldBeforeHydration(props)}
    </>
  );
}

export function MultiCombobox(props: MultiComboboxProps) {
  const inputId = createUniqueId();
  const hydrated = createHydrated();
  return (
    <>
      {hydrated()
        ? <ComboboxRoot<string, true> multiple value={[...props.values]} onValueChange={values => props.onChange([...values])} disabled={props.disabled}
            autoHighlight filter={props.onServerSearch ? false : "contains"} onQueryChange={props.onServerSearch} announcement={announce}
            onOpenChange={open => { if (open) props.onOpen?.(); }}>
            <ComboboxParts {...props} inputId={inputId} />
          </ComboboxRoot>
        : fieldBeforeHydration(props)}
    </>
  );
}

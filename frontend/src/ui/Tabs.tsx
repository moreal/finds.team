import type { JSX } from "@solidjs/web";
import { For } from "solid-js";
import { Tabs as TabsRoot, TabsContent, TabsList, TabsTrigger } from "~/components/ui/tabs";

export interface TabItem { value: string; label: string; content: JSX.Element }
export interface TabsProps { label: string; tabs: readonly TabItem[]; value: string; onChange: (value: string) => void }

export function Tabs(props: TabsProps) {
  return (
    <TabsRoot value={props.value} onValueChange={value => { if (value !== null) props.onChange(String(value)); }}>
      <TabsList aria-label={props.label} class="h-auto">
        <For each={props.tabs}>{tab => <TabsTrigger value={tab.value} class="min-h-11 min-w-11 px-4 text-base">{tab.label}</TabsTrigger>}</For>
      </TabsList>
      <For each={props.tabs}>{tab => <TabsContent value={tab.value}>{tab.content}</TabsContent>}</For>
    </TabsRoot>
  );
}

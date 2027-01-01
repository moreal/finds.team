import { For } from "solid-js";
import { recordRow } from "../../ui/records";

export interface AuditEvent { id: string; actor: string; action: string; target: string; occurredAt: string; timeLabel: string }
export interface AuditTimelineProps { items: readonly AuditEvent[] }

export function AuditTimeline(props: AuditTimelineProps) {
  return props.items.length ? <ol class="grid" aria-label="감사 기록">
    <For each={props.items}>{item => <li class={recordRow}>
      <div><strong>{item.action}</strong><p>{item.actor} · {item.target}</p></div>
      <time class="text-sm text-muted-foreground tabular-nums" datetime={item.occurredAt}>{item.timeLabel}</time>
    </li>}</For>
  </ol> : <p role="status">감사 기록이 없어요.</p>;
}

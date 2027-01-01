import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, For, onCleanup } from "solid-js";
import { Button } from "../../ui/Button";
import { jobsFailure, type JobsFailure } from "../postings/JobsPageQuery";
import { AsyncState } from "../../ui/AsyncState";

export type DetailConnectionData<Node> = {
  readonly edges: ReadonlyArray<{ readonly node: Node }>;
  readonly totalCount: number;
  readonly pageInfo: { readonly hasNextPage: boolean; readonly endCursor?: string | null };
  readonly error?: { readonly code: string } | null;
};

export function DetailConnection<Node>(props: {
  title: string; moreLabel: string; layout?: "cards" | "chips"; connection: DetailConnectionData<Node> | undefined;
  onMore: (cursor?: string | null) => Promise<void>; children: (node: Node) => JSX.Element;
}) {
  const [pending, setPending] = createSignal(false);
  const [failure, setFailure] = createSignal<JobsFailure>();
  // Memoize by code, not by the response object: pending changes and a repeated
  // failed response must not mint new diagnostic IDs for the same visible error.
  const code = createMemo(() => props.connection?.error?.code);
  const connectionFailure = createMemo<JobsFailure | undefined>(() => {
    const value = code();
    if (!value) return undefined;
    if (value === "FORBIDDEN") return { kind: "forbidden" };
    if (["INVALID_CURSOR", "INVALID_PAGE", "INVALID_INPUT", "INVALID_FILTER", "UNKNOWN_SKILL"].includes(value)) return { kind: "validation" };
    return jobsFailure(value);
  });
  const activeFailure = () => failure() ?? connectionFailure();
  let disposed = false;
  onCleanup(() => { disposed = true; });
  async function load(restart = false) {
    if (pending()) return;
    setPending(true); setFailure(undefined);
    try { await props.onMore(restart ? undefined : props.connection?.pageInfo.endCursor); }
    catch (error) { if (!disposed) setFailure(jobsFailure(error)); }
    finally { if (!disposed) setPending(false); }
  }
  return (
    <section aria-label={props.title} aria-busy={pending() ? "true" : "false"}>
      <div class="mb-4 flex items-baseline gap-2">
        <h2 class="text-xl">{props.title}</h2>
        <p class="text-muted-foreground tabular-nums" role="status" aria-live="polite">{props.connection?.totalCount ?? 0}개{pending() ? " · 불러오는 중…" : ""}</p>
      </div>
      <ul class={props.layout === "chips" ? "flex flex-wrap gap-2" : "grid gap-4"}>
        <For each={props.connection?.edges ?? []}>{edge => <li>{props.children(edge.node)}</li>}</For>
      </ul>
      {!props.connection?.edges.length && !failure() && !props.connection?.error && <p class="text-muted-foreground">아직 표시할 항목이 없어요.</p>}
      <div class="mt-4 empty:hidden">
        {activeFailure()?.kind === "validation"
          ? <div role="status" class="grid justify-items-start gap-2"><p>목록을 새로 불러와 주세요.</p><Button variant="secondary" disabled={pending()} onClick={() => void load(true)}>처음부터 다시 불러오기</Button></div>
          : activeFailure() && <AsyncState state={activeFailure()!.kind} correlationId={activeFailure()?.correlationId} onRetry={() => void load()} />}
        {props.connection?.pageInfo.hasNextPage && !failure() && !props.connection?.error && <Button variant="secondary" class="w-full" loading={pending()} onClick={() => void load()}>{pending() ? "불러오는 중…" : props.moreLabel}</Button>}
      </div>
    </section>
  );
}

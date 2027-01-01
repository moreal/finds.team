import { createEffect, createMemo, createSignal, onCleanup, onSettled } from "solid-js";
import { useRelayEnvironment } from "../../relay/RelayRoot";
import { Button } from "../../ui/Button";
import { VirtualList } from "../../ui/virtual/VirtualList";
import { ConnectionList } from "./ConnectionList";
import { JobCard } from "./JobCard";
import { fetchJobs, jobsFailure, jobsConnectionFailure, jobsOperation, readJobs, type JobsVariables, type JobsFailure } from "./JobsPageQuery";
import { AsyncState } from "../../ui/AsyncState";

export function JobsConnection(props: { variables: JobsVariables; failure?: JobsFailure; constraints: string; onClear: () => void }) {
  const environment = useRelayEnvironment();
  const [revision, setRevision] = createSignal(0);
  const [pending, setPending] = createSignal(false);
  const [failure, setFailure] = createSignal(props.failure);
  const [enhanced, setEnhanced] = createSignal(false);
  let list!: HTMLDivElement;
  let disposed = false;
  const data = createMemo(() => { revision(); return readJobs(environment(), props.variables); });
  onCleanup(() => { disposed = true; });
  createEffect(() => props.variables, variables => {
    setFailure(props.failure);
    setPending(false);
    setEnhanced(false);
    const operation = jobsOperation(variables);
    const retained = environment().retain(operation);
    const subscription = environment().subscribe(environment().lookup(operation.fragment), () => setRevision(value => value + 1));
    return () => { retained.dispose(); subscription.dispose(); };
  });
  onSettled(() => {
    const observer = new ResizeObserver(() => {
      if (data().items.length > 40 && list.scrollHeight > window.innerHeight * 3 && !list.contains(document.activeElement)) setEnhanced(true);
    });
    observer.observe(list);
    return () => observer.disconnect();
  });
  async function loadMore(retry = false) {
    if (pending()) return;
    const variables = props.variables;
    setPending(true);
    setFailure(undefined);
    try {
      await fetchJobs(environment(), { ...variables, ...(retry ? {} : { after: data().connection?.pageInfo.endCursor }) }, true);
      if (!disposed && variables === props.variables) {
        const code = readJobs(environment(), variables).connection?.error?.code;
        if (code) setFailure(jobsConnectionFailure(code));
      }
    } catch (error) { if (!disposed && variables === props.variables) setFailure(jobsFailure(error)); }
    finally { if (!disposed && variables === props.variables) { setPending(false); setRevision(value => value + 1); } }
  }
  const hasError = () => !!failure() || !!data().connection?.error;
  const state = () => data().items.length ? pending() ? "pagination-pending" : "data"
    : pending() ? "pending" : hasError() ? failure()?.kind ?? (data().connection?.error?.code === "FORBIDDEN" ? "forbidden" : "error") : props.constraints ? "filtered-empty" : "empty";
  return <section aria-label="검색 결과">
    <div class="mb-4 flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
      <p class="text-lg font-semibold tabular-nums" role="status" aria-live="polite">{hasError() && !data().items.length ? "결과를 확인할 수 없어요." : `${(data().connection?.totalCount ?? 0).toLocaleString("ko-KR")}개의 공고`}</p>
      {data().items.length > 0 && <p class="text-sm text-muted-foreground">최근 업데이트순</p>}
    </div>
    <div ref={list}>
      <ConnectionList state={state()} items={data().items} renderItem={item => <JobCard item={item} />}
        constraints={props.constraints} correlationId={failure()?.correlationId} onClearFilters={props.onClear} onRetry={() => void loadMore(true)}
        hasNextPage={data().connection?.pageInfo.hasNextPage} onLoadMore={() => void loadMore()}
        renderItems={enhanced() ? () => <VirtualList items={data().items} enabled estimateSize={() => 220} getKey={item => item.id}>
          {item => <JobCard item={item()} />}
        </VirtualList> : undefined} />
    </div>
    {hasError() && data().items.length > 0 && (failure()?.kind === "validation"
      ? <AsyncState state="validation" onClearFilters={props.onClear} />
      : <div role="status" class="mt-4 grid justify-items-start gap-2 rounded-xl border bg-card p-5"><p>다음 공고를 불러오지 못했어요. 기존 결과는 유지돼요.</p>
      {failure()?.correlationId && <p>문의 번호: <code>{failure()!.correlationId}</code></p>}
      <Button variant="secondary" onClick={() => void loadMore()}>다시 시도</Button></div>)}
  </section>;
}

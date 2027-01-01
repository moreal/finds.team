import { useRouter } from "@tanstack/solid-router";
import { createMemo } from "solid-js";
import { AsyncState } from "../../ui/AsyncState";
import { Link } from "../../ui/Link";
import { BackToJobs, Page, PageTitle } from "../../ui/Page";
import type { Environment, GraphQLTaggedNode, Variables } from "relay-runtime";
import { fetchDetail } from "../../relay/fragments";
import { jobsFailure, type JobsFailure } from "../postings/JobsPageQuery";

export function DetailNotFound() {
  return <Page width="narrow" class="grid gap-4"><PageTitle>찾을 수 없어요.</PageTitle><p>주소를 확인하거나 다른 채용 공고를 둘러보세요.</p><Link look="button" class="justify-self-start no-underline" href="/jobs">채용 공고 둘러보기</Link></Page>;
}
export function DetailPending() {
  return <Page class="grid gap-6"><PageTitle>채용 정보</PageTitle><AsyncState state="pending" /></Page>;
}
export function DetailError(props: { error: unknown }) {
  const router = useRouter();
  // Solid serializes the memo's initial value for hydration. Re-renders reuse
  // the same reference; only a different caught error creates a new diagnostic.
  const failure = createMemo(() => jobsFailure(props.error));
  return <Page class="grid gap-6"><PageTitle>채용 정보</PageTitle><AsyncState state={failure().kind} correlationId={failure().correlationId} onRetry={() => void router.invalidate()} /></Page>;
}
export function DetailFailure(props: { failure: JobsFailure }) {
  const router = useRouter();
  return <Page class="grid gap-6"><BackToJobs /><PageTitle>채용 정보</PageTitle>
    <AsyncState state={props.failure.kind} correlationId={props.failure.correlationId} onRetry={() => void router.invalidate()} />
  </Page>;
}
export async function loadDetail(environment: Environment, query: GraphQLTaggedNode, variables: Variables) {
  try { await fetchDetail(environment, query, variables); return undefined; }
  catch (error) { return jobsFailure(error); }
}
export function detailHead(title: string, description: string, path: string) {
  return { meta: [{ title: `${title} | finds.team` }, { name: "description", content: description }], links: [{ rel: "canonical", href: `https://finds.team${path}` }] };
}

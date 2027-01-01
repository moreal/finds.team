import { createFileRoute, useLocation, useRouter } from "@tanstack/solid-router";
import { createMemo, createSignal, For, onSettled } from "solid-js";
import { FilterBuilder, jobSearchFromForm } from "../../features/postings/FilterBuilder";
import { JobSearch } from "../../features/postings/JobSearch";
import { JobsConnection } from "../../features/postings/JobsConnection";
import { loadJobsPage, readJobs } from "../../features/postings/JobsPageQuery";
import { parseJobSearch, serializeJobSearch } from "../../features/postings/filterCodec";
import { loadCompanies, searchSkills } from "../../features/postings/filterOptions";
import { describeConstraint, type FilterNames } from "../../features/postings/vocabulary";
import { useRelayEnvironment } from "../../relay/RelayRoot";
import { AsyncState } from "../../ui/AsyncState";
import { CloseIcon, FilterIcon } from "../../ui/icons";
import { Link } from "../../ui/Link";
import { Page, PageTitle } from "../../ui/Page";
import { BottomSheet } from "../../ui/BottomSheet";

function searchString(search: Record<string, unknown>) {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(search)) {
    for (const entry of Array.isArray(value) ? value : [value]) params.append(key, String(entry));
  }
  return params.toString();
}

export const Route = createFileRoute("/jobs/")({
  validateSearch: (search: Record<string, unknown>) => {
    const validated = new URLSearchParams(parseJobSearch(searchString(search)).canonicalSearch);
    const values: Record<string, string | string[]> = {};
    for (const key of new Set(validated.keys())) {
      const entries = validated.getAll(key);
      values[key] = entries.length > 1 ? entries : entries[0];
    }
    return values;
  },
  loaderDeps: ({ search }) => ({ canonicalSearch: parseJobSearch(searchString(search)).canonicalSearch }),
  loader: ({ context, location }) => loadJobsPage(context.relayEnvironment, location.searchStr),
  staleTime: Infinity,
  head: ({ loaderData }) => ({
    meta: [{ title: "채용 공고 | finds.team" }, { name: "description", content: "직무, 기술, 회사와 근무 방식으로 나에게 맞는 채용 공고를 찾아보세요." }, ...(loaderData?.noindex ? [{ name: "robots", content: "noindex, follow" }] : [])],
    links: [{ rel: "canonical", href: `https://finds.team/jobs${loaderData?.canonicalSearch ?? ""}` }],
  }),
  pendingComponent: () => <Page width="wide"><div class="mb-6"><PageTitle>채용 공고</PageTitle></div><AsyncState state="pending" /></Page>,
  component: JobsPage,
});

function JobsPage() {
  const result = Route.useLoaderData();
  const environment = useRelayEnvironment();
  const router = useRouter();
  const location = useLocation();
  const [open, setOpen] = createSignal(false);
  let searchForm!: HTMLFormElement;
  const filterState = createMemo(() => parseJobSearch(location().searchStr).state);
  const corrections = () => {
    const state = location().state as { jobsCorrections?: string[] };
    return (state.jobsCorrections ?? result().corrections).join(" ");
  };
  const names = createMemo<FilterNames>(() => {
    const { items } = readJobs(environment(), result().variables);
    const skills = items.flatMap(item => item.classification?.skills ?? []);
    return {
      skills: new Map(skills.flatMap(({ skill }) => skill ? [[skill.slug, skill.displayName] as const] : [])),
      company: filterState().siteId ? items[0]?.careerSite.displayName : undefined,
    };
  });
  const constraints = () => [...new URLSearchParams(result().canonicalSearch)].filter(([key]) => key !== "order");
  const activeFilters = () => constraints().filter(([key]) => key !== "q").length;
  function remove(index: number) {
    const [removedKey, removedValue] = constraints()[index];
    const next = new URLSearchParams([...new URLSearchParams(result().canonicalSearch)].filter(([key, value]) => key !== removedKey || value !== removedValue)).toString();
    return `/jobs${next ? `?${next}` : ""}`;
  }
  function navigate(search: string, corrections: string[] = []) {
    setOpen(false);
    void router.navigate({ href: `/jobs${search}`, resetScroll: false,
      state: previous => ({ ...previous, jobsCorrections: corrections }),
    });
  }
  function applyFilters(data: FormData) {
    data.set("q", String(new FormData(searchForm).get("q") ?? ""));
    const parsed = jobSearchFromForm(data);
    navigate(parsed.canonicalSearch, parsed.corrections);
  }
  onSettled(() => {
    if (window.location.search !== result().canonicalSearch) {
      // Repair the address without reloading the already validated operation.
      router.history.replace(`/jobs${result().canonicalSearch}`, router.history.location.state);
    }
  });
  const filters = () => <FilterBuilder state={filterState()} names={names()} onApply={applyFilters}
    searchSkills={query => searchSkills(environment(), query)} loadCompanies={() => loadCompanies(environment())} />;
  return <Page width="wide">
    <div class="mb-6 grid gap-2">
      <PageTitle>다음 기회를 발견하세요.</PageTitle>
      <p class="text-muted-foreground">관심 있는 기술과 일하는 방식으로 채용 공고를 찾아보세요.</p>
    </div>
    <div class="mb-6 grid gap-3">
      <JobSearch ref={form => { searchForm = form; }} state={filterState()} onSearch={text => navigate(serializeJobSearch({ ...filterState(), text }))} />
      <div class="md:hidden noscript:hidden">
        <BottomSheet trigger={<><FilterIcon />필터{activeFilters() ? ` ${activeFilters()}` : ""}</>} triggerLabel={activeFilters() ? `필터 열기, ${activeFilters()}개 적용됨` : "필터 열기"}
          title="공고 필터" closeLabel="필터 닫기" open={open()} onOpenChange={setOpen}>{filters()}</BottomSheet>
      </div>
      <p role="status" aria-live="polite" aria-atomic="true" class="text-muted-foreground empty:hidden">{corrections()}</p>
    </div>
    <div class="grid items-start gap-8 md:grid-cols-[17rem_minmax(0,1fr)]">
      <aside class="hidden rounded-xl border bg-card p-5 md:block noscript:block" aria-label="공고 필터">
        <h2 class="mb-4 text-lg">필터</h2>
        {filters()}
      </aside>
      <div>
        {constraints().length > 0 && <div class="mb-5 flex flex-wrap items-center gap-2">
          <ul class="flex flex-wrap gap-2" aria-label="적용한 조건"><For each={constraints()}>{([key, value], index) => (
            <li><Link look="chip" href={remove(index())}>{describeConstraint(key, value, names())}<span class="sr-only"> 해제</span><CloseIcon /></Link></li>
          )}</For></ul>
          {constraints().length > 1 && <Link href="/jobs" class="px-2 text-sm">모두 해제</Link>}
        </div>}
        <JobsConnection variables={result().variables} failure={result().failure} constraints={constraints().map(([key, value]) => describeConstraint(key, value, names())).join(" · ")} onClear={() => navigate("")} />
      </div>
    </div>
  </Page>;
}

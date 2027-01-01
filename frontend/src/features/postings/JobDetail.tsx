import { For } from "solid-js";
import { jobCard, jobDetail } from "../../relay/DiscoveryOperations";
import { useFragment } from "../../relay/fragments";
import type { DiscoveryOperations_jobDetail$key } from "../../__generated__/DiscoveryOperations_jobDetail.graphql";
import type { DiscoveryOperations_job$key } from "../../__generated__/DiscoveryOperations_job.graphql";
import { formatKoreanDate } from "~/lib/format";
import { Badge } from "../../ui/Badge";
import { Card } from "../../ui/Card";
import { Facts } from "../../ui/Facts";
import { ExternalIcon } from "../../ui/icons";
import { Link } from "../../ui/Link";
import { BackToJobs, Page, PageTitle } from "../../ui/Page";
import { knownLabel } from "./vocabulary";

const levels = [{ level: "REQUIRED", label: "필수 기술" }, { level: "PREFERRED", label: "우대 기술" }, { level: "MENTIONED", label: "언급된 기술" }];

export function JobDetail(props: { job: DiscoveryOperations_jobDetail$key }) {
  const detail = useFragment(jobDetail, () => props.job);
  const job = useFragment<DiscoveryOperations_job$key>(jobCard, detail);
  const open = () => job().status === "OPEN";
  const groups = () => levels.map(({ level, label }) => ({ label, skills: job().classification?.skills.filter(skill => skill.level === level) ?? [] }))
    .filter(group => group.skills.length > 0);
  return (
    <Page class="pb-32 md:pb-16">
      <BackToJobs />
      <header class="mb-8 grid justify-items-start gap-2">
        <Badge tone={open() ? "success" : "neutral"}>{open() ? "채용 중" : "마감"}</Badge>
        <PageTitle>{job().title}</PageTitle>
        <Link class="text-lg font-medium" href={`/companies/${encodeURIComponent(job().careerSite.slug)}`}>{job().careerSite.displayName}</Link>
      </header>
      <div class="grid items-start gap-8 md:grid-cols-[minmax(0,1fr)_18rem]">
        <Card class="md:sticky md:top-6 md:order-last">
          <Facts items={[
            ["고용 형태", knownLabel("employment", job().classification?.employment?.value) ?? detail().employmentHint ?? "정보 없음"],
            ["근무 지역", job().classification?.location?.displayName ?? detail().locationHint ?? "정보 없음"],
            ["근무 방식", knownLabel("remote", job().classification?.remote?.value) ?? detail().remoteHint ?? "정보 없음"],
            ["업데이트", <time datetime={detail().sourceUpdatedAt ?? job().updatedAt}>{formatKoreanDate(detail().sourceUpdatedAt ?? job().updatedAt)}</time>],
            ["마감일", detail().closedAt && <time datetime={detail().closedAt!}>{formatKoreanDate(detail().closedAt!)}</time>],
          ]} />
          <div class="max-md:fixed max-md:inset-x-0 max-md:bottom-0 max-md:z-40 max-md:border-t max-md:bg-card max-md:px-4 max-md:py-3">
            <Link look="button" class="w-full no-underline" href={job().canonicalUrl} target="_blank">지원하기<span class="text-sm font-normal">외부 채용 사이트</span><ExternalIcon /></Link>
          </div>
        </Card>
        <div class="grid gap-8">
          <For each={groups()}>{group => (
            <section aria-label={group.label}>
              <h2 class="mb-3 text-lg">{group.label}</h2>
              <ul class="flex flex-wrap gap-2"><For each={group.skills}>{item => (
                <li>{item.skill ? <Link look="chip" href={`/skills/${encodeURIComponent(item.skill.slug)}`}>{item.skill.displayName}</Link> : <Badge class="min-h-10 px-4">{item.text}</Badge>}</li>
              )}</For></ul>
            </section>
          )}</For>
          <section aria-label="공고 내용">
            <h2 class="mb-3 text-lg">공고 내용</h2>
            <p class="max-w-prose leading-7 whitespace-pre-wrap">{detail().descriptionText}</p>
          </section>
          <p class="border-t pt-4 text-sm text-muted-foreground tabular-nums">
            finds.team이 <time datetime={detail().firstSeenAt}>{formatKoreanDate(detail().firstSeenAt)}</time>에 처음, <time datetime={detail().lastSeenAt}>{formatKoreanDate(detail().lastSeenAt)}</time>에 마지막으로 확인했어요.
          </p>
        </div>
      </div>
    </Page>
  );
}

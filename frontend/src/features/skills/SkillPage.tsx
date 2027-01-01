import type { DiscoveryOperations_skill$key } from "../../__generated__/DiscoveryOperations_skill.graphql";
import { skillPage, skillQuery } from "../../relay/DiscoveryOperations";
import { fetchDetail, useFragment } from "../../relay/fragments";
import { useRelayEnvironment } from "../../relay/RelayRoot";
import { Card } from "../../ui/Card";
import { Facts } from "../../ui/Facts";
import { Link } from "../../ui/Link";
import { BackToJobs, Page, PageTitle } from "../../ui/Page";
import { DetailConnection } from "../discovery/DetailConnection";
import { FragmentPostingCard } from "../postings/FragmentPostingCard";

export function SkillPage(props: { skill: DiscoveryOperations_skill$key }) {
  const skill = useFragment(skillPage, () => props.skill);
  const environment = useRelayEnvironment();
  function more(kind: "companies" | "postings" | "related", cursor?: string | null) {
    return fetchDetail(environment(), skillQuery, {
      slug: skill().slug, first: 20, companiesFirst: 20, relatedFirst: 20,
      includeCompanies: kind === "companies", includePostings: kind === "postings", includeRelated: kind === "related",
      ...(kind === "companies" ? { companiesAfter: cursor } : kind === "postings" ? { after: cursor } : { relatedAfter: cursor }),
    }, true);
  }
  return (
    <Page>
      <BackToJobs />
      <header class="mb-8 grid gap-4">
        <div>
          <p class="text-muted-foreground">기술로 찾는 기회</p>
          <PageTitle>#{skill().displayName}</PageTitle>
        </div>
        <Card><Facts items={[
          ["필수 기술 공고", `${skill().requirementCounts.required}개`],
          ["우대 기술 공고", `${skill().requirementCounts.preferred}개`],
          ["언급된 공고", `${skill().requirementCounts.mentioned}개`],
        ]} /></Card>
      </header>
      <div class="grid items-start gap-8 md:grid-cols-[minmax(0,1fr)_18rem]">
        <DetailConnection title="채용 중인 공고" moreLabel="공고 더 보기" connection={skill().openPostings} onMore={cursor => more("postings", cursor)}>
          {job => <FragmentPostingCard job={job} />}
        </DetailConnection>
        <div class="grid gap-8">
          <DetailConnection title="관련 회사" moreLabel="회사 더 보기" layout="chips" connection={skill().companies} onMore={cursor => more("companies", cursor)}>
            {company => <Link look="chip" href={`/companies/${encodeURIComponent(company.slug)}`}>{company.displayName}</Link>}
          </DetailConnection>
          <DetailConnection title="관련 기술" moreLabel="기술 더 보기" layout="chips" connection={skill().relatedSkills} onMore={cursor => more("related", cursor)}>
            {related => <Link look="chip" href={`/skills/${encodeURIComponent(related.slug)}`}>#{related.displayName}</Link>}
          </DetailConnection>
        </div>
      </div>
    </Page>
  );
}

import type { DiscoveryOperations_company$key } from "../../__generated__/DiscoveryOperations_company.graphql";
import { companyPage, companyQuery } from "../../relay/DiscoveryOperations";
import { fetchDetail, useFragment } from "../../relay/fragments";
import { useRelayEnvironment } from "../../relay/RelayRoot";
import { formatKoreanDate } from "~/lib/format";
import { ExternalIcon } from "../../ui/icons";
import { Link } from "../../ui/Link";
import { BackToJobs, Page, PageTitle } from "../../ui/Page";
import { DetailConnection } from "../discovery/DetailConnection";
import { FragmentPostingCard } from "../postings/FragmentPostingCard";

export function CompanyPage(props: { company: DiscoveryOperations_company$key }) {
  const company = useFragment(companyPage, () => props.company);
  const environment = useRelayEnvironment();
  return (
    <Page>
      <BackToJobs />
      <header class="mb-8 flex flex-wrap items-end justify-between gap-4">
        <div>
          <p class="text-muted-foreground">회사</p>
          <PageTitle>{company().displayName}</PageTitle>
          {company().crawlSummary?.finishedAt && <p class="mt-2 text-sm text-muted-foreground">최근 확인 <time class="tabular-nums" datetime={company().crawlSummary!.finishedAt!}>{formatKoreanDate(company().crawlSummary!.finishedAt!)}</time></p>}
        </div>
        <Link look="button-secondary" class="no-underline" href={company().canonicalBaseUrl} target="_blank">회사 채용 사이트<ExternalIcon /></Link>
      </header>
      <DetailConnection title="채용 중인 공고" moreLabel="공고 더 보기" connection={company().openPostings}
        onMore={after => fetchDetail(environment(), companyQuery, { slug: company().slug, first: 20, after, orderBy: "UPDATED_DESC" }, true)}>
        {job => <FragmentPostingCard job={job} />}
      </DetailConnection>
    </Page>
  );
}

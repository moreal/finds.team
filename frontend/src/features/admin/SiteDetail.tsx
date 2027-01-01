import type { JSX } from '@solidjs/web';
import { For } from 'solid-js';
import type { AdminOperationsHistoryQuery } from '../../__generated__/AdminOperationsHistoryQuery.graphql';
import type { AdminOperations_crawl$key } from '../../__generated__/AdminOperations_crawl.graphql';
import { crawl } from '../../relay/AdminOperations';
import { readFragment } from '../../relay/fragments';
import { useRelayEnvironment } from '../../relay/RelayRoot';
import { Badge } from '../../ui/Badge';
import { Section } from '../../ui/Card';
import { Facts } from '../../ui/Facts';
import { Link } from '../../ui/Link';
import { formatInterval, formatTimestamp } from '~/lib/format';
export function SiteDetail(props: { site: NonNullable<AdminOperationsHistoryQuery['response']['careerSite']>; children?: JSX.Element }) {
  const environment = useRelayEnvironment();
  const outcome = () => props.site.crawlSummary?.outcome;
  return <>
    <Section title={props.site.displayName}>
      <Badge tone={outcome() === 'FAILED' ? 'danger' : outcome() === 'SUCCESS' ? 'success' : 'neutral'}>{outcome() === 'FAILED' ? '최근 수집 실패' : outcome() === 'SUCCESS' ? '최근 수집 성공' : '완료된 수집 없음'}</Badge>
      <Facts items={[
        ['공급자', props.site.provider],
        ['수집 활성화', props.site.enabled ? '활성' : '비활성'],
        ['성공 후 수집 간격', formatInterval(props.site.successfulIntervalSeconds)],
        ['최근 완료', props.site.crawlSummary?.finishedAt ? formatTimestamp(props.site.crawlSummary.finishedAt) : '기록 없음'],
      ]} />
      <Facts items={[['채용 페이지', props.site.canonicalBaseUrl]]} />
      <Link class="self-start" href={`/admin/audit?atCareerSite=${encodeURIComponent(props.site.id)}`}>이 사이트 변경 감사 기록</Link>
    </Section>
    {props.children}
    <section class="grid gap-4"><h2 class="text-xl">수집 기록</h2>{!props.site.crawlHistory.edges.length && <p class="text-muted-foreground">수집 기록이 없어요.</p>}
      <ol class="grid gap-3"><For each={props.site.crawlHistory.edges}>{edge => {
        const run = () => readFragment<AdminOperations_crawl$key>(environment(), crawl, edge.node);
        const counts = () => run().counts;
        return <li class="grid gap-3 rounded-xl border bg-card p-5">
          <div class="flex flex-wrap items-center gap-3">
            <h3><Badge tone={run().outcome === 'FAILED' ? 'danger' : run().outcome === 'SUCCESS' ? 'success' : 'action'}>{run().outcome === 'FAILED' ? '실패' : run().outcome === 'SUCCESS' ? '성공' : '실행 중'}</Badge></h3>
            <p class="text-sm text-muted-foreground tabular-nums"><time datetime={run().startedAt}>{formatTimestamp(run().startedAt)}</time> → {run().finishedAt ? <time datetime={run().finishedAt!}>{formatTimestamp(run().finishedAt!)}</time> : '진행 중'}</p>
          </div>
          {run().error && <p role="note" class="font-mono text-sm text-destructive">{run().error!.code}</p>}
          <Facts class="grid-cols-[repeat(auto-fit,minmax(4.5rem,1fr))]" items={[
            ['가져옴', `${counts().fetched}`], ['신규', `${counts().inserted}`], ['수정', `${counts().updated}`], ['확인', `${counts().touched}`],
            ['누락', `${counts().missing}`], ['마감', `${counts().closed}`], ['재개', `${counts().reopened}`],
          ]} />
        </li>;
      }}</For></ol>
    </section>
  </>;
}

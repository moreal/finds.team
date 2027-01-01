import { TextField } from '../../ui/TextField';
import { Button } from '../../ui/Button';
import { Link } from '../../ui/Link';
import { Select } from '../../ui/Select';
import { auditActions, isAuditAction } from './auditVocabulary';
export type AuditSearch = { actorUserId?: string; action?: string; atCareerSite?: string; targetType?: string; targetId?: string; from?: string; until?: string };
export function auditSearch(input: Record<string, unknown>): AuditSearch {
  const output: AuditSearch = {};
  for (const key of ['actorUserId', 'action', 'atCareerSite', 'targetType', 'targetId', 'from', 'until'] as const) {
    const value = input[key];
    if (typeof value !== 'string' || !value.trim()) continue;
    if (key === 'action' && !isAuditAction(value)) continue;
    const timestamp = /^\d{4}-\d\d-\d\dT\d\d:\d\d(?::\d\d(?:\.\d+)?)?$/.test(value) ? `${value}Z` : value;
    if ((key === 'from' || key === 'until') && !Number.isFinite(Date.parse(timestamp))) continue;
    output[key] = key === 'from' || key === 'until' ? new Date(timestamp).toISOString() : value.trim();
  }
  return output;
}
export function AuditFilters(props: { search: AuditSearch }) {
  return (
    <form class="grid items-end gap-4 rounded-xl border bg-card p-5 sm:grid-cols-2 lg:grid-cols-3" action="/admin/audit" method="get">
      <Select label="작업" name="action" value={props.search.action ?? ''}
        options={[{ value: '', label: '모든 작업' }, ...Object.entries(auditActions).map(([value, label]) => ({ value, label }))]} />
      <TextField label="시작 시각 (UTC)" name="from" type="datetime-local" value={props.search.from?.slice(0, 16) ?? ''} />
      <TextField label="종료 시각 (UTC)" name="until" type="datetime-local" value={props.search.until?.slice(0, 16) ?? ''} />
      <TextField label="행위자 ID" name="actorUserId" value={props.search.actorUserId ?? ''} />
      <TextField label="대상 유형" name="targetType" value={props.search.targetType ?? ''} />
      <TextField label="대상 ID" name="targetId" value={props.search.targetId ?? ''} />
      <div class="grid gap-2 sm:col-span-full">
        <TextField label="사이트 ID" name="atCareerSite" value={props.search.atCareerSite ?? ''}
          hint="이 사이트 자체의 변경 기록만 조회해요. 대상 유형·ID와 함께 사용할 수 없어요." />
      </div>
      <div class="flex flex-wrap gap-2 sm:col-span-full">
        <Button type="submit">필터 적용</Button>
        <Link look="button-secondary" class="no-underline" href="/admin/audit">필터 초기화</Link>
      </div>
    </form>
  );
}

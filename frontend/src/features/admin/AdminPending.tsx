import { Page } from '../../ui/Page';
import { Skeleton } from '../../ui/Skeleton';
export function AdminPending() {
  return <Page class="grid gap-4" aria-busy="true"><p role="status">접근 권한과 데이터를 확인하고 있어요.</p><Skeleton shape="card" /><Skeleton shape="card" /></Page>;
}

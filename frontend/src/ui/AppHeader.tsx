import { Link } from "./Link";

const navLink = "min-h-11 px-3 text-base text-muted-foreground no-underline hover:text-foreground hover:no-underline aria-[current=page]:font-semibold aria-[current=page]:text-foreground";

export function AppHeader(props: { pathname: string }) {
  const current = (path: string) => props.pathname === path || props.pathname.startsWith(`${path}/`) ? "page" as const : undefined;
  return (
    <header class="border-b bg-card print:hidden">
      <a href="#content" class="sr-only focus:not-sr-only focus:absolute focus:z-50 focus:m-2 focus:rounded-md focus:bg-card focus:px-4 focus:py-2">본문으로 건너뛰기</a>
      <div class="mx-auto flex min-h-14 max-w-7xl items-center justify-between gap-4 px-4 sm:px-6">
        <Link href="/jobs" look="quiet" class="inline-flex min-h-11 items-center text-lg font-bold tracking-tight hover:no-underline">finds.team</Link>
        <nav aria-label="주요 메뉴" class="-mr-3 flex">
          <Link href="/jobs" class={navLink} aria-current={current("/jobs")}>채용 공고</Link>
          <Link href="/account/security" class={navLink} aria-current={current("/account")}>내 계정</Link>
        </nav>
      </div>
    </header>
  );
}

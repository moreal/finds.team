import { createRoute } from "@tanstack/solid-router";
import { createSignal } from "solid-js";
import { Button } from "../../ui/Button";
import { Link } from "../../ui/Link";
import { TextField } from "../../ui/TextField";
import { Badge } from "../../ui/Badge";
import { IconButton } from "../../ui/IconButton";
import { Alert } from "../../ui/Alert";
import { Section } from "../../ui/Card";
import { Combobox, MultiCombobox } from "../../ui/Combobox";
import { Dialog } from "../../ui/Dialog";
import { CloseIcon } from "../../ui/icons";
import { Page, PageTitle } from "../../ui/Page";
import { Popover } from "../../ui/Popover";
import { Select } from "../../ui/Select";
import { BottomSheet } from "../../ui/BottomSheet";
import { Tabs } from "../../ui/Tabs";
import { Tooltip } from "../../ui/Tooltip";
import { Skeleton } from "../../ui/Skeleton";
import { AsyncState } from "../../ui/AsyncState";
import { Route as rootRoute } from "../__root";

const row = "flex flex-wrap items-center gap-3";
const columns = "grid gap-6 sm:grid-cols-2 lg:grid-cols-3";
const skills = [{ value: "typescript", label: "TypeScript" }, { value: "kotlin", label: "Kotlin" }, { value: "rust", label: "Rust" }];

// Explicitly typed against the root because production generation excludes
// this route from FileRoutesByPath. __dev is pathless, so the URL is /ui.
export const Route = createRoute({ getParentRoute: () => rootRoute, path: "/ui", component: UiCatalog });

function UiCatalog() {
  const [count, setCount] = createSignal(128);
  const [loading, setLoading] = createSignal(false);
  const [order, setOrder] = createSignal("NEWEST");
  const [skill, setSkill] = createSignal("");
  const [chosen, setChosen] = createSignal<string[]>(["typescript"]);
  const [tab, setTab] = createSignal("summary");
  return (
    <Page width="wide" class="grid gap-6">
      <header class="grid gap-2">
        <p class="text-muted-foreground">finds.team · 개발 전용</p>
        <PageTitle>컴포넌트 카탈로그</PageTitle>
        <p>따뜻한 종이, 선명한 글자, 명확한 행동.</p>
      </header>
      <Section title="버튼과 링크">
        <div class={row}>
          <Button>공고 보기</Button><Button variant="secondary">필터 적용</Button><Button variant="ghost">초기화</Button><Button variant="danger">패스키 삭제</Button>
          <Button disabled>사용 불가</Button><Button loading>저장 중</Button><Button size="dense">간결한 버튼</Button>
          <IconButton label="필터 닫기"><CloseIcon /></IconButton><Link href="https://example.com" target="_blank">채용 페이지</Link>
        </div>
        <div class={row}><Button variant="secondary">새로운 기회를 발견하기 위해 선택한 모든 검색 조건을 적용하기</Button></div>
        <p class="text-muted-foreground">Tab으로 초점을 이동하고 버튼을 눌러 상호작용 상태를 확인하세요.</p>
      </Section>
      <Section title="입력 필드">
        <div class={columns}>
          <TextField label="검색어" placeholder="직무, 기술, 회사" hint="관심 있는 키워드를 입력하세요." />
          <TextField label="이메일" type="email" autocomplete="email" hint="업무용 이메일을 입력하세요." error="이메일 형식을 확인하세요." value="잘못된 이메일" />
          <TextField label="사용할 수 없는 입력" disabled value="잠긴 값" />
          <Select label="정렬" value={order()} onChange={setOrder} options={[{ value: "NEWEST", label: "최신 등록순" }, { value: "RECENTLY_UPDATED", label: "최근 업데이트순" }]} />
          <Combobox label="기술 하나 고르기" options={skills} value={skill()} onChange={setSkill} placeholder="기술 이름" />
          <MultiCombobox label="기술 여러 개 고르기" options={skills} values={chosen()} onChange={setChosen} placeholder="기술 이름" hint={chosen().join(", ")} />
        </div>
      </Section>
      <Section title="겹쳐 뜨는 화면">
        <div class={row}>
          <Dialog trigger="최종 삭제 확인 예시" title="패스키를 삭제할까요?" description="이 작업은 되돌릴 수 없어요." closeLabel="취소" actions={<Button variant="danger-confirm">삭제 확인</Button>} />
          <BottomSheet trigger="필터 열기" triggerLabel="필터 시트 열기" title="필터" closeLabel="필터 시트 닫기"><p>좁은 화면에서 보조 조작을 담아요.</p></BottomSheet>
          <Popover trigger="수집 기준 보기" title="수집 기준"><p>공식 채용 페이지에서 가져와요.</p></Popover>
          <Tooltip label="업데이트 시각" content="마지막으로 확인한 시각이에요." />
        </div>
      </Section>
      <Section title="탭">
        <Tabs label="공고 정보" value={tab()} onChange={setTab} tabs={[{ value: "summary", label: "요약", content: <p>공고 요약이에요.</p> }, { value: "skills", label: "기술", content: <p>요구 기술이에요.</p> }]} />
      </Section>
      <Section title="상태와 숫자">
        <div class={row}>
          <Badge>대기</Badge><Badge tone="outline">백엔드</Badge><Badge tone="action">신규</Badge><Badge tone="success">완료</Badge><Badge tone="warning">지연</Badge><Badge tone="danger">실패</Badge>
          <output class="min-w-[4ch] text-lg tabular-nums" aria-label="공고 수">{count()}</output><Button variant="secondary" onClick={() => setCount(value => value + 1)}>공고 수 늘리기</Button>
        </div>
        <Alert>요청을 마치지 못했어요. 다시 시도해 주세요.</Alert>
      </Section>
      <Section title="스켈레톤">
        <div class={columns}><Skeleton shape="card" /><div class="grid content-start gap-3"><Skeleton shape="circle" /><Skeleton /><Skeleton /></div></div>
      </Section>
      <Section title="데이터 상태">
        <div class={columns}>
          <article class="grid content-start gap-3"><h3>처음 불러오기</h3><AsyncState state="pending" /></article>
          <article class="grid content-start gap-3"><h3>더 불러오기</h3><AsyncState state="pagination-pending"><p>기존 공고는 계속 표시됩니다.</p></AsyncState></article>
          <article class="grid content-start gap-3"><h3>비어 있음</h3><AsyncState state="empty" /></article>
          <article class="grid content-start gap-3"><h3>검색 결과 없음</h3><AsyncState state="filtered-empty" constraints="서울 · 원격 근무" onClearFilters={() => setCount(128)} /></article>
          <article class="grid content-start gap-3"><h3>오류</h3><AsyncState state={loading() ? "pending" : "error"} correlationId="demo-2026" onRetry={() => setLoading(true)} /></article>
          <article class="grid content-start gap-3"><h3>로그인 필요</h3><AsyncState state="unauthorized" /></article>
          <article class="grid content-start gap-3"><h3>권한 없음</h3><AsyncState state="forbidden" /></article>
          <article class="grid content-start gap-3"><h3>데이터 표시</h3><AsyncState state="data"><p>프런트엔드 개발자 · 서울</p></AsyncState></article>
        </div>
      </Section>
    </Page>
  );
}

import type { JSX } from "@solidjs/web";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader } from "~/components/ui/empty";
import { Button } from "./Button";
import { Skeleton } from "./Skeleton";

export type AsyncStateKind = "pending" | "pagination-pending" | "empty" | "filtered-empty" | "validation" | "error" | "unauthorized" | "forbidden" | "data";
export interface AsyncStateProps {
  state: AsyncStateKind;
  children?: JSX.Element;
  skeleton?: JSX.Element;
  constraints?: string;
  correlationId?: string;
  onRetry?: () => void;
  /** Clears the constraints named above, allowing callers to remove a targeted subset. */
  onClearFilters?: () => void;
}

const messages = {
  pending: "공고를 불러오는 중이에요.",
  "pagination-pending": "공고를 더 불러오는 중이에요.",
  empty: "아직 공고가 없어요.",
  "filtered-empty": "선택한 조건에 맞는 공고가 없어요.",
  validation: "검색 조건을 확인해 주세요.",
  error: "공고를 불러오지 못했어요.",
  unauthorized: "로그인이 필요해요.",
  forbidden: "접근 권한이 없어요.",
  data: "",
};

export function AsyncState(props: AsyncStateProps) {
  const pending = () => props.state === "pending" || props.state === "pagination-pending";
  return (
    <div class="grid gap-4">
      {(props.state === "data" || props.state === "pagination-pending") && props.children}
      {pending() && <p class="text-muted-foreground" role="status" aria-live="polite" aria-atomic="true">{messages[props.state]}</p>}
      {props.state === "pending" && (props.skeleton ?? <><Skeleton shape="card" /><Skeleton shape="card" /></>)}
      {props.state !== "data" && !pending() && (
        <Empty class="border border-solid bg-card px-6 py-12">
          <EmptyHeader role="status" aria-live="polite" aria-atomic="true">
            <p class="text-lg font-semibold">{messages[props.state]}</p>
            {props.state === "filtered-empty" && <EmptyDescription class="text-base">{props.constraints}</EmptyDescription>}
            {props.state === "validation" && <EmptyDescription class="text-base">조건을 수정하거나 해제한 뒤 다시 검색해 주세요.</EmptyDescription>}
            {props.state === "error" && props.correlationId && <EmptyDescription class="text-base">문의 번호: <code>{props.correlationId}</code></EmptyDescription>}
          </EmptyHeader>
          <EmptyContent>
            {props.state === "error" && props.onRetry && <Button variant="secondary" onClick={props.onRetry}>다시 시도</Button>}
            {(props.state === "filtered-empty" || props.state === "validation") && props.onClearFilters && <Button variant="secondary" onClick={props.onClearFilters}>조건 해제</Button>}
          </EmptyContent>
        </Empty>
      )}
    </div>
  );
}

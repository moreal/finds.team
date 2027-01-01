import { Button } from "./Button";

export interface ToastProps { message: string; onDismiss?: () => void }

/** Keep mounted with an empty message initially so updates are announced. */
export function Toast(props: ToastProps) {
  return (
    <div class="has-[:not(:empty)]:rounded-lg has-[:not(:empty)]:border has-[:not(:empty)]:bg-muted has-[:not(:empty)]:p-3">
      <div role="status" aria-live="polite" aria-atomic="true">{props.message}</div>
      {props.message && props.onDismiss && <Button variant="ghost" onClick={props.onDismiss}>알림 닫기</Button>}
    </div>
  );
}

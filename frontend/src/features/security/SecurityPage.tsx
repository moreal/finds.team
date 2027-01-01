import { createSignal, For, onCleanup, onSettled, untrack } from 'solid-js';
import RelayRuntime, { type GraphQLTaggedNode, type Variables } from 'relay-runtime';
import type { AccountOperationsViewerQuery } from '../../__generated__/AccountOperationsViewerQuery.graphql';
import type { AccountOperations_user$key } from '../../__generated__/AccountOperations_user.graphql';
import * as operations from '../../relay/AccountOperations';
import { useRelayEnvironment } from '../../relay/RelayRoot';
import { GraphQLRequestError } from '../../relay/network';
import { readFragment } from '../../relay/fragments';
import { Button } from '../../ui/Button';
import { TextField } from '../../ui/TextField';
import { Dialog } from '../../ui/Dialog';
import { Alert } from '../../ui/Alert';
import { Card, Section } from '../../ui/Card';
import { Link } from '../../ui/Link';
import { Page, PageTitle } from '../../ui/Page';
import { recordRow } from '../../ui/records';
import { formatKoreanDate } from '~/lib/format';
import { RecoveryCodeDisplay } from './RecoveryCodeDisplay';
import { additionalPasskeyCommand, beginAdditionalPasskey, cancelAdditionalPasskey, securityError, SecurityRequestError, type AdditionalPasskeyCommand } from './webauthn';
import { accountFailureMessage, clearAccountRecords, type AccountFailure } from './AccountPageQuery';

type Viewer = NonNullable<AccountOperationsViewerQuery['response']['viewer']>;
type Payload = { outcome: string; error?: { code: string }; recoveryCode?: string };
type Confirmation = { title: string; description: string; button: string; document: GraphQLTaggedNode; field: string; input: Variables };
type PendingCommand = { document: GraphQLTaggedNode; field: string; input: Variables; accountId: string };
type AccountRegistration = AdditionalPasskeyCommand & { accountId: string };
class AccountActionError extends Error {}
function mutationError(code?: string) {
  if (code === 'LAST_CREDENTIAL') return '마지막 Passkey는 삭제할 수 없어요.';
  if (code === 'FORBIDDEN') return '최근 Passkey 인증이 필요해요. 다시 로그인해 주세요.';
  if (code === 'ACCOUNT_MISMATCH') return '계정이 변경되어 요청을 실행하지 않았어요. Passkey로 다시 로그인해 주세요.';
  if (code === 'IDEMPOTENCY_CONFLICT') return '요청이 충돌했어요. 상태를 새로 확인한 뒤 다시 시도해 주세요.';
  return '변경하지 못했어요. 입력과 로그인 상태를 확인해 주세요.';
}
function PasskeyRow(props: { item: Viewer['passkeys']['edges'][number]['node']; pending: boolean; onRename: (label: string) => void; onRemove: () => void }) {
  const [label, setLabel] = createSignal(props.item.label);
  return (
    <li class="border-t py-5 last:pb-0">
      <form class="grid gap-3" onSubmit={event => { event.preventDefault(); props.onRename(label().trim()); }}>
        <TextField label={`${props.item.label} 이름`} value={label()} required maxlength={80} disabled={props.pending} onValueChange={setLabel} />
        <p class="text-sm text-muted-foreground tabular-nums">등록일 <time datetime={props.item.createdAt}>{formatKoreanDate(props.item.createdAt)}</time>{props.item.lastUsedAt && <> · 최근 사용 <time datetime={props.item.lastUsedAt}>{formatKoreanDate(props.item.lastUsedAt)}</time></>}</p>
        <div class="flex flex-wrap gap-2"><Button type="submit" variant="secondary" disabled={props.pending}>이름 저장</Button><Button variant="danger" disabled={props.pending} onClick={props.onRemove}>{props.item.label} 삭제</Button></div>
      </form>
    </li>
  );
}
export function SecurityPage(props: { initialViewer?: Viewer; initialFailure?: AccountFailure }) {
  const environment = useRelayEnvironment();
  const [viewer, setViewer] = createSignal<Viewer | undefined>(untrack(() => props.initialViewer));
  const [pending, setPending] = createSignal(false);
  const [ready, setReady] = createSignal(false);
  const [error, setError] = createSignal(untrack(() => props.initialFailure ? accountFailureMessage(props.initialFailure) : ''));
  const [message, setMessage] = createSignal('');
  const [code, setCode] = createSignal('');
  const [confirmation, setConfirmation] = createSignal<Confirmation>();
  const [unresolved, setUnresolved] = createSignal<PendingCommand>();
  const [newLabel, setNewLabel] = createSignal('');
  const [registration, setRegistration] = createSignal<AccountRegistration>();
  const [cancelRecovery, setCancelRecovery] = createSignal(false);
  let busy = false;
  let ownedCommand: PendingCommand | undefined;
  let ownedRegistration: AccountRegistration | undefined;
  const controlsDisabled = () => !ready() || pending() || busy || !!unresolved() || !!registration();
  let disposed = false;
  onCleanup(() => { disposed = true; });
  onSettled(() => { setReady(true); });
  function clearProtectedState() {
    ownedCommand = undefined; ownedRegistration = undefined;
    setViewer(undefined); setCode(''); setConfirmation(undefined); setUnresolved(undefined); setMessage('');
    setRegistration(undefined); setCancelRecovery(false); setNewLabel('');
    clearAccountRecords(environment());
  }
  function accountId(value: Viewer) { return readFragment<AccountOperations_user$key>(environment(), operations.user, value.user).id; }
  async function load(kind?: 'passkeys' | 'sessions', expectedAccountId?: string) {
    const current = viewer();
    const variables = kind && current ? { [`${kind}After`]: current[kind].pageInfo.endCursor } : {};
    const result = await RelayRuntime.fetchQuery<AccountOperationsViewerQuery>(environment(), operations.viewer, variables, { fetchPolicy: 'network-only' }).toPromise();
    if (disposed) return;
    const next = result?.viewer;
    if (!next) { clearProtectedState(); setError('로그인이 필요해요. Passkey로 로그인해 주세요.'); }
    else {
      if (expectedAccountId && accountId(next) !== expectedAccountId) {
        clearProtectedState();
        throw new AccountActionError('계정이 변경되어 등록 결과를 확인하지 못했어요. Passkey로 다시 로그인해 주세요.');
      }
      if ([next.passkeys.error, next.sessions.error].some(error => error?.code === 'FORBIDDEN')) {
        clearProtectedState();
        throw new AccountActionError(accountFailureMessage({ status: 403 }));
      }
      if (next.passkeys.error || next.sessions.error) throw new AccountActionError(mutationError(next.passkeys.error?.code ?? next.sessions.error?.code));
      const sameAccount = !current || accountId(current) === accountId(next);
      if (!sameAccount) {
        clearProtectedState();
        throw new AccountActionError('계정이 변경되어 보안 정보를 확인하지 못했어요. Passkey로 다시 로그인해 주세요.');
      }
      const loaded = kind && current && sameAccount ? { ...current, [kind]: { ...next[kind], edges: [...current[kind].edges, ...next[kind].edges] } } : next;
      setViewer(loaded);
      return loaded;
    }
  }
  function failure(error: unknown) {
    if (error instanceof GraphQLRequestError) {
      if (error.status === 401 || error.status === 403) clearProtectedState();
      return accountFailureMessage({ status: error.status, correlationId: error.correlationId });
    }
    return error instanceof AccountActionError ? error.message : '요청을 완료하지 못했어요. 다시 시도해 주세요.';
  }
  async function refresh(kind?: 'passkeys' | 'sessions') {
    if (busy || ownedCommand || ownedRegistration) return;
    busy = true; setPending(true); setError('');
    try { await load(kind); } catch (error) { setError(failure(error)); } finally { busy = false; setPending(false); }
  }
  function mutate(document: GraphQLTaggedNode, field: string, input: Variables) {
    if (busy || ownedCommand || ownedRegistration) return;
    // Immutable logical command: all uncertain transport retries keep both
    // this UUID and the exact input. A separate explicit action starts a new one.
    const originatingAccount = accountId(viewer()!);
    const command = { document, field, accountId: originatingAccount, input: { ...structuredClone(input), expectedUserId: originatingAccount, idempotencyKey: crypto.randomUUID() } };
    ownedCommand = command;
    setUnresolved(command);
    void executeCommand(command);
  }
  async function executeCommand(command: PendingCommand) {
    if (busy || ownedCommand !== command) return;
    busy = true; setPending(true); setError(''); setMessage('');
    try {
      if (!await load(undefined, command.accountId)) return;
      // Execute the compiled Relay operation through its network, without normalizing
      // a one-time recovery secret into Relay's long-lived store or devtools records.
      const result = await environment().getNetwork().execute(RelayRuntime.getRequest(command.document).params, { input: command.input }, {}).toPromise();
      if (!result || !('data' in result) || ('errors' in result && result.errors?.length)) throw new Error('요청을 완료하지 못했어요. 다시 시도해 주세요.');
      const payload = result.data?.[command.field] as Payload | undefined;
      // A semantic response resolves the command; a network failure does not.
      if (payload) { ownedCommand = undefined; setUnresolved(undefined); }
      if (!payload || payload.error || payload.outcome === 'REJECTED') {
        if (payload?.error?.code === 'ACCOUNT_MISMATCH') clearProtectedState();
        throw new AccountActionError(mutationError(payload?.error?.code));
      }
      setConfirmation(undefined);
      if (payload.recoveryCode) setCode(payload.recoveryCode);
      else if (payload.outcome === 'ALREADY_ROTATED') setMessage('이미 발급된 복구 코드는 다시 표시할 수 없어요. 필요한 경우 새로 발급해 주세요.');
      else setMessage('변경했어요.');
      if (payload.outcome === 'SIGNED_OUT') { clearProtectedState(); setError('이 세션이 종료되었어요. 다시 로그인해 주세요.'); }
      else await load(undefined, command.accountId);
    } catch (error) { setError(failure(error)); } finally { busy = false; setPending(false); }
  }
  function abandonCommand() { if (busy) return; ownedCommand = undefined; setUnresolved(undefined); setConfirmation(undefined); setError(''); }
  async function addPasskey(cancel = false) {
    if (busy || ownedCommand) return;
    const command = ownedRegistration ?? additionalPasskeyCommand(newLabel().trim(), accountId(viewer()!));
    ownedRegistration = command; busy = true;
    setRegistration(command); setPending(true); setError(''); setMessage('');
    try {
      if (!cancel) {
        const response = await fetch('/auth/session', { credentials: 'same-origin', cache: 'no-store' });
        if (response.status === 401 || response.status === 403) {
          clearProtectedState();
          throw new AccountActionError('Passkey로 다시 로그인해 주세요.');
        }
        if (!response.ok) throw new SecurityRequestError(response.status, response.headers.get('x-request-id') ?? '');
        const current = await response.json();
        if (current.authenticated !== true || current.userGlobalId !== command.accountId) {
          clearProtectedState();
          throw new AccountActionError('계정이 변경되어 등록하지 못했어요. Passkey로 다시 로그인해 주세요.');
        }
      }
      const result = cancel ? (await cancelAdditionalPasskey(command), 'cancelled') : await beginAdditionalPasskey(command);
      ownedRegistration = undefined; setRegistration(undefined); setCancelRecovery(false);
      if (result === 'added') {
        setNewLabel('');
        // The ceremony is acknowledged. A viewer failure must never restore it
        // as an uncertain registration or offer another credential submission.
        try {
          let refreshed = await load(undefined, command.accountId);
          const cursors = new Set<string>();
          while (refreshed && command.passkeyId && !refreshed.passkeys.edges.some(edge => edge.node.id === command.passkeyId) && refreshed.passkeys.pageInfo.hasNextPage) {
            const cursor = refreshed.passkeys.pageInfo.endCursor;
            if (!cursor || cursors.has(cursor)) break;
            cursors.add(cursor);
            refreshed = await load('passkeys', command.accountId);
          }
          if (refreshed) {
            if (!command.passkeyId || !refreshed.passkeys.edges.some(edge => edge.node.id === command.passkeyId))
              throw new AccountActionError('등록 응답을 받았지만 새 Passkey를 확인하지 못했어요. 목록을 다시 불러오거나 Passkey로 다시 인증해 주세요.');
            setMessage('Passkey를 추가했어요. 현재 로그인은 유지돼요.');
          }
        } catch (error) { setError(failure(error)); }
      } else setMessage('Passkey 등록을 취소했어요. 계정 관리를 계속할 수 있어요.');
    } catch (error) {
      if (error instanceof AccountActionError) { setError(error.message); return; }
      ownedRegistration = { ...command }; setRegistration(ownedRegistration);
      setCancelRecovery(command.stage === 'cancel');
      if (error instanceof SecurityRequestError && error.status === 403) {
        // A rejected retry does not prove that an earlier lost response failed
        // to enter restricted scope. Retain the key until cancel is acknowledged.
        setError('최근 Passkey 인증이 필요해요. Passkey로 다시 로그인해 주세요.');
      } else setError(securityError(error));
    } finally { busy = false; setPending(false); }
  }
  return (
    <Page class="grid max-w-3xl gap-6" data-account-id={viewer() ? readFragment<AccountOperations_user$key>(environment(), operations.user, viewer()!.user).id : undefined}>
      <div class="grid gap-2"><PageTitle>계정 보안</PageTitle>{!code() && <p class="text-muted-foreground">Passkey와 복구 코드, 로그인된 기기를 관리하세요.</p>}</div>
      {code() ? <Card><RecoveryCodeDisplay code={code()} onDone={() => setCode('')} /></Card> : <>
        {error() && <Alert>{error()}</Alert>}
        <p role="status" aria-live="polite" class="empty:sr-only">{pending() ? '처리 중이에요.' : message()}</p>
        {!viewer() && <div class="flex flex-wrap gap-2">
          <Link look="button" class="no-underline" href="/login">Passkey로 로그인</Link>
          <Button variant="secondary" disabled={!ready() || pending()} onClick={() => void refresh()}>다시 시도</Button>
        </div>}
        {viewer() && <>
          {unresolved() && !confirmation() && <Card><section class="grid gap-3" aria-label="완료되지 않은 변경">
            <p>응답을 받지 못했어요. 이미 처리되었을 수 있으니 같은 요청을 다시 확인해 주세요.</p>
            <div class="flex flex-wrap gap-2">
              <Button disabled={pending()} onClick={() => void executeCommand(unresolved()!)}>같은 변경 다시 시도</Button>
              <Button variant="ghost" disabled={pending()} onClick={abandonCommand}>현재 요청의 재시도 중단</Button>
            </div>
          </section></Card>}
          {error() && !unresolved() && !registration() && <div class="flex flex-wrap items-center gap-4">
            <Button variant="secondary" disabled={pending()} onClick={() => void refresh()}>다시 불러오기</Button>
            <Link href="/login">Passkey로 다시 인증</Link>
          </div>}
          <Section title="Passkey" description="기기를 잃어버려도 로그인할 수 있도록 Passkey를 두 개 이상 등록하는 것을 권장해요. 마지막 Passkey는 삭제할 수 없어요.">
            <form class="grid gap-3 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-end" onSubmit={event => { event.preventDefault(); if (!controlsDisabled()) void addPasskey(); }}>
              <TextField label="새 Passkey 이름" value={newLabel()} required maxlength={80} disabled={controlsDisabled()} onValueChange={setNewLabel} />
              <Button type="submit" disabled={controlsDisabled() || !newLabel().trim()}>Passkey 추가</Button>
            </form>
            {registration() && <section class="grid gap-3 rounded-lg bg-muted p-4" aria-label="완료되지 않은 Passkey 등록">
              <p>{cancelRecovery() ? '등록 취소를 확인하지 못했어요. 취소를 다시 시도하면 계정 관리를 계속할 수 있어요.' : '등록 상태를 확인하는 동안 다른 계정 변경은 잠시 사용할 수 없어요. 응답을 받지 못했다면 같은 등록을 다시 시도해 주세요.'}</p>
              <div class="flex flex-wrap items-center gap-2">
                <Button disabled={pending()} onClick={() => void addPasskey()}>{cancelRecovery() ? '등록 취소 다시 시도' : '같은 등록 다시 시도'}</Button>
                {!cancelRecovery() && registration()!.stage !== 'complete' && <Button variant="secondary" disabled={pending()} onClick={() => void addPasskey(true)}>등록 취소</Button>}
                <Link href="/login" class="px-2">Passkey로 다시 인증</Link>
              </div>
            </section>}
            {!viewer()!.passkeys.edges.length && <p class="text-muted-foreground">등록된 Passkey가 없어요.</p>}
            <ul><For each={viewer()!.passkeys.edges}>{edge => <PasskeyRow item={edge.node} pending={controlsDisabled()}
              onRename={label => void mutate(operations.rename, 'renamePasskey', { passkeyId: edge.node.id, label })}
              onRemove={() => setConfirmation({ title: 'Passkey 삭제', description: `${edge.node.label}을 삭제하면 이 Passkey로 로그인할 수 없어요.`, button: '삭제 확인', document: operations.remove, field: 'removePasskey', input: { passkeyId: edge.node.id } })} />}</For></ul>
            {viewer()!.passkeys.pageInfo.hasNextPage && <Button variant="secondary" disabled={controlsDisabled()} onClick={() => void refresh('passkeys')}>Passkey 더 보기</Button>}
          </Section>
          <Section title="복구 코드" description="새 코드를 발급하면 이전 코드는 사용할 수 없어요. 최근 Passkey 인증이 필요해요.">
            <Button class="self-start" variant="secondary" disabled={controlsDisabled()} onClick={() => setConfirmation({ title: '복구 코드 새로 발급', description: '이전 복구 코드를 취소하고 새로운 코드를 한 번만 표시해요. 안전한 곳에 저장할 준비가 되었나요?', button: '발급 확인', document: operations.rotate, field: 'rotateRecoveryCode', input: {} })}>복구 코드 새로 발급</Button>
          </Section>
          <Section title="로그인 세션">
            <ul><For each={viewer()!.sessions.edges}>{edge => <li class={recordRow}>
              <div>
                <strong class="font-semibold">{edge.node.current ? '현재 세션' : '다른 세션'}</strong>
                <p class="text-sm text-muted-foreground tabular-nums">시작 {formatKoreanDate(edge.node.createdAt)} · 만료 {formatKoreanDate(edge.node.expiresAt)}</p>
              </div>
              <Button variant="danger" disabled={controlsDisabled()} onClick={() => setConfirmation({ title: '세션 종료', description: edge.node.current ? '현재 기기에서 로그아웃돼요.' : '이 세션에서 다시 로그인해야 해요.', button: '종료 확인', document: operations.revoke, field: 'revokeSession', input: { sessionId: edge.node.id } })}>{edge.node.current ? '현재 세션 종료' : '이 세션 종료'}</Button>
            </li>}</For></ul>
            <div class="flex flex-wrap gap-2">
              {viewer()!.sessions.pageInfo.hasNextPage && <Button variant="secondary" disabled={controlsDisabled()} onClick={() => void refresh('sessions')}>세션 더 보기</Button>}
              <Button variant="danger" disabled={controlsDisabled()} onClick={() => setConfirmation({ title: '다른 세션 모두 종료', description: '현재 세션을 제외한 모든 기기에서 로그아웃돼요.', button: '종료 확인', document: operations.revokeOthers, field: 'revokeOtherSessions', input: {} })}>다른 세션 모두 종료</Button>
            </div>
          </Section>
        </>}
        {confirmation() && <Dialog title={confirmation()!.title} description={confirmation()!.description} closeLabel="취소" open onOpenChange={open => { if (!open && !busy) setConfirmation(undefined); }}
          actions={<Button variant="danger-confirm" loading={pending()} onClick={() => { const retry = unresolved(); if (retry) void executeCommand(retry); else { const command = confirmation()!; mutate(command.document, command.field, command.input); } }}>{unresolved() ? '같은 변경 다시 시도' : confirmation()!.button}</Button>}>
          {error() && <Alert>{error()}</Alert>}
          {unresolved() && <p>이미 처리되었을 수 있어요. 같은 요청을 다시 확인해도 새 코드를 중복 발급하지 않아요.</p>}
        </Dialog>}
      </>}
    </Page>
  );
}

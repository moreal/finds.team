import { createSignal, onSettled } from 'solid-js';
import { useNavigate } from '@tanstack/solid-router';
import { Button } from '../../ui/Button';
import { Alert } from '../../ui/Alert';
import { Card } from '../../ui/Card';
import { Link } from '../../ui/Link';
import { Page, PageTitle } from '../../ui/Page';
import { loginPasskey, securityError } from './webauthn';
export function LoginPage() {
  const [ready, setReady] = createSignal(false);
  onSettled(() => { setReady(true); });
  const navigate = useNavigate();
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal('');
  async function login() {
    if (pending()) return; setPending(true); setError('');
    try { const result = await loginPasskey(); if (!result.authenticated) throw new Error('로그인을 완료하지 못했어요.'); await navigate({ to: '/account/security' }); }
    catch (error) { setError(securityError(error)); } finally { setPending(false); }
  }
  return (
    <Page width="narrow">
      <Card class="gap-6">
        <div class="grid gap-2"><PageTitle>로그인</PageTitle><p class="text-muted-foreground">저장한 Passkey로 로그인하세요.</p></div>
        {error() && <Alert>{error()}</Alert>}
        <Button disabled={!ready()} loading={pending()} onClick={() => void login()}>Passkey로 로그인</Button>
        <nav class="grid justify-items-center border-t pt-4" aria-label="계정 도움말">
          <Link href="/join">계정 만들기</Link>
          <Link href="/recover">Passkey를 사용할 수 없나요? 계정 복구</Link>
        </nav>
      </Card>
    </Page>
  );
}

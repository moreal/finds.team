export const auditActions = {
  ROLE_GRANTED: '권한 부여',
  ROLE_REVOKED: '권한 회수',
  CAREER_SITE_REGISTERED: '사이트 등록',
  CAREER_SITE_SETTINGS_CHANGED: '사이트 설정 변경',
  MANUAL_CRAWL_TRIGGERED: '수동 수집 실행',
  PASSKEY_REGISTERED: 'Passkey 등록',
  PASSKEY_REMOVED: 'Passkey 삭제',
  PASSKEY_RENAMED: 'Passkey 이름 변경',
  RECOVERY_CODE_ROTATED: '복구 코드 재발급',
  ACCOUNT_RECOVERY_COMPLETED: '계정 복구 완료',
  SESSION_REVOKED: '세션 종료',
  ADMIN_CONFIGURATION_CHANGED: '관리자 설정 변경',
} as const;

export const isAuditAction = (value: string): value is keyof typeof auditActions => Object.hasOwn(auditActions, value);
export const auditActionLabel = (value: string) => isAuditAction(value) ? auditActions[value] : value;

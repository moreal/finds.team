use crate::error::ErrorCode;
use crate::generated::types::*;

macro_rules! convert {
    ($($name:ident = $internal:ty { $($value:ident = $variant:ident),+ $(,)? })+) => {$(
        impl From<$internal> for $name {
            fn from(value: $internal) -> Self {
                match value { $(<$internal>::$variant => Self::$value),+ }
            }
        }

        impl From<$name> for $internal {
            fn from(value: $name) -> Self {
                match value { $($name::$value => Self::$variant),+ }
            }
        }
    )+};
}

convert! {
    ApiErrorCode = ErrorCode {
        INVALID_INPUT = InvalidInput,
        INVALID_FILTER = InvalidFilter,
        UNKNOWN_SKILL = UnknownSkill,
        INVALID_CURSOR = InvalidCursor,
        INVALID_PAGE = InvalidPage,
        INVALID_URL = InvalidUrl,
        UNSUPPORTED_PROVIDER = UnsupportedProvider,
        AMBIGUOUS_PROVIDER = AmbiguousProvider,
        DISCOVERY_FAILED = DiscoveryFailed,
        ALREADY_REGISTERED = AlreadyRegistered,
        NOT_FOUND = NotFound,
        NOT_DUE = NotDue,
        DISABLED = Disabled,
        BUSY = Busy,
        CRAWL_FAILED = CrawlFailed,
        INTERNAL = Internal,
        FORBIDDEN = Forbidden,
        ACCOUNT_MISMATCH = AccountMismatch,
        IDEMPOTENCY_CONFLICT = IdempotencyConflict,
        LAST_CREDENTIAL = LastCredential,
    }
    PostingStatus = finds_domain::posting::PostingStatus { OPEN = Open, CLOSED = Closed }
    SkillRequirementLevel = finds_domain::posting::SkillRequirementLevel {
        REQUIRED = Required,
        PREFERRED = Preferred,
        MENTIONED = Mentioned,
    }
    RoleCategory = finds_domain::posting::RoleCategory {
        BACKEND = Backend,
        FRONTEND = Frontend,
        FULLSTACK = Fullstack,
        MOBILE = Mobile,
        DATA = Data,
        DEVOPS = Devops,
        DESIGN = Design,
        PRODUCT = Product,
        QA = Qa,
        UNKNOWN = Unknown,
    }
    EmploymentType = finds_domain::posting::EmploymentType {
        FULL_TIME = FullTime,
        PART_TIME = PartTime,
        CONTRACT = Contract,
        INTERNSHIP = Internship,
        UNKNOWN = Unknown,
    }
    RemotePolicy = finds_domain::posting::RemotePolicy {
        REMOTE = Remote,
        HYBRID = Hybrid,
        ONSITE = Onsite,
        UNKNOWN = Unknown,
    }
    SourceProvider = finds_domain::career::SourceProvider { FLEX = Flex, GREETING = Greeting, NINEHIRE = Ninehire }
    UserRole = finds_domain::identity::UserRole { USER = User, ADMIN = Admin }
    CrawlOutcome = finds_domain::crawl::CrawlOutcome { SUCCESS = Success, FAILED = Failed }
    AuditActorKind = finds_application::audit::AuditActorKind { USER = User, SYSTEM = System }
    AuditAction = finds_application::audit::AuditAction {
        ROLE_GRANTED = RoleGranted,
        ROLE_REVOKED = RoleRevoked,
        CAREER_SITE_REGISTERED = CareerSiteRegistered,
        CAREER_SITE_SETTINGS_CHANGED = CareerSiteSettingsChanged,
        MANUAL_CRAWL_TRIGGERED = ManualCrawlTriggered,
        PASSKEY_REGISTERED = PasskeyRegistered,
        PASSKEY_REMOVED = PasskeyRemoved,
        PASSKEY_RENAMED = PasskeyRenamed,
        RECOVERY_CODE_ROTATED = RecoveryCodeRotated,
        ACCOUNT_RECOVERY_COMPLETED = AccountRecoveryCompleted,
        SESSION_REVOKED = SessionRevoked,
        ADMIN_CONFIGURATION_CHANGED = AdminConfigurationChanged,
    }
    AuditOutcome = finds_application::audit::AuditOutcome { SUCCEEDED = Succeeded }
}

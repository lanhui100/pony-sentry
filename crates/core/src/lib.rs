pub mod agent_work;
pub mod db;
pub mod models;
pub mod pg_agent_work;
pub mod pg_repository;
pub mod pg_requirements;
pub mod reindex;
pub mod repository;
pub mod requirements;
pub mod sqlite_agent_work;
pub mod sqlite_repository;
pub mod sqlite_requirements;

pub use agent_work::{
    build_work_queue_items, clamp_lease_secs, format_sqlite_utc, generate_device_code,
    generate_user_code, is_agent_transition_blocked_by_approval, is_requirement_approval_gated,
    is_valid_device_code_format, normalize_user_code, sanitize_agent_name,
    validate_idempotency_key, validate_ttl_days, AgentPatchIssueInput, ApproveDeviceAuthInput,
    ApprovedDeviceAuthResult, ConsumeDeviceAuthOutcome, CreateDeviceAuthInput,
    CreateRequirementOutcome, CreatedDeviceAuth, DeviceAuthRequest, DeviceAuthStatus,
    LeaseClaimInput, LeaseHeartbeatInput, LeaseReleaseInput, WorkQueueItem, WorkQueueItemKind,
    WorkQueueQuery, WorkQueueResponse, DEVICE_AUTH_POLL_INTERVAL_SECS, DEVICE_AUTH_TTL_SECS,
};
pub use db::{create_pool, DatabasePool};
pub use models::{EvalStatus, Event, Issue, IssueStatus, IssueStatusEnvironmentCount, Platform};
pub use pg_repository::PgIssueRepository;
pub use reindex::{FingerprintOut, ReindexPlan, ReindexSummary};
pub use repository::{
    AgentWorkRepository, IssueFilter, IssueRepository, NewEventRecord, RepositoryError,
    RequirementRepository, UpsertIssueResult,
};
pub use requirements::{
    ActorType, AiDecision, CreateProjectTokenInput, CreateRequirementEventInput,
    CreateRequirementInput, CreateWorkspaceInput, CreatedProjectToken, ProjectTokenRecord,
    ProjectWorkspace, PromoteIssueInput, Requirement, RequirementDetail, RequirementEvent,
    RequirementEventType, RequirementFilter, RequirementKind, RequirementPriority,
    RequirementSource, RequirementStatus, TokenAuthRecord, TokenScope, TrustLevel,
    UpdateRequirementInput,
};
pub use sqlite_repository::SqliteIssueRepository;

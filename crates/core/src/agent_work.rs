use crate::models::{Issue, IssueStatus};
use crate::requirements::{
    hash_token, sanitize_text, validate_http_url, validate_project_slug, Requirement,
    RequirementStatus, TokenScope, TrustLevel,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_AGENT_NAME_LEN: usize = 120;
pub const MAX_IDEMPOTENCY_KEY_LEN: usize = 128;
pub const DEFAULT_LEASE_SECS: i64 = 1800;
pub const MIN_LEASE_SECS: i64 = 60;
pub const MAX_LEASE_SECS: i64 = 7200;
pub const DEVICE_AUTH_TTL_SECS: i64 = 600;
pub const DEVICE_AUTH_POLL_INTERVAL_SECS: i64 = 5;
pub const DEVICE_AUTH_MAX_PENDING_PER_IP: i64 = 5;
pub const DEVICE_AUTH_MAX_PENDING_GLOBAL: i64 = 200;
pub const DEFAULT_TOKEN_TTL_DAYS: i64 = 90;
pub const MIN_TOKEN_TTL_DAYS: i64 = 1;
pub const MAX_TOKEN_TTL_DAYS: i64 = 365;

/// Fixed-width UTC `+00:00` RFC3339 format for SQLite `TEXT` timestamps so lexical
/// comparisons (`<=`, `>=`, `>`) are strictly monotonic and consistent with existing `+00:00` rows.
pub fn format_sqlite_utc(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, false)
}

pub fn clamp_lease_secs(raw: Option<i64>) -> i64 {
    raw.unwrap_or(DEFAULT_LEASE_SECS)
        .clamp(MIN_LEASE_SECS, MAX_LEASE_SECS)
}

pub fn validate_idempotency_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IDEMPOTENCY_KEY_LEN {
        return Err(format!(
            "idempotency_key must be 1..={MAX_IDEMPOTENCY_KEY_LEN} chars"
        ));
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err("idempotency_key must contain only printable ASCII without spaces".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_ttl_days(raw: Option<i64>) -> Result<i64, String> {
    let days = raw.unwrap_or(DEFAULT_TOKEN_TTL_DAYS);
    if !(MIN_TOKEN_TTL_DAYS..=MAX_TOKEN_TTL_DAYS).contains(&days) {
        return Err(format!(
            "ttl_days must be between {MIN_TOKEN_TTL_DAYS} and {MAX_TOKEN_TTL_DAYS}"
        ));
    }
    Ok(days)
}

pub fn sanitize_agent_name(raw: &str) -> Result<String, String> {
    let cleaned = sanitize_text(raw.trim(), MAX_AGENT_NAME_LEN);
    if cleaned.is_empty() {
        return Err("agent_name cannot be empty".to_string());
    }
    Ok(cleaned)
}

/// Destination-state approval gate: returns `true` when an untrusted or risk-flagged
/// requirement has not yet been approved into execution (`Planned | InProgress`).
pub fn is_requirement_approval_gated(
    trust_level: TrustLevel,
    risk_flags: &[String],
    current_status: RequirementStatus,
) -> bool {
    let requires_approval = trust_level == TrustLevel::UntrustedExternal || !risk_flags.is_empty();
    requires_approval
        && !matches!(
            current_status,
            RequirementStatus::Planned | RequirementStatus::InProgress
        )
}

/// Returns `true` when an Agent is forbidden from transitioning a requirement to `target_status`
/// because it has not yet received human approval.
pub fn is_agent_transition_blocked_by_approval(
    trust_level: TrustLevel,
    risk_flags: &[String],
    current_status: RequirementStatus,
    target_status: RequirementStatus,
) -> bool {
    if !is_requirement_approval_gated(trust_level, risk_flags, current_status) {
        return false;
    }
    matches!(
        target_status,
        RequirementStatus::Planned | RequirementStatus::InProgress | RequirementStatus::Resolved
    )
}

/// Generates a 256-bit CSPRNG `ps_dev_<base64url>` device code and its SHA-256 hex digest.
pub fn generate_device_code() -> (String, String) {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    let encoded = base64url_encode(&bytes);
    let plaintext = format!("ps_dev_{encoded}");
    let hash = hash_token(&plaintext);
    (plaintext, hash)
}

pub fn is_valid_device_code_format(code: &str) -> bool {
    if !code.starts_with("ps_dev_") {
        return false;
    }
    let len = code.len();
    if !(24..=128).contains(&len) {
        return false;
    }
    code.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Unambiguous 31-char uppercase alphabet (omits 0, O, 1, I, L) with rejection sampling.
const USER_CODE_CHARS: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

pub fn generate_user_code() -> String {
    let mut chars = [0u8; 8];
    let mut filled = 0usize;
    let mut buf = [0u8; 16];
    let limit = (256usize / USER_CODE_CHARS.len()) * USER_CODE_CHARS.len(); // 248
    while filled < 8 {
        getrandom::getrandom(&mut buf).expect("OS CSPRNG unavailable");
        for &b in &buf {
            if (b as usize) < limit {
                chars[filled] = USER_CODE_CHARS[(b as usize) % USER_CODE_CHARS.len()];
                filled += 1;
                if filled == 8 {
                    break;
                }
            }
        }
    }
    let part1 = std::str::from_utf8(&chars[0..4]).expect("ascii");
    let part2 = std::str::from_utf8(&chars[4..8]).expect("ascii");
    format!("{part1}-{part2}")
}

pub fn normalize_user_code(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|&c| c != '-' && !c.is_whitespace())
        .collect();
    if cleaned.len() != 8
        || !cleaned
            .bytes()
            .all(|b| USER_CODE_CHARS.contains(&b))
    {
        return Err("user_code must be in XXXX-XXXX format".to_string());
    }
    Ok(format!("{}-{}", &cleaned[0..4], &cleaned[4..8]))
}

fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
        i += 3;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceAuthStatus {
    Pending,
    Approved,
    Denied,
    Consumed,
    Expired,
}

impl std::fmt::Display for DeviceAuthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Approved => write!(f, "approved"),
            Self::Denied => write!(f, "denied"),
            Self::Consumed => write!(f, "consumed"),
            Self::Expired => write!(f, "expired"),
        }
    }
}

impl std::str::FromStr for DeviceAuthStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "consumed" => Ok(Self::Consumed),
            "expired" => Ok(Self::Expired),
            other => Err(format!("Unknown device auth status: {other}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAuthRequest {
    pub id: String,
    pub device_code_hash: String,
    pub user_code: String,
    pub project_slug: String,
    pub agent_name: String,
    pub requested_scopes: Vec<TokenScope>,
    pub approved_scopes: Option<Vec<TokenScope>>,
    pub ttl_days: Option<i64>,
    pub status: DeviceAuthStatus,
    pub issued_token_id: Option<String>,
    pub requester_ip: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub consumed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct CreateDeviceAuthInput {
    pub project_slug: String,
    pub agent_name: String,
    pub requested_scopes: Vec<TokenScope>,
    pub ttl_days: Option<i64>,
    pub requester_ip: Option<String>,
    pub now: DateTime<Utc>,
}

impl CreateDeviceAuthInput {
    pub fn validate(&self) -> Result<(String, String, i64), String> {
        let slug = validate_project_slug(&self.project_slug)?;
        let agent_name = sanitize_agent_name(&self.agent_name)?;
        if self.requested_scopes.is_empty() {
            return Err("requested_scopes cannot be empty".to_string());
        }
        let ttl_days = validate_ttl_days(self.ttl_days)?;
        Ok((slug, agent_name, ttl_days))
    }
}

#[derive(Debug, Clone)]
pub struct CreatedDeviceAuth {
    pub request: DeviceAuthRequest,
    pub device_code: String,
}

#[derive(Debug, Clone)]
pub struct ApproveDeviceAuthInput {
    pub user_code: String,
    pub approved_scopes: Option<Vec<TokenScope>>,
    pub ttl_days: Option<i64>,
    pub create_workspace_if_missing: bool,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct ApprovedDeviceAuthResult {
    pub request: DeviceAuthRequest,
    pub plaintext_token: String,
    pub token_expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub enum ConsumeDeviceAuthOutcome {
    Pending,
    Denied,
    Expired,
    AlreadyConsumed,
    Consumed(Box<DeviceAuthRequest>),
}

#[derive(Debug, Clone)]
pub struct LeaseClaimInput {
    pub actor_id: String,
    pub lease_secs: i64,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct LeaseHeartbeatInput {
    pub actor_id: String,
    pub lease_secs: i64,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct LeaseReleaseInput {
    pub actor_id: String,
    pub reopen: bool,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentPatchIssueInput {
    pub status: Option<IssueStatus>,
    pub assigned_to: Option<Option<String>>,
    pub resolution_note: Option<Option<String>>,
    pub resolution_pr_url: Option<Option<String>>,
    pub actor_id: String,
    pub now: DateTime<Utc>,
}

impl AgentPatchIssueInput {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(status) = &self.status {
            if matches!(status, IssueStatus::Regression) {
                return Err("Agent cannot set issue status to regression".to_string());
            }
        }
        if let Some(Some(url)) = &self.resolution_pr_url {
            if !url.trim().is_empty() {
                validate_http_url(url, "resolution_pr_url")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct CreateRequirementOutcome {
    pub requirement: Requirement,
    pub deduplicated: bool,
    pub creator_actor_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkQueueQuery {
    pub project_slug: String,
    pub include_issues: bool,
    pub include_requirements: bool,
    pub updated_since: Option<DateTime<Utc>>,
    pub only_unclaimed: bool,
    pub limit: usize,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkQueueItemKind {
    Issue,
    Requirement,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkQueueItem {
    pub item_kind: WorkQueueItemKind,
    pub id: String,
    pub project_slug: String,
    pub title: String,
    pub status: String,
    pub priority: Option<String>,
    pub level: Option<String>,
    pub environment: Option<String>,
    pub count: Option<i64>,
    pub seq_no: Option<i64>,
    pub summary: Option<String>,
    pub culprit: Option<String>,
    pub trust_level: Option<TrustLevel>,
    pub risk_flags: Vec<String>,
    pub approval_required: bool,
    pub claimed_by: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub lease_expired: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkQueueResponse {
    pub items: Vec<WorkQueueItem>,
    pub total_issues: usize,
    pub total_requirements: usize,
    pub omitted_due_to_scope: Vec<String>,
    pub generated_at: DateTime<Utc>,
}

/// Deterministic work-queue rank tuple: lower bucket sorts first.
/// Bucket 0: issue(regression, production) & requirement(p0)
/// Bucket 1: issue(fatal/error, production) & requirement(p1)
/// Bucket 2: everything else (requirement p2/p3/none & non-production/lower-level issues)
fn work_queue_rank(item: &WorkQueueItem) -> (u8, i64, i64, String) {
    let is_prod = item
        .environment
        .as_deref()
        .map(|e| e.eq_ignore_ascii_case("production"))
        .unwrap_or(false);

    let (bucket, secondary_desc) = match item.item_kind {
        WorkQueueItemKind::Issue => {
            if is_prod && item.status == "regression" {
                (0u8, item.count.unwrap_or(0))
            } else if is_prod
                && matches!(item.level.as_deref(), Some("fatal") | Some("error"))
            {
                (1u8, item.count.unwrap_or(0))
            } else {
                (2u8, item.count.unwrap_or(0))
            }
        }
        WorkQueueItemKind::Requirement => match item.priority.as_deref() {
            Some("p0") => (0u8, 0),
            Some("p1") => (1u8, 0),
            _ => (2u8, 0),
        },
    };

    // Negate descending fields so standard ascending tuple sort orders highest first.
    (
        bucket,
        -secondary_desc,
        -item.updated_at.timestamp_micros(),
        item.id.clone(),
    )
}

pub fn build_work_queue_items(
    issues: Vec<Issue>,
    requirements: Vec<Requirement>,
    now: DateTime<Utc>,
    limit: usize,
) -> (Vec<WorkQueueItem>, usize, usize) {
    let total_issues = issues.len();
    let total_requirements = requirements.len();
    let mut items = Vec::with_capacity(total_issues + total_requirements);

    for issue in issues {
        let lease_expired = issue
            .lease_expires_at
            .map(|exp| exp <= now)
            .unwrap_or(false);
        items.push(WorkQueueItem {
            item_kind: WorkQueueItemKind::Issue,
            id: issue.id,
            project_slug: issue.project.unwrap_or_default(),
            title: issue.title,
            status: issue.status.to_string(),
            priority: None,
            level: Some(issue.level),
            environment: Some(issue.environment),
            count: Some(issue.count),
            seq_no: None,
            summary: None,
            culprit: issue.culprit,
            trust_level: None,
            risk_flags: Vec::new(),
            approval_required: false,
            claimed_by: issue.claimed_by,
            lease_expires_at: issue.lease_expires_at,
            lease_expired,
            updated_at: issue.last_seen_at,
        });
    }

    for req in requirements {
        let lease_expired = req
            .lease_expires_at
            .map(|exp| exp <= now)
            .unwrap_or(false);
        let approval_required =
            is_requirement_approval_gated(req.trust_level, &req.risk_flags, req.status);
        items.push(WorkQueueItem {
            item_kind: WorkQueueItemKind::Requirement,
            id: req.id,
            project_slug: req.project_slug,
            title: req.title,
            status: req.status.to_string(),
            priority: req.priority.map(|p| p.to_string()),
            level: None,
            environment: None,
            count: None,
            seq_no: Some(req.seq_no),
            summary: req.ai_summary.or_else(|| {
                if req.description.is_empty() {
                    None
                } else {
                    Some(req.description.chars().take(240).collect())
                }
            }),
            culprit: None,
            trust_level: Some(req.trust_level),
            risk_flags: req.risk_flags,
            approval_required,
            claimed_by: req.claimed_by,
            lease_expires_at: req.lease_expires_at,
            lease_expired,
            updated_at: req.updated_at,
        });
    }

    items.sort_by_key(work_queue_rank);
    items.truncate(limit);
    (items, total_issues, total_requirements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_code_generation_and_normalization() {
        let code = generate_user_code();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert!(!code.contains('0') && !code.contains('O') && !code.contains('1') && !code.contains('I') && !code.contains('L'));
        assert_eq!(normalize_user_code(&code.to_lowercase()).unwrap(), code);
        assert_eq!(
            normalize_user_code(&code.replace('-', "")).unwrap(),
            code
        );
        assert!(normalize_user_code("0000-1111").is_err());
        assert!(normalize_user_code("ABCD-EFG").is_err());
    }

    #[test]
    fn device_code_format_and_hash() {
        let (code, hash) = generate_device_code();
        assert!(is_valid_device_code_format(&code));
        assert_eq!(hash.len(), 64);
        assert!(!is_valid_device_code_format("ps_proj_12345678901234567890"));
        assert!(!is_valid_device_code_format("ps_dev_short"));
    }

    #[test]
    fn approval_gate_blocks_all_execution_targets_until_approved() {
        for status in [
            RequirementStatus::Open,
            RequirementStatus::Triaging,
            RequirementStatus::NeedsClarification,
            RequirementStatus::AwaitingApproval,
        ] {
            for target in [
                RequirementStatus::Planned,
                RequirementStatus::InProgress,
                RequirementStatus::Resolved,
            ] {
                assert!(is_agent_transition_blocked_by_approval(
                    TrustLevel::UntrustedExternal,
                    &[],
                    status,
                    target
                ));
                assert!(is_agent_transition_blocked_by_approval(
                    TrustLevel::TrustedInternal,
                    &["suspected_prompt_injection".to_string()],
                    status,
                    target
                ));
            }
            // Agent CAN still move untrusted/risky requirements to Triaging/NeedsClarification/AwaitingApproval/Rejected/Duplicate
            assert!(!is_agent_transition_blocked_by_approval(
                TrustLevel::UntrustedExternal,
                &[],
                status,
                RequirementStatus::AwaitingApproval
            ));
            assert!(!is_agent_transition_blocked_by_approval(
                TrustLevel::UntrustedExternal,
                &[],
                status,
                RequirementStatus::NeedsClarification
            ));
        }

        // Once admin approves to Planned, Agent can move to InProgress / Resolved
        assert!(!is_agent_transition_blocked_by_approval(
            TrustLevel::UntrustedExternal,
            &[],
            RequirementStatus::Planned,
            RequirementStatus::InProgress
        ));
        assert!(!is_agent_transition_blocked_by_approval(
            TrustLevel::UntrustedExternal,
            &[],
            RequirementStatus::InProgress,
            RequirementStatus::Resolved
        ));
    }

    #[test]
    fn idempotency_key_validation() {
        assert!(validate_idempotency_key("req-2026-12-14-001").is_ok());
        assert!(validate_idempotency_key("").is_err());
        assert!(validate_idempotency_key("has space").is_err());
        assert!(validate_idempotency_key(&"a".repeat(129)).is_err());
    }
}

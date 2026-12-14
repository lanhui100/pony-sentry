/**
 * Validates that an optional URL uses http:// or https:// only (blocks javascript:, data:, vbscript:, etc.).
 */
export function isSafeHttpUrl(raw) {
  if (typeof raw !== 'string') return false
  const trimmed = raw.trim()
  if (!trimmed) return false
  try {
    const parsed = new URL(trimmed)
    return parsed.protocol === 'https:' || parsed.protocol === 'http:'
  } catch {
    return false
  }
}

/**
 * Normalizes list endpoints that return either a bare JSON array (e.g. /workspaces, /tokens)
 * or a paginated envelope ({ items: [...], total }).
 */
export function normalizeListPayload(data) {
  if (Array.isArray(data)) return data
  if (data && Array.isArray(data.items)) return data.items
  return []
}

/**
 * Must match crates/core/src/requirements.rs RequirementStatus::can_transition_to verbatim.
 */
export const ALLOWED_TRANSITIONS = Object.freeze({
  open: ['triaging', 'needs_clarification', 'awaiting_approval', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  triaging: ['open', 'needs_clarification', 'awaiting_approval', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  needs_clarification: ['open', 'triaging', 'planned', 'rejected', 'duplicate'],
  awaiting_approval: ['planned', 'open', 'rejected', 'duplicate'],
  planned: ['open', 'triaging', 'needs_clarification', 'awaiting_approval', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  in_progress: ['planned', 'needs_clarification', 'resolved', 'rejected', 'duplicate'],
  resolved: ['open'],
  rejected: ['open'],
  duplicate: ['open'],
})

export function allowedNextStatuses(currentStatus) {
  return ALLOWED_TRANSITIONS[currentStatus] || []
}

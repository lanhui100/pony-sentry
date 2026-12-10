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
  open: ['triaging', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  triaging: ['open', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  planned: ['open', 'triaging', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  in_progress: ['planned', 'resolved', 'rejected', 'duplicate'],
  resolved: ['open'],
  rejected: ['open'],
  duplicate: ['open'],
})

export function allowedNextStatuses(currentStatus) {
  return ALLOWED_TRANSITIONS[currentStatus] || []
}

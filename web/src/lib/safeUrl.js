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

export const ALLOWED_TRANSITIONS = Object.freeze({
  open: ['triaging', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  triaging: ['open', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  planned: ['open', 'triaging', 'in_progress', 'resolved', 'rejected', 'duplicate'],
  in_progress: ['open', 'planned', 'resolved', 'rejected', 'duplicate'],
  resolved: ['open'],
  rejected: ['open'],
  duplicate: ['open'],
})

export function allowedNextStatuses(currentStatus) {
  return ALLOWED_TRANSITIONS[currentStatus] || []
}

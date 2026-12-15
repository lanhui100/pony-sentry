import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { isSafeHttpUrl, allowedNextStatuses, normalizeListPayload } from '../src/lib/safeUrl.js'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const srcDir = path.resolve(__dirname, '../src')

function walkVueFiles(dir) {
  const out = []
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walkVueFiles(full))
    else if (entry.name.endsWith('.vue')) out.push(full)
  }
  return out
}

test('isSafeHttpUrl allows http/https and rejects XSS schemes', () => {
  assert.equal(isSafeHttpUrl('https://github.com/lanhui100/pony-sentry'), true)
  assert.equal(isSafeHttpUrl('http://localhost:3000'), true)
  assert.equal(isSafeHttpUrl('javascript:alert(1)'), false)
  assert.equal(isSafeHttpUrl('JAVASCRIPT:alert(1)'), false)
  assert.equal(isSafeHttpUrl('data:text/html,<script>alert(1)</script>'), false)
  assert.equal(isSafeHttpUrl(''), false)
  assert.equal(isSafeHttpUrl(null), false)
})

test('normalizeListPayload handles both bare JSON arrays and { items } envelopes', () => {
  assert.deepEqual(normalizeListPayload([{ slug: 'a' }]), [{ slug: 'a' }])
  assert.deepEqual(normalizeListPayload({ items: [{ id: '1' }], total: 1 }), [{ id: '1' }])
  assert.deepEqual(normalizeListPayload(null), [])
  assert.deepEqual(normalizeListPayload({}), [])
})

test('allowedNextStatuses exhaustively matches crates/core/src/requirements.rs', () => {
  assert.deepEqual(allowedNextStatuses('open'), ['triaging', 'needs_clarification', 'awaiting_approval', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('triaging'), ['open', 'needs_clarification', 'awaiting_approval', 'planned', 'in_progress', 'resolved', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('needs_clarification'), ['open', 'triaging', 'planned', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('awaiting_approval'), ['planned', 'open', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('planned'), ['open', 'triaging', 'needs_clarification', 'awaiting_approval', 'in_progress', 'resolved', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('in_progress'), ['planned', 'needs_clarification', 'resolved', 'rejected', 'duplicate'])
  assert.deepEqual(allowedNextStatuses('resolved'), ['open'])
  assert.deepEqual(allowedNextStatuses('rejected'), ['open'])
  assert.deepEqual(allowedNextStatuses('duplicate'), ['open'])
  assert.deepEqual(allowedNextStatuses('unknown'), [])
})

test('no Vue component uses v-html (XSS defense for untrusted requirements)', () => {
  const vueFiles = walkVueFiles(srcDir)
  assert.ok(vueFiles.length >= 3)
  for (const file of vueFiles) {
    const content = fs.readFileSync(file, 'utf8')
    assert.equal(/\bv-html\b/.test(content), false, `v-html found in ${file}`)
  }
})

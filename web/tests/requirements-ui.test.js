import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { isSafeHttpUrl, allowedNextStatuses } from '../src/lib/safeUrl.js'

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

test('allowedNextStatuses matches frozen 7-state transition matrix', () => {
  assert.deepEqual(allowedNextStatuses('resolved'), ['open'])
  assert.deepEqual(allowedNextStatuses('rejected'), ['open'])
  assert.deepEqual(allowedNextStatuses('duplicate'), ['open'])
  assert.ok(allowedNextStatuses('open').includes('planned'))
  assert.ok(allowedNextStatuses('in_progress').includes('resolved'))
})

test('no Vue component uses v-html (XSS defense for untrusted requirements)', () => {
  const vueFiles = walkVueFiles(srcDir)
  assert.ok(vueFiles.length >= 3)
  for (const file of vueFiles) {
    const content = fs.readFileSync(file, 'utf8')
    assert.equal(/\bv-html\b/.test(content), false, `v-html found in ${file}`)
  }
})

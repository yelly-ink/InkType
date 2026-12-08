import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readdirSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

// Pages like index.mjs need the browser's React, so no other test imports them; a syntax error
// there left the Settings window blank.
test('every UI module parses', () => {
  const dir = fileURLToPath(new URL('../ui/', import.meta.url))
  for (const f of readdirSync(dir).filter((n) => n.endsWith('.mjs'))) {
    const r = spawnSync(process.execPath, ['--check', dir + f], { encoding: 'utf8' })
    assert.equal(r.status, 0, `${f}: ${r.stderr}`)
  }
})

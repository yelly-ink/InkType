import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

// The Rust registry writes this (settings.rs schema_fixture_is_current); only Typist's rows matter here.
const all = JSON.parse(readFileSync(new URL('./fixtures/settings-schema.json', import.meta.url), 'utf8'))
const entries = all.filter((e) => e.section === 'typist')
const defaults = Object.fromEntries(entries.map((e) => [e.key, e.default]))
const L = await import('../ui/typist-logic.mjs')

test('every Typist row has words and a place, and no Lab row is among them', () => {
  assert.deepEqual([...entries.map((e) => e.key).filter((k) => !L.NO_ROW.includes(k))].sort(), L.ORDER.filter((k) => k !== 'chatApiKey').sort())
  for (const k of L.ORDER) assert.ok(L.LABELS[k]?.label, k)
  assert.ok(!entries.some((e) => e.key.startsWith('lab.')))
})

test('typing suggestions: on by default, everywhere until an app or site is turned off, a reason for every state', () => {
  assert.equal(defaults['typing.enabled'], true, 'Typist is the feature')
  assert.equal(L.typingWeek({ shown: 52, keysSaved: 312, takenPct: 41, greyMedianMs: 650 }), 'This week: 312 keys saved, 41% of suggestions taken, grey in 0.7 s.')
  assert.equal(L.typingWeek({ shown: 0 }), '', 'nothing before the first suggestion')
  assert.equal(defaults['typing.off'], '', 'nothing is off at first')
  assert.ok(!entries.some((e) => e.key === 'typing.apps'), 'the old allow list is gone')
  assert.match(L.LABELS['typing.off'].label, /^Off in/)
  assert.equal(L.typingName('com.tinyspeck.slackmacgap'), 'Slack')
  assert.equal(L.typingWith('com.apple.TextEdit', 'https://Example.com/a?b'), 'com.apple.TextEdit,example.com')
  assert.equal(L.typingWith('com.apple.TextEdit', 'com.apple.TextEdit'), null, 'already there')
  assert.equal(L.typingWith('', 'not a host'), null)
  assert.equal(L.typingWith('', 'x;y'), null)
  assert.equal(L.typingWithout('a.b,c.d', 'a.b'), 'c.d')
  for (const s of ['ready', 'off', 'secure', 'private', 'denied', 'offhere', 'paused', 'nofield', 'short', 'midword', 'midline', 'secret', 'noollama', 'missing', 'nomodel', 'failed', 'empty', 'weak', 'mark', 'rwcode', 'rwlong', 'rwempty', 'rwfailed', 'rwsame', 'rwlost', 'same', 'budget', 'notset', 'macos', 'helper', 'device', 'disabled', 'notready', 'unavailable', 'timeout', 'refused', 'language', 'busy', 'chatnourl', 'chatnomodel', 'chatoff']) assert.ok(L.TYPING_WHY[s], s)
  for (const line of Object.values(L.TYPING_WHY)) assert.ok(!/\bLab\b|Settings > Answers/.test(line), line)
})

test('the state line says Off, waits for Accessibility, or gives the typist\'s reason', () => {
  const on = { ...defaults }
  assert.equal(L.stateLine({ ...on, 'typing.backward': false, 'typing.forward': false }, null), 'Off.')
  assert.match(L.stateLine({ ...on, 'typing.enabled': false }, null), /menu bar/)
  assert.match(L.stateLine(on, { accessibility: false }), /Accessibility/)
  assert.equal(L.stateLine(on, { accessibility: true, typing: { state: 'secure' } }), L.TYPING_WHY.secure)
  assert.equal(L.stateLine(on, { accessibility: true, typing: { state: 'ready' } }), L.TYPING_WHY.fwdoff, 'Forward off: no promise of grey words')
  assert.equal(L.stateLine({ ...on, 'typing.forward': true }, { accessibility: true, typing: { state: 'ready' } }), L.TYPING_WHY.ready)
})

test('layout A: Backward first and on, Forward off, each with its own rows', () => {
  assert.equal(defaults['typing.backward'], true)
  assert.equal(defaults['typing.forward'], false)
  assert.equal(defaults['typing.trigger'], 'spaces')
  assert.equal(defaults['typing.writeIn'], 'same')
  assert.deepEqual(L.GROUPS[0], ['typing.backward', 'typing.trigger', 'typing.writeIn'])
  assert.deepEqual(L.GROUPS[1].slice(0, 2), ['typing.forward', 'typing.with'])
  assert.deepEqual(entries.find((e) => e.key === 'typing.trigger').choices, Object.keys(L.LABELS['typing.trigger'].choices))
  assert.deepEqual(entries.find((e) => e.key === 'typing.writeIn').choices, Object.keys(L.LABELS['typing.writeIn'].choices))
  assert.match(L.backwardHelp(defaults), /two spaces after a sentence, three for a paragraph/)
  assert.match(L.backwardHelp({ 'typing.trigger': 'marks' }), /;; after a sentence, ;;; for a paragraph/)
  // A switch turned on also turns the hidden master back on; off leaves it alone.
  assert.deepEqual(L.switchSet('typing.forward', true), { 'typing.forward': true, 'typing.enabled': true })
  assert.deepEqual(L.switchSet('typing.backward', false), { 'typing.backward': false })
})

test('one line on macOS\'s double-space period, only while it is on and two spaces is the trigger', () => {
  assert.match(L.periodLine(defaults, { periodSub: true }), /two spaces into "\. ".*uses ;; there.*Keyboard > Text Input > Edit/)
  assert.equal(L.periodLine(defaults, { periodSub: false }), '')
  assert.equal(L.periodLine({ 'typing.trigger': 'marks' }, { periodSub: true }), '')
})

test('Write in: a line only when the language is not there to translate into', () => {
  const v = { ...defaults, 'typing.writeIn': 'ja' }
  assert.match(L.writeInLine(v, { pack: { status: 'supported' } }), /Japanese isn't downloaded.*Translation Languages; Typist never downloads it/)
  assert.equal(L.writeInLine(v, { pack: { status: 'installed' } }), '')
  assert.equal(L.writeInLine(defaults, { pack: { status: 'supported' } }), '', 'same language: nothing to translate')
  assert.match(L.writeInLine(v, { pack: { status: 'macos' } }), /macOS 26/)
})

test("Suggest with: Apple's model, Auto by default, with its readiness and one fix line", () => {
  assert.equal(defaults['typing.with'], 'auto')
  assert.deepEqual(entries.find((e) => e.key === 'typing.with').choices, ['auto', 'apple', 'ollama', 'chatapi'])
  const v = (w) => ({ ...defaults, 'typing.with': w })
  assert.match(L.typingModelLine(v('apple'), { ready: true, reason: '' }), /ready/)
  assert.match(L.typingModelLine(v('apple'), { ready: false, reason: 'disabled' }), /Apple Intelligence is off\. Turn on Apple Intelligence in System Settings/)
  assert.match(L.typingModelLine(v('auto'), { ready: false, reason: 'notready' }), /model downloading\. Wait/)
  assert.match(L.typingModelLine(v('auto'), { ready: false, reason: 'notset' }), /none is picked yet.*never downloads a model/)
  assert.equal(L.typingModelLine(v('apple'), { ready: false, reason: 'notset' }), '')
  assert.match(L.typingModelLine(v('chatapi'), null), /your Chat API endpoint\. It leaves this Mac/)
  assert.ok(!L.rowShown('typing.ollamaModel', v('chatapi')) && L.rowShown('typing.ollamaModel', v('auto')))
})

test('Chat API: off by default, nothing filled in, its rows only while it is picked, the key never in settings', () => {
  assert.equal(defaults['typing.chatApiUrl'], '')
  assert.equal(defaults['typing.chatApiModel'], '')
  assert.ok(!entries.some((e) => /key/i.test(e.key)), 'the key is not a setting')
  for (const k of ['typing.chatApiUrl', 'typing.chatApiModel']) assert.equal(entries.find((e) => e.key === k).shareable, false, k)
  const v = (w) => ({ ...defaults, 'typing.with': w })
  for (const k of L.CHAT_API_ROWS) {
    assert.ok(L.rowShown(k, v('chatapi')), k)
    for (const w of ['auto', 'apple', 'ollama']) assert.ok(!L.rowShown(k, v(w)), `${k} ${w}`)
  }
  assert.match(L.chatKeyLine({ chatApi: { keySaved: true } }), /Saved in your login Keychain/)
  assert.match(L.chatKeyLine(null), /Optional.*never in the settings file/)
})

test('Settings never prints null, false or an empty line from a row that is not there', () => {
  const kept = { tag: 'p' }
  assert.deepEqual(L.present([kept, null, false, '', undefined, kept]), [kept, kept])
  const src = readFileSync(new URL('../ui/settings.mjs', import.meta.url), 'utf8')
  assert.match(src, /replaceChildren\(\.\.\.present\(\[/, 'render() filters what it hands replaceChildren')
})

// Typist Settings: one page, saved on change. Rows come from the backend's Typist entries; words
// from typist-logic.mjs. The status lines refresh every 2 s without redrawing the rows, so a field
// being typed in keeps its focus.

import { GROUPS, LABELS, backwardHelp, chatKeyLine, periodLine, present, rowShown, stateLine, switchSet, typingList, typingModelLine, typingName, typingWeek, typingWith, typingWithout, writeInLine } from './typist-logic.mjs'

const STATUS_MS = 2000
const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args || {})

let view = { entries: [], values: {} }
let status = null
let error = ''

function el(tag, props = {}, ...kids) {
  const n = document.createElement(tag)
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on')) n.addEventListener(k.slice(2).toLowerCase(), v)
    else if (k === 'className') n.className = v
    else if (v === true) n.setAttribute(k, '')
    else if (v !== false && v != null) n.setAttribute(k, v)
  }
  for (const c of kids.flat()) if (c != null && c !== false) n.append(c)
  return n
}

async function save(set) {
  try {
    view = await invoke('settings_set', { data: { set } })
    error = ''
  } catch (e) {
    error = e?.message || String(e)
  }
  render()
}

function control(e) {
  const k = e.key
  const v = view.values[k]
  const ro = !!view.readOnly
  const id = `c-${k}`
  if (e.type === 'bool') return el('input', { id, type: 'checkbox', role: 'switch', className: 'toggle', checked: !!v, disabled: ro, 'aria-label': LABELS[k]?.label, onChange: (ev) => save(switchSet(k, ev.target.checked)) })
  if (e.type === 'choice') {
    const words = LABELS[k]?.choices || {}
    const s = el('select', { id, disabled: ro, 'aria-label': LABELS[k]?.label, onChange: (ev) => save({ [k]: ev.target.value }) },
      e.choices.map((c) => el('option', { value: c }, words[c] || c)))
    s.value = v
    return s
  }
  if (e.type === 'int') return el('input', { id, type: 'number', min: e.min, max: e.max, value: v, disabled: ro, 'aria-label': LABELS[k]?.label, onChange: (ev) => save({ [k]: Number(ev.target.value) }) })
  if (k === 'typing.off') return null
  return el('input', { id, type: 'text', value: v ?? '', placeholder: LABELS[k]?.placeholder || null, disabled: ro, 'aria-label': LABELS[k]?.label, onChange: (ev) => save({ [k]: ev.target.value.trim() }) })
}

/** The Chat API key goes straight to the login Keychain; the field never shows a saved key. */
function keyRow() {
  const words = LABELS.chatApiKey
  const input = el('input', { id: 'c-chatApiKey', type: 'password', autocomplete: 'off', placeholder: words.placeholder, 'aria-label': words.label, onKeyDown: async (ev) => {
    if (ev.key !== 'Enter') return
    try {
      await invoke('chat_api_key', { key: ev.target.value })
      ev.target.value = ''
      error = ''
    } catch (e) {
      error = e?.message || String(e)
    }
    await poll()
    render()
  } })
  return el('div', { className: 'row' },
    el('label', { className: 'lab', for: 'c-chatApiKey' }, el('b', {}, words.label), el('span', { id: 'chatkey', className: 'help' })),
    input)
}

function appsRow(k) {
  const list = typingList(view.values[k])
  return el('div', { className: 'lab' },
    el('b', {}, LABELS[k].label),
    el('span', { className: 'help' }, LABELS[k].help),
    el('div', { className: 'badges', role: 'list' }, list.map((a) => el('span', { role: 'listitem', className: 'badge' }, typingName(a),
      el('button', { className: 'link', 'aria-label': `Remove ${typingName(a)}`, onClick: () => save({ [k]: typingWithout(view.values[k], a) }) }, '×')))),
    el('input', { type: 'text', placeholder: 'Add an app id or a site, then ↵', 'aria-label': 'Add an app or site', onKeyDown: (ev) => {
      if (ev.key !== 'Enter') return
      const next = typingWith(view.values[k], ev.target.value)
      if (next !== null) save({ [k]: next })
    } }))
}

function row(e) {
  const k = e.key
  if (!rowShown(k, view.values)) return null
  if (k === 'chatApiKey') return keyRow()
  if (k === 'typing.off') return el('div', { className: 'row' }, appsRow(k))
  const words = LABELS[k] || { label: k }
  const help = k === 'typing.backward' ? backwardHelp(view.values) : words.help
  const extra = {
    'typing.backward': [el('span', { id: 'state', className: 'state' })],
    'typing.writeIn': [el('span', { id: 'writein', className: 'help' })],
    'typing.forward': [el('span', { id: 'week', className: 'help' })],
    'typing.with': [el('span', { id: 'model', className: 'help' })],
  }[k] || []
  return el('div', { className: 'row' },
    el('label', { className: 'lab', for: `c-${k}` }, el('b', {}, words.label), help && el('span', { className: 'help' }, help), extra),
    control(e))
}

/** The line on macOS's double-space period, at the end of the Backward group. */
function periodRow() {
  return el('div', { className: 'row', id: 'period-row' }, el('span', { id: 'period', className: 'help' }))
}

function accessRow() {
  return el('div', { className: 'row' },
    el('div', { className: 'lab' }, el('b', {}, 'Accessibility'), el('span', { id: 'access', className: 'help' })),
    el('button', { id: 'access-btn', onClick: () => invoke('open_accessibility') }, 'Open System Settings'))
}

function render() {
  const rows = (keys) => keys.map((k) => (k === 'chatApiKey' ? { key: k } : view.entries.find((e) => e.key === k))).filter(Boolean).map(row)
  const [backward, forward, apps] = GROUPS
  const root = document.getElementById('root')
  root.replaceChildren(...present([
    el('h1', {}, 'Typist'),
    el('p', { className: 'sub' }, 'Fixes what you just typed, and can suggest the next words, in any app.'),
    error && el('p', { className: 'warn', role: 'alert' }, error),
    view.readOnly && el('p', { className: 'warn' }, view.readOnly),
    el('div', { className: 'group' }, rows(backward), periodRow()),
    el('div', { className: 'group' }, rows(forward)),
    el('div', { className: 'group' }, rows(apps)),
    el('div', { className: 'group' }, accessRow()),
    el('p', { className: 'foot', id: 'version' })]))
  paint()
}

/** The live lines only: Accessibility, the typist's state, the model line, the key line and the version. */
function paint() {
  const set = (id, text, cls) => { const n = document.getElementById(id); if (n) { n.textContent = text; if (cls != null) n.className = cls } }
  const on = status?.accessibility === true
  set('access', on ? 'On. Typist can read the text before the cursor.' : 'Off. Typist needs it to see where you type: turn on Typist in Privacy & Security > Accessibility.', on ? 'help ok' : 'help warn')
  const btn = document.getElementById('access-btn')
  if (btn) btn.hidden = on
  set('state', stateLine(view.values, status))
  const period = periodLine(view.values, status)
  set('period', period)
  const pr = document.getElementById('period-row')
  if (pr) pr.hidden = !period
  set('writein', writeInLine(view.values, status))
  set('week', typingWeek(status?.typingWeek))
  set('model', typingModelLine(view.values, status?.local?.apple, status?.local?.ollama))
  set('chatkey', chatKeyLine(status))
  set('version', status ? `Typist ${status.version}` : '')
}

async function poll() {
  try { status = await invoke('status') } catch { /* the next poll tries again */ }
  paint()
}

view = await invoke('settings_get')
await poll()
render()
setInterval(poll, STATUS_MS)

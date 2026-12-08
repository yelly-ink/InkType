// Typist Settings' pure helpers and words: no Lab, no card, no Answers page.

export const LABELS = {
  'typing.backward': { label: 'Backward: fix what you typed' },
  'typing.trigger': { label: 'Trigger', choices: { spaces: 'Two spaces / three spaces', marks: ';; / ;;;' } },
  'typing.writeIn': {
    label: 'Write in',
    choices: {
      same: 'Same language as I type', en: 'English', 'zh-Hans': 'Chinese (Simplified)', 'zh-Hant': 'Chinese (Traditional)', ja: 'Japanese',
      ko: 'Korean', es: 'Spanish', fr: 'French', de: 'German', it: 'Italian', pt: 'Portuguese', ru: 'Russian', hi: 'Hindi', vi: 'Vietnamese',
    },
  },
  'typing.forward': {
    label: 'Forward: next words in grey',
    help: 'Grey words at the cursor after a pause. Tab adds the next word. Off: Typist only fixes what you typed.',
  },
  'typing.with': {
    label: 'Suggest with',
    choices: {
      auto: "Auto: Apple's on-device model when ready, else Ollama",
      apple: "Apple's on-device model",
      ollama: 'Ollama on this Mac',
      chatapi: 'Chat API (your endpoint; your typing leaves this Mac)',
    },
  },
  'typing.ollamaModel': { label: 'Ollama model', help: 'Typist never downloads a model. Install one with ollama pull in a terminal.' },
  'typing.chatApiUrl': { label: 'Chat API endpoint', help: 'An OpenAI-compatible base URL. Use https, or http only for a server on this Mac.', placeholder: 'https://…/v1' },
  'typing.chatApiModel': { label: 'Chat API model', placeholder: 'model name' },
  chatApiKey: { label: 'Chat API key', placeholder: 'Not set' },
  'typing.pauseMs': { label: 'Pause before suggesting (ms)', help: 'How long after your last key Typist asks. 150 to 2000.' },
  'typing.off': {
    label: 'Off in these apps and sites',
    help: "Typist works in every app and site except these. Add an app id or a site (example.com also covers its subdomains), or use Turn Off in the menu bar while you're there. Typist never looks in password fields, private windows, terminals or password managers, or while Secure Input is on. Nothing you type is saved or logged; only counts are kept.",
  },
}

/** The groups rows show in (layout A): Backward first, then Forward, then where Typist works. */
export const GROUPS = [
  ['typing.backward', 'typing.trigger', 'typing.writeIn'],
  ['typing.forward', 'typing.with', 'typing.ollamaModel', 'typing.chatApiUrl', 'typing.chatApiModel', 'chatApiKey', 'typing.pauseMs'],
  ['typing.off'],
]
export const ORDER = GROUPS.flat()
/** Typist keys with no row: typing.enabled, the master switch the menu bar's Typing Suggestions turns back on. */
export const NO_ROW = ['typing.enabled']

/** The help under Backward's switch, in the words of the trigger picked. */
export function backwardHelp(values) {
  return values?.['typing.trigger'] === 'marks'
    ? 'Type ;; after a sentence, ;;; for a paragraph. Tab replaces, Esc keeps yours.'
    : 'Type two spaces after a sentence, three for a paragraph. Tab replaces, Esc keeps yours.'
}

/** The one line on macOS's "Add period with double-space": only while it is on and two spaces is the trigger. */
export function periodLine(values, status) {
  if (values?.['typing.trigger'] === 'marks' || !status?.periodSub) return ''
  return '⚠ macOS turns two spaces into ". " in TextEdit, Notes and Mail (Add period with double-space is on), so Typist uses ;; there. To use two spaces everywhere, turn that off in System Settings > Keyboard > Text Input > Edit.'
}

/** A line under Write in only when the translation can't run: the language isn't downloaded, or there is none. */
export function writeInLine(values, status) {
  const to = values?.['typing.writeIn']
  const st = status?.pack?.status
  if (!to || to === 'same' || !st || st === 'installed') return ''
  const name = LABELS['typing.writeIn'].choices[to] || to
  if (st === 'supported') return `${name} isn't downloaded for translation, so fixes stay untranslated. Add it in System Settings > General > Language & Region > Translation Languages; Typist never downloads it.`
  if (st === 'unsupported') return `Apple's Translation can't translate into ${name} here, so fixes stay untranslated.`
  if (st === 'macos' || st === 'helper') return 'Translation needs macOS 26, so fixes stay untranslated.'
  return ''
}

/** A switch turned on also turns the master back on, which only the menu bar can otherwise. */
export function switchSet(key, on) {
  return on ? { [key]: true, 'typing.enabled': true } : { [key]: false }
}

export const TYPING_WHY = {
  ready: 'On: suggestions show after a typing pause.',
  fwdoff: 'On: fixes what you typed. Forward is off, so no grey words.',
  off: 'Off.',
  secure: 'Waiting: Secure Input or a password field is active, so nothing is read.',
  private: 'Not in private browser windows.',
  denied: 'Never in terminals, password managers or Typist itself.',
  offhere: 'Off here: this app or site is on your list below.',
  paused: 'Dismissed with Esc: back in a few seconds.',
  nofield: 'Waiting for a text field with a cursor.',
  short: 'Waiting for at least 3 words before the cursor.',
  midword: 'Suggestions show only at the end of a line.',
  midline: 'Suggestions show only at the end of a line.',
  secret: 'The text before the cursor looks like it holds a key or password, so nothing was asked.',
  noollama: "Ollama isn't running on this Mac. Start it, or pick another model under Suggest with.",
  missing: "That Ollama model isn't installed. Install it with Ollama in a terminal.",
  nomodel: 'Pick an Ollama model below.',
  failed: "The model didn't answer.",
  empty: 'The model had nothing to add.',
  weak: 'Held back a weak suggestion (one word, repeated text or a guess).',
  same: 'Nothing new before the cursor since the last suggestion, so nothing was asked.',
  budget: 'Resting the model for a few seconds: it was slow or asked very often.',
  mark: 'Paused after a ; (type ;; after a sentence to fix it).',
  rwcode: 'No rewrite here: ;; looks like code, or this app is a code editor or terminal.',
  rwlong: 'No rewrite: the span is over 2,000 characters.',
  rwempty: 'No rewrite: nothing before the ;; to rewrite.',
  rwfailed: "The rewrite didn't come back. Check Suggest with below.",
  rwsame: 'The rewrite matched your text, so nothing was shown.',
  rwlost: 'No rewrite shown: the model left out part of what you wrote, so your text stays as typed.',
  notset: "No on-device model is picked yet. Pick Apple's model or Ollama under Suggest with.",
  macos: "Apple's model needs macOS 26.",
  helper: "Apple's model: its helper is missing from this build of Typist.",
  device: "This Mac can't run Apple Intelligence. Pick Ollama under Suggest with.",
  disabled: "Apple's model is off: turn on Apple Intelligence in System Settings > Apple Intelligence & Siri, or pick Ollama.",
  notready: 'Apple Intelligence is still downloading its model. Suggestions start once it is ready.',
  unavailable: "Apple's model isn't available right now.",
  timeout: 'The model took too long, so nothing was shown.',
  refused: 'The model declined to continue this text.',
  language: "Apple's model doesn't support this language.",
  busy: 'The model is busy. The next pause asks again.',
  chatnourl: 'Enter your Chat API endpoint below.',
  chatnomodel: 'Enter the Chat API model below.',
  chatoff: "Couldn't reach your Chat API endpoint.",
}

/** The state line under Backward's switch: what the typist is doing now, or why it waits. */
export function stateLine(values, status) {
  if (!values?.['typing.backward'] && !values?.['typing.forward']) return TYPING_WHY.off
  if (!values?.['typing.enabled']) return 'Off: turn on Typing Suggestions in the menu bar.'
  if (status && status.accessibility === false) return 'Waiting for Accessibility (below).'
  const st = status?.typing?.state
  if ((!st || st === 'ready') && !values['typing.forward']) return TYPING_WHY.fwdoff
  return TYPING_WHY[st] || TYPING_WHY.ready
}

/** The line under Suggest with: what answers now, and how to fix it when it can't. */
export function typingModelLine(values, apple, ollama) {
  const w = values['typing.with']
  if (w === 'chatapi') return 'Each pause sends the text before the cursor to your Chat API endpoint. It leaves this Mac.'
  if (w === 'ollama') return ollama?.notset ? '' : ollama ? (ollama.running ? `Ollama: running, ${(ollama.models || []).length} model${(ollama.models || []).length === 1 ? '' : 's'} installed.` : "Ollama isn't running on this Mac.") : ''
  if (!apple || apple.reason === 'notset') {
    return w === 'auto' ? "Auto needs an on-device model, and none is picked yet. Pick Apple's model or Ollama here. Typist never downloads a model." : ''
  }
  const fix = { disabled: 'Turn on Apple Intelligence in System Settings > Apple Intelligence & Siri.', notready: 'Wait for Apple Intelligence to finish downloading its model.', device: 'Pick Ollama instead.', macos: 'Update to macOS 26, or pick Ollama.', helper: 'Reinstall Typist.', unavailable: 'Try again later, or pick Ollama.' }
  if (apple.ready) return "Apple's on-device model is ready. Your typing stays on this Mac."
  const r = TYPING_WHY[apple.reason] ? apple.reason : 'unavailable'
  const status = { disabled: 'Apple Intelligence is off', notready: 'model downloading', device: 'not supported on this Mac', macos: 'needs macOS 26', helper: 'helper missing', unavailable: 'not available' }[r] || 'not available'
  return `Apple's model: ${status}. ${fix[r] || fix.unavailable}`
}

/** One line from typing_stats.rs summary(): the last 7 days, numbers only, or '' before any. */
export function typingWeek(w) {
  if (!w || !w.shown) return ''
  const parts = [`${Number(w.keysSaved || 0).toLocaleString()} keys saved`]
  if (w.takenPct >= 0) parts.push(`${w.takenPct}% of suggestions taken`)
  if (w.greyMedianMs) parts.push(`grey in ${(w.greyMedianMs / 1000).toFixed(1)} s`)
  return `This week: ${parts.join(', ')}.`
}

const TYPING_NAMES = {
  'com.apple.TextEdit': 'TextEdit', 'com.apple.Notes': 'Notes', 'com.apple.mail': 'Mail', 'com.tinyspeck.slackmacgap': 'Slack',
  'com.apple.Safari': 'Safari', 'com.google.Chrome': 'Chrome', 'com.microsoft.edgemac': 'Edge', 'org.mozilla.firefox': 'Firefox',
  'com.brave.Browser': 'Brave', 'company.thebrowser.Browser': 'Arc',
}

export const typingList = (v) => String(v || '').split(',').map((s) => s.trim()).filter(Boolean)
export const typingName = (id) => TYPING_NAMES[id] || id
export const typingWithout = (v, id) => typingList(v).filter((x) => x !== id).join(',')

/** The list with `typed` added (a pasted URL keeps only its host), or null when it isn't a bundle id or host, or is there already. */
export function typingWith(v, typed) {
  let t = String(typed || '').trim()
  const url = t.match(/^[a-z]+:\/\/([^/?#:]+)/i)
  if (url) t = url[1].toLowerCase()
  if (!/^[A-Za-z0-9._-]+$/.test(t) || !t.includes('.') || t.length > 200) return null
  const list = typingList(v)
  return list.includes(t) ? null : [...list, t].join(',')
}

/** Children for replaceChildren, which prints null, false and '' as text where el() would skip them. */
export const present = (kids) => kids.filter((k) => k != null && k !== false && k !== '')

/** The Chat API rows. chatApiKey has no setting: the login Keychain holds the key. */
export const CHAT_API_ROWS = ['typing.chatApiUrl', 'typing.chatApiModel', 'chatApiKey']

/** The Ollama model row matters only when Ollama may answer, the Chat API rows only while it is picked. */
export function rowShown(key, values) {
  const chat = values['typing.with'] === 'chatapi'
  if (key === 'typing.ollamaModel') return !chat
  return !CHAT_API_ROWS.includes(key) || chat
}

/** The help under the key row: whether a key is saved, never the key. */
export const chatKeyLine = (status) => (status?.chatApi?.keySaved ? 'Saved in your login Keychain. Clear the field and press ↵ to remove it.' : 'Optional. Kept in your login Keychain, never in the settings file.')

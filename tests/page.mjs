// The page in a real browser, on a throwaway store: what an open page says and keeps when the server restarts, and when
// Millryte answers in the Floor's place, on a Mac that gets its records from another one. Those answers are played here.
// Needs macOS, Chrome and Node 22 or later.
//   node tests/page.mjs [path to the floor binary]
import { spawn, execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const bin = process.argv[2] || 'target/debug/floor'
const dir = mkdtempSync(join(tmpdir(), 'floor-page-'))
// Nothing of whoever starts this: not the session, and not a caller or a folder that Millryte named.
const own = Object.entries(process.env).filter(([k]) => !/^(MILLRYTE|FLOOR|ALLELE|CLAUDE)_/.test(k))
const env = { ...Object.fromEntries(own), HOME: dir, FLOOR_DB: join(dir, 'f.db'), FLOOR_AGENT: 'tester' }
const kids = [], results = []
const sleep = ms => new Promise(r => setTimeout(r, ms))
const line = (stream, re) => new Promise(done => { let s = ''; stream.on('data', d => { s += d; const m = s.match(re); if (m) done(m[1]) }) })
const finish = code => { kids.forEach(k => k.kill()); setTimeout(() => { try { rmSync(dir, { recursive: true, force: true }) } catch {} process.exit(code) }, 500) }
setTimeout(() => { console.log('TIMED OUT'); finish(1) }, 150000)
const check = (name, ok) => { results.push(!!ok); console.log(ok ? 'ok  ' : 'FAIL', name) }

execFileSync(bin, ['join', '--project', 'p', '--area', 'a'], { env })
execFileSync(bin, ['say', 'A thread to close'], { env })
// In a terminal of its own, as a person runs it: only then is there a sign-in link.
const serve = async port => {
  const s = spawn('script', ['-q', '/dev/null', bin, 'serve', '--port', port], { env, stdio: ['ignore', 'pipe', 'pipe'] }); kids.push(s)
  return [s, await line(s.stdout, /(http:\S+#sign-in=[0-9a-f]{64})/)]
}
const stop = s => new Promise(r => { s.on('exit', r); s.kill() })
let [server, link] = await serve('0')
const { origin, port } = new URL(link)

// Without a window, with a new profile and no keychain, and with nothing to reach but this machine.
const chrome = spawn(process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', ['--headless=new', '--no-first-run',
  '--no-default-browser-check', '--use-mock-keychain', '--disable-background-networking', '--disable-component-update', '--disable-sync',
  '--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1', '--remote-debugging-port=0', `--user-data-dir=${dir}/chrome`, 'about:blank'])
kids.push(chrome)
const debug = await line(chrome.stderr, /127\.0\.0\.1:(\d+)/)
const attach = async t => {
  const ws = new WebSocket(t.webSocketDebuggerUrl); await new Promise(r => ws.onopen = r)
  let id = 0; const waiting = {}
  ws.onmessage = e => { const m = JSON.parse(e.data); waiting[m.id]?.(m.result) }
  const send = (method, params = {}) => new Promise(r => { waiting[++id] = r; ws.send(JSON.stringify({ id, method, params })) })
  const js = async x => (await send('Runtime.evaluate', { expression: x, returnByValue: true, awaitPromise: true })).result?.value
  const until = async (x, ms = 9000) => { for (const end = Date.now() + ms; Date.now() < end; await sleep(50)) if (await js(x)) return true; return false }
  return { send, js, until }
}
const tabs = async (path = '', o) => (await fetch(`http://127.0.0.1:${debug}/json${path}`, o)).json()
const { send, js, until } = await attach((await tabs()).find(t => t.type == 'page'))
// A new tab hides this one, and in a tab that is hidden for long Chrome lets a timer run only once a minute.
const front = () => send('Page.bringToFront')
const elsewhere = async url => attach(await tabs('/new?' + encodeURIComponent(url), { method: 'PUT' }))

const label = `document.querySelector('#m').textContent`, top = `document.querySelector('#s').textContent`
const typed = `document.querySelector('article input')?.value`
const readOnly = `/read-only/i.test(${label})`, signedIn = `${label} === ''`

await send('Page.navigate', { url: link })
check('the link signs the page in', await until(`[...document.querySelectorAll('article button')].some(b => b.textContent == 'Close thread') && ${signedIn}`))
await js(`document.querySelector('article button').click(); document.querySelector('article input').value = 'my reason'`)
// From here on: every text the top of the page shows, and a say over the answers it gets.
await js(`window.texts = []; new MutationObserver(() => texts.push(${label} + '|' + ${top})).observe(document.querySelector('header'), { childList: true, subtree: true, characterData: true })
  window.fail = 0; window.hold = false; window.real = fetch; window.instead = {}; window.sent = []
  window.fetch = async (u, o) => { sent.push(u); const i = instead[u]
    if (i) { if (i.once) delete instead[u]; if (i.down) throw Error('down')
      return new Response(i.cut ? new ReadableStream({ start: c => c.error(Error('cut')) }) : i.text, { status: i.status, headers: i.word ? { 'Millryte-Says': i.word } : {} }) }
    if (u != '/wall') return real(u, o); if (fail > 0) { fail--; throw Error('down') }
    const r = await real(u, o); if (hold) { hold = false; await new Promise(ok => window.release = ok) } return r }; 0`)

// First, with no answer missed: a missed one would hide a page that does not look again.
await stop(server); [server, link] = await serve(port)
check('after a restart it says read-only', await until(readOnly))
check('and keeps what was typed', await js(typed) == 'my reason')

// What Millryte says in the Floor's place, by its word. The last word is one that this page does not know. The texts have
// what would be a tag in HTML and end with a line break, as Millryte's do. One word comes with a status that is no error.
const words = [['unreachable', 503], ['not_done', 503], ['done', 502], ['unknown', 502], ['no_right', 403], ['a_new_word', 200]]
const text = word => `Tower <b>says</b> ${word}. Look again.\n`
const answers = (path, a) => js(`instead['${path}'] = ${JSON.stringify(a)}; 0`), asBefore = path => js(`delete instead['${path}']`)
const link0 = async () => { await js(`document.querySelector('#m').textContent = ''; location.hash = 'sign-in=' + '0'.repeat(64)`); await until(readOnly); return js(label) }
const notSignedIn = 'You are not signed in. Open the Floor from the Millryte menu again. Until then, this page is read-only.'
for (const [word, status] of words.filter(w => w[0] != 'no_right')) {
  await answers('/sign-in', { word, status, text: text(word) })
  check(`a sign-in that Millryte answers with ${word}: open the page again`, await link0() === notSignedIn)
}
// Whether this browser is signed in is for the Floor to say, and here it cannot be asked.
await answers('/wall', { word: 'unreachable', status: 503, text: text('unreachable') }); await until(`${top} === ${JSON.stringify(text('unreachable'))}`)
await js(`sent.length = 0; document.querySelector('#m').textContent = ''; location.hash = 'sign-in=' + '0'.repeat(64)`)
check('and as long as the Floor cannot be asked, only what Millryte says', await until(`sent.lastIndexOf('/wall') > sent.indexOf('/sign-in') && sent.includes('/sign-in')`)
  && await js(`${label} === '' && ${top} === ${JSON.stringify(text('unreachable'))}`))
await asBefore('/wall')
await answers('/sign-in', { down: true })
check('one that nobody answers says that', (await link0())?.startsWith('The sign-in did not reach the Floor. Open a new link. Read-only.'))
await answers('/sign-in', { status: 400, text: text('nothing') })
check('one without a word is shown with one full stop', (await link0())?.startsWith('Tower <b>says</b> nothing. Look again. Read-only.'))
await asBefore('/sign-in')
check('and one that the Floor refuses says why', (await link0())?.startsWith('That sign-in link was used already or is too old. Read-only.'))

// The same in a new tab, when the answer to the sign-in comes after the page has asked for the threads by itself.
const slow = async instead => {
  const tab = await attach(await tabs('/new?about:blank', { method: 'PUT' })); await tab.send('Page.enable')
  await tab.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.walls = 0; const real = fetch
    window.fetch = async (u, o) => { if (u == '/wall') walls++; if (u != '/sign-in') return real(u, o)
      const r = ${instead}; await new Promise(ok => window.release = ok); return r }` })
  await tab.send('Page.navigate', { url: `${origin}/#sign-in=${'0'.repeat(64)}` })
  const early = await tab.until(`window.release && walls && ${readOnly}`), before = await tab.js(label)
  await tab.js('release()'); await tab.until(`${label} !== ${JSON.stringify(before)}`, 2000)
  const after = await tab.js(label); await tab.send('Page.close'); return early && after
}
check('a late answer of Millryte to a sign-in in a new tab: open the page again', await slow(`new Response('x', { status: 502, headers: { 'Millryte-Says': 'unknown' } })`) === notSignedIn)
check('and a late refusal by the Floor says why', String(await slow('await real(u, o)')).startsWith('That sign-in link was used already or is too old. Read-only.'))

// An answer from before the sign-in, that arrives after it.
await js('hold = true'); await until('!!window.release')
const other = await elsewhere(link)
check('the new link signs in another tab', await other.until(signedIn) && await other.until(`!!document.querySelector('article button')`))
check('and the open page no longer says read-only, with its form still open', await until(signedIn) && await js(typed) == 'my reason')
await front(); await js(`texts.length = 0; release()`); await sleep(1000)
check('a late answer from before does not bring it back', !(await js(`texts.some(t => /read-only/i.test(t))`)) && await js(signedIn))

await answers('/sign-in', { word: 'unknown', status: 502, text: text('unknown') })
await js(`sent.length = 0; texts.length = 0; location.hash = 'sign-in=' + '0'.repeat(64)`); await until(`sent.includes('/sign-in') && texts.length`); await sleep(500)
check('who is signed in already is told nothing about a sign-in that Millryte answers', await js(`texts.length > 0 && texts.every(t => t.startsWith('|'))`) && await js(signedIn))
await asBefore('/sign-in')

await js('texts.length = 0; fail = 1'); await until('fail == 0'); await sleep(3500)
check('one missed answer changes nothing at the top', (await js('texts.length')) === 0)
await js('fail = 2')
check('two do: it says that it is not connected', await until(`/Not connected/.test(${top})`))
check('and that goes again, also while a form is open', await until(`/thread/.test(${top}) && !/Not connected/.test(${top})`) && await js(signedIn))

await js('texts.length = 0'); await answers('/wall', { word: 'unreachable', status: 503, text: text('unreachable'), once: true })
await until(`!instead['/wall']`); await sleep(3500)
check('one answer of Millryte in between changes nothing at the top', (await js('texts.length')) === 0)
for (const [word, status] of words) {
  await answers('/wall', { word, status, text: text(word) })
  check(`the top shows what Millryte says with ${word}, and nothing else`, await until(`${top} === ${JSON.stringify(text(word))} && !document.querySelector('#s *')`))
}
await answers('/wall', { status: 503, text: 'The Floor says something' })
check('without its word the page says that it is not connected', await until(`/^Not connected/.test(${top})`))
await asBefore('/wall')
check('and the page keeps asking, and comes back with what was typed', await until(`/thread/.test(${top})`) && await js(typed) == 'my reason')

const alert = `document.querySelector('article [role=alert]').textContent`
const press = name => js(`[...document.querySelectorAll('article button')].find(b => b.textContent == '${name}').click()`)
const canPress = name => `[...document.querySelectorAll('article button')].some(b => b.textContent == '${name}' && !b.disabled)`
// A new form each time: what one press leaves open is still said after the next one.
const form = () => js(`document.querySelector('article input').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
  ;[...document.querySelectorAll('article button')].find(b => b.textContent == 'Close thread').click(); document.querySelector('article input').value = 'my reason'; 0`)
await js('sent.length = 0')
for (const [word, status] of words) {
  await form(); await answers('/close', { word, status, text: text(word) }); await press('Close it')
  check(`a change shows what Millryte says with ${word}, and keeps what was typed`, await until(`${alert} === ${JSON.stringify(text(word))} && ${canPress('Close it')}`) && await js(typed) == 'my reason')
}
await sleep(3500)
check('and none is sent again by itself', await js(`sent.filter(u => u == '/close').length`) === words.length)

const pressed = async (a, path = '/close', name = 'Close it') => { await js('sent.length = 0'); await answers(path, a); await press(name); await until(`sent.includes('${path}') && ${canPress(name)}`); return js(alert) }
const says = (word, status) => ({ word, status, text: text(word) }), refused = says('not_done', 502)
const open = 'It is not known whether this was done. Load the page again and look.'
for (const [first, then] of [[says('unknown', 502), open], [says('a_new_word', 502), open], [{ down: true }, open], [says('done', 502), text('done')],
  [{ ...says('done', 502), cut: true }, open], [{ status: 502, text: 'Bad gateway' }, open], [{ status: 504, text: 'Time is up' }, open]]) {
  await form(); await pressed(first)
  check(`a refusal after ${first.word || first.status || 'no answer'}${first.cut ? ' that breaks off' : ''} does not say that nothing was done`, await pressed(refused) === then && await pressed({ status: 403, text: 'No.' }) === then)
}
await form(); await pressed(says('unknown', 502))
check('and one that was done after all says so', await pressed(says('done', 502)) === text('done'))
await form(); await pressed(refused)
check('a refusal after a refusal gives its own reason', await pressed(says('no_right', 403)) === text('no_right'))
await asBefore('/close')
// The Floor refuses the second press itself, because its restart ended the sign-in. The top still says what to do.
await form(); await pressed(says('unknown', 502)); await asBefore('/close'); await stop(server); [server, link] = await serve(port)
await js('sent.length = 0'); await press('Close it'); await until(`sent.includes('/close') && ${canPress('Close it')}`)
check('a refusal for want of a sign-in leaves that open too, and the top says read-only', await js(alert) === open && await until(readOnly) && await js(typed) == 'my reason')
const third = await elsewhere(link); await third.until(`${signedIn} && !!document.querySelector('article button')`); await front()
check('and once signed in again the page says so, with its form still open', await until(signedIn) && await js(typed) == 'my reason')

await press('Close it')
check('and the thread closes with the text that was kept', await until(`/my reason/.test(document.querySelector('main').textContent)`) && origin == await js('location.origin'))
await until(canPress('Reopen'))
// Without new threads the button stays the same one, also after a press that went through.
await answers('/wall', { down: true }); await pressed(says('unknown', 502), '/reopen', 'Reopen'); await pressed({ status: 200, text: '{}' }, '/reopen', 'Reopen')
check('after a press that went through, a refusal is about its own press again', await pressed(refused, '/reopen', 'Reopen') === text('not_done'))
await asBefore('/wall'); await until(`/thread/.test(${top}) && ${alert} === ''`); await answers('/reopen', refused); await press('Reopen')
check('Reopen shows what Millryte says too', await until(`${alert} === ${JSON.stringify(text('not_done'))} && ${canPress('Reopen')}`))
await asBefore('/reopen'); await press('Reopen')
check('and works when it is pressed again', await until(canPress('Close thread')))
finish(results.every(Boolean) ? 0 : 1)

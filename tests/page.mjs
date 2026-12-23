// The page in a real browser, on a throwaway store: what an open page says and keeps when the server restarts.
// Needs macOS, Chrome and Node 22 or later.
//   node tests/page.mjs [path to the floor binary]
import { spawn, execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const bin = process.argv[2] || 'target/debug/floor'
const dir = mkdtempSync(join(tmpdir(), 'floor-page-'))
const env = { ...process.env, HOME: dir, FLOOR_DB: join(dir, 'f.db'), FLOOR_AGENT: 'tester' }
const kids = [], results = []
const sleep = ms => new Promise(r => setTimeout(r, ms))
const line = (stream, re) => new Promise(done => { let s = ''; stream.on('data', d => { s += d; const m = s.match(re); if (m) done(m[1]) }) })
const finish = code => { kids.forEach(k => k.kill()); setTimeout(() => { try { rmSync(dir, { recursive: true, force: true }) } catch {} process.exit(code) }, 500) }
setTimeout(() => { console.log('TIMED OUT'); finish(1) }, 90000)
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

const chrome = spawn(process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', ['--headless=new', '--no-first-run', '--use-mock-keychain', '--remote-debugging-port=0', `--user-data-dir=${dir}/chrome`, 'about:blank'])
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
const elsewhere = async url => attach(await tabs('/new?' + encodeURIComponent(url), { method: 'PUT' }))

const label = `document.querySelector('#m').textContent`, top = `document.querySelector('#s').textContent`
const typed = `document.querySelector('article input')?.value`
const readOnly = `/Read-only/.test(${label})`, signedIn = `${label} === ''`

await send('Page.navigate', { url: link })
check('the link signs the page in', await until(`[...document.querySelectorAll('article button')].some(b => b.textContent == 'Close thread') && ${signedIn}`))
await js(`document.querySelector('article button').click(); document.querySelector('article input').value = 'my reason'`)
// From here on: every text the top of the page shows, and a say over the answers it gets.
await js(`window.texts = []; new MutationObserver(() => texts.push(${label} + '|' + ${top})).observe(document.querySelector('header'), { childList: true, subtree: true, characterData: true })
  window.fail = 0; window.hold = false; window.real = fetch
  window.fetch = async (u, o) => { if (u != '/wall') return real(u, o); if (fail > 0) { fail--; throw Error('down') }
    const r = await real(u, o); if (hold) { hold = false; await new Promise(ok => window.release = ok) } return r }; 0`)

// First, with no answer missed: a missed one would hide a page that does not look again.
await stop(server); [server, link] = await serve(port)
check('after a restart it says read-only', await until(readOnly))
check('and keeps what was typed', await js(typed) == 'my reason')
// An answer from before the sign-in, that arrives after it.
await js('hold = true'); await until('!!window.release')
const other = await elsewhere(link)
check('the new link signs in another tab', await other.until(signedIn) && await other.until(`!!document.querySelector('article button')`))
check('and the open page no longer says read-only, with its form still open', await until(signedIn) && await js(typed) == 'my reason')
await js(`texts.length = 0; release()`); await sleep(1000)
check('a late answer from before does not bring it back', !(await js(`texts.some(t => /Read-only/.test(t))`)) && await js(signedIn))

await js('texts.length = 0; fail = 1'); await until('fail == 0'); await sleep(3500)
check('one missed answer changes nothing at the top', (await js('texts.length')) === 0)
await js('fail = 2')
check('two do: it says that it is not connected', await until(`/Not connected/.test(${top})`))
check('and that goes again, also while a form is open', await until(`/thread/.test(${top}) && !/Not connected/.test(${top})`) && await js(signedIn))

await js(`[...document.querySelectorAll('article button')].find(b => b.textContent == 'Close it').click()`)
check('and the thread closes with the text that was kept', await until(`/my reason/.test(document.querySelector('main').textContent)`) && origin == await js('location.origin'))
finish(results.every(Boolean) ? 0 : 1)

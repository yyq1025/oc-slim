// Puts oc-slim in the place of the installed opencode, and opencode back, in folders of their own.
//   bun conformance/takeover.ts [oc-slim] [opencode]      DATABASE=<copy of a real opencode database> tests with that
//   DATABASE=ours tests with a database that oc-slim has made, and not opencode
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { spawn, type ChildProcess } from "node:child_process"
import { Database } from "bun:sqlite"
import { Model } from "./lib/model"

const own = path.resolve(process.argv[2] ?? `${import.meta.dir}/../target/debug/oc-slim`)
const opencode = process.argv[3] ?? Bun.which("opencode") ?? `${os.homedir()}/.opencode/bin/opencode`
const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "takeover-")))
const project = `${home}/project`, file = `${home}/state/opencode/service.json`, database = `${home}/data/opencode/opencode.db`
const port = 45000 + Math.floor(Math.random() * 3000)
const model = new Model(), chosen = { providerID: "fake", id: "fake" }
const env = {
  PATH: process.env.PATH!, SHELL: "/bin/sh", HOME: home, TMPDIR: `${home}/tmp`, LANG: "en_US.UTF-8", GIT_CONFIG_GLOBAL: "/dev/null",
  XDG_CONFIG_HOME: `${home}/config`, XDG_DATA_HOME: `${home}/data`, XDG_STATE_HOME: `${home}/state`, XDG_CACHE_HOME: `${home}/cache`,
  OC_SLIM_DISABLE_MODELS_FETCH: "1", OPENCODE_DISABLE_MODELS_FETCH: "1", OPENCODE_DISABLE_AUTOUPDATE: "1",
}
type Child = ChildProcess & { said: () => string; gone: Promise<number | null> }
const running = new Set<Child>()
let failed = 0

const entry = () => { try { return JSON.parse(fs.readFileSync(file, "utf8")) } catch { return undefined } }
const sorted = (v: any): any => Array.isArray(v) ? v.map(sorted) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sorted(v[k])])) : v
const same = (a: unknown, b: unknown) => JSON.stringify(sorted(a)) === JSON.stringify(sorted(b))
const check = (what: string, good: unknown, more: unknown = "") => { if (!good) failed++; console.log(good ? "ok  " : "FAIL", what, good ? "" : String(more).slice(0, 600)) }

function start(program: string, ...args: string[]): Child {
  const log = `${home}/${running.size}.log`, out = fs.openSync(log, "w")
  const child = spawn(program, args, { cwd: project, env, stdio: ["ignore", out, out] }) as Child
  child.said = () => fs.readFileSync(log, "utf8")
  child.gone = new Promise((done) => child.once("exit", done))
  running.add(child)
  return child
}
const service = () => start(opencode, "serve", "--service")
const takeover = (...args: string[]) => start(own, "serve", "--as-opencode", ...args)

async function call(method: string, url: string, body?: unknown): Promise<any> {
  const headers = { authorization: `Basic ${btoa("opencode:check")}`, "content-type": "application/json" }
  const answer = await fetch(`http://127.0.0.1:${port}${url}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
  const text = await answer.text()
  if (answer.status >= 400) throw new Error(`${method} ${url}: ${answer.status} ${text.slice(0, 300)}`)
  return text ? JSON.parse(text) : undefined
}
async function up(child: Child) {
  for (let left = 400; left; left--) {
    if (child.exitCode !== null) break
    if (entry()?.pid === child.pid) try { const info = await call("GET", "/api/info"); if (info.pid === child.pid) return info } catch {}
    await Bun.sleep(50)
  }
  throw new Error(`did not start: ${child.said().slice(-1500)}`)
}
async function all(url: string) {
  const found: any[] = []
  for (let cursor = ""; ; ) {
    const page = await call("GET", `${url}?limit=100${cursor && `&cursor=${encodeURIComponent(cursor)}`}`)
    found.push(...page.data)
    if (!page.data.length || !page.cursor?.next) return found
    cursor = page.cursor.next
  }
}
const messages = (id: string) => all(`/api/session/${id}/message`)
const create = async (title: string) => (await call("POST", "/api/session", { title, model: chosen, location: { directory: project } })).data.id as string
async function say(id: string, text: string) {
  await call("POST", `/api/session/${id}/prompt`, { text })
  for (let left = 600; left; left--) { await Bun.sleep(50); if (!(id in (await call("GET", "/api/session/active")).data)) return }
  throw new Error("still busy")
}
const git = (...args: string[]) => Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd: project, env })
const within = (child: Child, seconds: number) => Promise.race([child.gone, Bun.sleep(seconds * 1000).then(() => "still there")])

/** What a database is made of, however its SQL is written. */
function shape(file: string) {
  const db = new Database(file), all = (sql: string) => db.query(sql).values()
  const tables = all("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name").map(([name]) => {
    const indexes = all(`PRAGMA index_list("${name}")`).map(([, index, unique, origin, partial]) => {
      const only = String(all(`SELECT sql FROM sqlite_schema WHERE name = '${index}'`)[0]?.[0] ?? "").match(/ WHERE .*/i)?.[0].replaceAll("`", '"')
      return JSON.stringify([origin === "c" && index, unique, origin, partial, only, all(`PRAGMA index_xinfo("${index}")`)])
    })
    return [name, all(`PRAGMA table_xinfo("${name}")`), all(`PRAGMA foreign_key_list("${name}")`).map((key) => JSON.stringify(key.slice(2))).sort(), indexes.sort()]
  })
  const found = { tables, steps: all("SELECT id FROM migration ORDER BY id"), notes: all("SELECT key, value FROM kv ORDER BY key"), version: all("PRAGMA user_version") }
  db.close()
  return found
}

async function test() {
  for (const folder of ["config/opencode", "data/opencode", "tmp", "project"]) fs.mkdirSync(`${home}/${folder}`, { recursive: true })
  const ourOwn = process.env.DATABASE === "ours", real = ourOwn ? undefined : process.env.DATABASE
  if (real) fs.copyFileSync(real, database)
  fs.writeFileSync(`${home}/config/opencode/service.json`, JSON.stringify({ port, password: "check" }))
  const fake = { name: "Fake", capabilities: { tools: true }, limit: { context: 1000000, output: 8000 } }
  const provider = { name: "Fake", package: "@opencode/ai/providers/openai-compatible", settings: { baseURL: model.url, apiKey: "x" }, models: { fake } }
  const permissions = [{ action: "*", resource: "*", effect: "allow" }]
  fs.writeFileSync(`${home}/config/opencode/opencode.json`, JSON.stringify({ model: "fake/fake", small_model: "fake/fake", permissions, providers: { fake: provider } }))
  git("init", "-q"); fs.writeFileSync(`${project}/a.txt`, "one\n"); git("add", "."); git("commit", "-qm", "a")

  let made: ReturnType<typeof shape> | undefined, newest: string | undefined, said: unknown
  if (!real) {
    const older = `${home}/data/opencode/opencode-next.db`; fs.writeFileSync(older, "")
    // As if a start had been cut off right away.
    fs.writeFileSync(database, "")
    const early = takeover(); check("leaves older data to opencode", (await early.gone) === 1 && early.said().includes("from an older opencode") && !fs.statSync(database).size, early.said())
    fs.rmSync(older)
    const maker = takeover(); await up(maker); newest = await create("the first"); await say(newest, "say hello"); said = await messages(newest)
    maker.kill("SIGTERM"); check("makes the first database", (await maker.gone) === 0 && JSON.stringify(said).includes("You said: say hello"), maker.said()); made = shape(database)
    if (!ourOwn) { fs.rmSync(`${home}/data/opencode`, { recursive: true }); fs.mkdirSync(`${home}/data/opencode`) }
  }
  let server = service(); await up(server)
  if (ourOwn) { check("opencode reads the first session", same(await messages(newest!), said)); await say(newest!, "say and on"); check("and goes on with it", JSON.stringify(await messages(newest!)).includes("You said: say and on")) }
  if (made) check(ourOwn ? "opencode changes nothing about the tables" : "opencode makes the same tables", same(made, shape(database)), JSON.stringify([made, shape(database)]))
  const id = await create("changes a file"); await say(id, 'DO write {"path":"a.txt","content":"two\\n"}'); await say(id, "say one")
  // An answer the way opencode stored it before parts had rows of their own.
  const old = await create("old"); await say(old, "say an-old-answer")
  const db = new Database(database)
  const row = db.query("SELECT message_id, json_group_array(json(data)) parts FROM session_part WHERE session_id = ?").get(old) as any
  const parts = JSON.parse(row.parts).map(({ native: _, ...part }: any) => ({ ...part, state: { old: 1 } }))
  db.query("UPDATE session_message SET data = json_set(data, '$.content', json(?), '$.providerState', json('{\"old\":2}')) WHERE id = ?").run(JSON.stringify(parts), row.message_id)
  db.query("DELETE FROM session_part WHERE session_id = ?").run(old)
  const before = new Map<string, unknown>(); for (const session of await all("/api/session")) before.set(session.id, await messages(session.id))
  check("opencode reads the old answer", JSON.stringify(before.get(old)).includes("You said: say an-old-answer"))

  // Statistics, until a moment that is over: of everything, by day in several places, of one project, and wrong questions.
  const until = Date.now(), year = until - 365 * 86400000, [some] = await all("/api/session")
  const questions = ["none", "summary", "detail"].map((tools) => `to=${until}&tools=${tools}`)
    .concat(["America/Los_Angeles", "Asia/Shanghai", "asia/kolkata", "Pacific/Kiritimati"].map((zone) => `to=${until}&from=${year}&timezone=${zone}`))
    .concat([14, 60, 100].map((days) => `from=${until - days * 86400000}&to=${until - 3 * 86400000}&tools=detail`))
    .concat([`to=${until}&project=${some.projectID}&tools=detail`, `to=${until}&project=none`, `to=${until}&project=`, "to=1000", "from=5&to=5", "tools=all", "timezone=Mars/Base"])
  const statistics = () => Promise.all(questions.map((question) => call("GET", `/api/experimental/session/stats?${question}`).then((answer) => {
    // Nothing says which of two tools comes first that were used equally often.
    answer.data.tools.usage?.sort((a: any, b: any) => b.calls - a.calls || a.name.localeCompare(b.name))
    return answer
  }, (error) => error.message.replace(/^.*?\?/, ""))))
  const counted = await statistics()

  const busy = await create("busy"); await call("POST", `/api/session/${busy}/prompt`, { text: "DO slow" }); await Bun.sleep(700)
  let ours = takeover(); check("refuses while opencode works", (await ours.gone) === 1 && ours.said().includes("working on 1 session"), ours.said())
  await call("POST", `/api/session/${busy}/interrupt`, {}); await Bun.sleep(700)
  db.run("INSERT INTO migration VALUES ('20990101000000_new', 1)")
  ours = takeover(); check("refuses a newer database", (await ours.gone) === 1 && ours.said().includes("newer opencode"), ours.said())
  db.run("DELETE FROM migration WHERE id = '20990101000000_new'")
  check("opencode was left alone", (await call("GET", "/api/info")).pid === server.pid)

  ours = takeover(); const info = await up(ours)
  check("opencode's server has ended", (await within(server, 1)) !== "still there")
  check("goes by opencode's version", info.version === entry().version && info.version === "2.6.7")
  check("the entry is private", (fs.statSync(file).mode & 0o777) === 0o600)
  check("warns", ours.said().includes("Experimental"))
  const wrong = []; for (const [session, was] of before) if (!same(await messages(session), was)) wrong.push(session)
  check(`reads all ${before.size} sessions the same`, !wrong.length, wrong)
  for (const [i, answer] of (await statistics()).entries()) check(`statistics: ${questions[i]}`.replace(/\d{12,}/g, "…"), same(answer, counted[i]), `${JSON.stringify(answer)}\n     instead of ${JSON.stringify(counted[i])}`)
  const first = (await messages(id)).findLast((message) => message.type === "user")
  await call("POST", `/api/session/${id}/revert/stage`, { messageID: first.id }); check("takes back what opencode changed", fs.readFileSync(`${project}/a.txt`, "utf8") === "one\n")
  await call("DELETE", `/api/session/${id}/revert`); check("and puts it back", fs.readFileSync(`${project}/a.txt`, "utf8") === "two\n")
  await say(old, "say more"); check("the model sees the old answer", JSON.stringify(model.asked.findLast((asked) => asked.last.includes("say more"))?.body.messages).includes("You said: say an-old-answer"))
  const copy = (await call("POST", `/api/session/${old}/fork`, {})).data.id; check("a copy has the old answer", JSON.stringify(await messages(copy)).includes("You said: say an-old-answer"))
  const second = service(); check("another server of opencode gives way", (await within(second, 15)) === 0 && entry().pid === ours.pid, second.said())
  const client = start(opencode, "run", "say on-the-command-line"); check("opencode run", (await within(client, 20)) === 0 && client.said().includes("You said: say on-the-command-line"), client.said())
  check("without a server of its own", entry().pid === ours.pid)
  const kept = new Map<string, unknown>(); for (const session of [id, old, copy]) kept.set(session, await messages(session))
  ours.kill("SIGTERM"); check("ends in peace", (await within(ours, 10)) === 0, ours.said()); check("takes its entry away", !entry())

  server = service(); await up(server); for (const [session, was] of kept) check("opencode reads what we wrote", same(await messages(session), was))
  await say(copy, "say opencode-again"); check("and goes on", JSON.stringify(await messages(copy)).includes("You said: say opencode-again"))
  ours = takeover(); await up(ours); fs.writeFileSync(file, JSON.stringify({ ...entry(), id: "x", pid: 1 }))
  check("ends when another server takes over", (await within(ours, 12)) === 0); check("and leaves the entry alone", entry()?.id === "x")
  check("the database is whole", (db.query("PRAGMA integrity_check").get() as any).integrity_check === "ok" && !db.query("PRAGMA foreign_key_check").all().length)
  db.close()
}

try { await test() } catch (error) { failed++; console.error(error) }
for (const child of running) if (child.exitCode === null) child.kill("SIGKILL")
model.stop()
if (failed) console.log(`${failed} failed; files in ${home}`); else fs.rmSync(home, { recursive: true, force: true })
process.exit(failed ? 1 : 0)

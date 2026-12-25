// `oc-slim --as-opencode` and `oc-slim stop` with the installed opencode, in folders of their own.
//   bun conformance/launch.ts [oc-slim] [opencode]
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { Model } from "./lib/model"

const own = path.resolve(process.argv[2] ?? `${import.meta.dir}/../target/debug/oc-slim`)
const opencode = process.argv[3] ?? Bun.which("opencode") ?? `${os.homedir()}/.opencode/bin/opencode`
const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "launch-")))
const port = 45000 + Math.floor(Math.random() * 3000)
const entries = { own: `${home}/state/oc-slim/service.json`, opencode: `${home}/state/opencode/service.json` }
const model = new Model()
const env: Record<string, string> = {
  PATH: `${home}/bin:/usr/bin:/bin`, SHELL: "/bin/sh", HOME: home, TMPDIR: `${home}/tmp`, LANG: "en_US.UTF-8", TERM: "xterm-256color", GIT_CONFIG_GLOBAL: "/dev/null",
  XDG_CONFIG_HOME: `${home}/config`, XDG_DATA_HOME: `${home}/data`, XDG_STATE_HOME: `${home}/state`, XDG_CACHE_HOME: `${home}/cache`,
  OC_SLIM_DISABLE_MODELS_FETCH: "1", OPENCODE_DISABLE_MODELS_FETCH: "1", OPENCODE_DISABLE_AUTOUPDATE: "1",
}
let failed = 0
const check = (what: string, good: unknown, more: unknown = "") => { if (!good) failed++; console.log(good ? "ok  " : "FAIL", what, good ? "" : String(typeof more === "string" ? more : JSON.stringify(more)).slice(0, 900)) }
const read = (file: string) => { try { return JSON.parse(fs.readFileSync(file, "utf8")) } catch { return undefined } }
const alive = (pid: number) => { try { process.kill(pid, 0); return true } catch { return false } }
const servers = new Set<number>()
const note = () => { for (const file of Object.values(entries)) { const pid = read(file)?.pid; if (pid) servers.add(pid) } }
/** The servers of this test. Another one may run at the same time. */
const running = () => Bun.spawnSync(["pgrep", "-f", `^${own} serve --as-opencode$`]).stdout.toString().split("\n").filter(Boolean).map(Number)
  .filter((pid) => Bun.spawnSync(["ps", "-Eww", "-o", "command=", "-p", String(pid)]).stdout.toString().includes(`HOME=${home} `))
async function run(args: string[], options: { cwd?: string; env?: object } = {}) {
  const child = Bun.spawn([own, ...args], { cwd: options.cwd ?? `${home}/one`, env: { ...env, ...options.env }, stdin: "ignore", stdout: "pipe", stderr: "pipe" })
  const late = setTimeout(() => child.kill("SIGKILL"), 15_000), began = Date.now()
  // The server must not keep our pipes open, or this would hang.
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
  clearTimeout(late); note()
  return { code, said: out + err, took: Date.now() - began }
}
async function ask(entry: any, url: string) {
  return (await fetch(entry.url + url, { headers: { authorization: `Basic ${btoa(`opencode:${entry.password}`)}` } })).json() as any
}
const install = (script?: string) => { fs.rmSync(`${home}/bin/opencode`, { force: true }); if (script) fs.writeFileSync(`${home}/bin/opencode`, script, { mode: 0o755 }); else fs.symlinkSync(opencode, `${home}/bin/opencode`) }

async function official() {
  const service = Bun.spawn([opencode, "serve", "--service"], { cwd: `${home}/one`, env, stdin: "ignore", stdout: "ignore", stderr: "ignore" })
  for (let left = 400; left && read(entries.opencode)?.pid !== service.pid; left--) await Bun.sleep(50)
  for (let left = 100; left; left--) { try { await ask(read(entries.opencode), "/api/info"); break } catch { await Bun.sleep(50) } }
  note(); return service
}
/** What the user types afterwards, without oc-slim in it. */
async function type(text: string, folder: string, ...more: string[]) {
  const child = Bun.spawn([`${home}/bin/opencode`, "run", ...more, text], { cwd: `${home}/${folder}`, env, stdin: "ignore", stdout: "pipe", stderr: "ignore", timeout: 15_000 })
  return new Response(child.stdout).text()
}

async function test() {
  for (const folder of ["bin", "tmp", "one", "two", "config/opencode", "data", "state"]) fs.mkdirSync(`${home}/${folder}`, { recursive: true })
  const fake = { name: "Fake", capabilities: { tools: true }, limit: { context: 1000000, output: 8000 } }
  const provider = { name: "Fake", package: "@opencode/ai/providers/openai-compatible", settings: { baseURL: model.url, apiKey: "x" }, models: { fake } }
  fs.writeFileSync(`${home}/config/opencode/opencode.json`, JSON.stringify({ model: "fake/fake", providers: { fake: provider } }))
  fs.writeFileSync(`${home}/config/opencode/service.json`, JSON.stringify({ port, password: "check" }))

  const as = "--as-opencode", oc = [as]
  let result = await run([...oc]); check("says that opencode is missing", result.code === 1 && result.said.includes("not installed") && result.said.includes("--version 2.6.7") && !read(entries.own), result)
  result = await run(["stop"]); check("nothing to stop", result.code === 0 && result.said.includes("not running"), result)
  install()
  fs.mkdirSync(`${home}/data/opencode`); fs.writeFileSync(`${home}/data/opencode/auth.json`, "{}")
  result = await run([...oc]); check("leaves older data to opencode", result.code === 1 && result.said.includes("did not start") && result.said.includes("auth.json is from an older opencode") && !fs.existsSync(`${home}/data/opencode/opencode.db`), result)
  fs.rmSync(`${home}/data/opencode`, { recursive: true })

  const service = await official(); await type("say before", "one")
  for (const args of [[], ["../two"], ["run", "say no"], ["serve"], ["serve", "--port", "0"]]) {
    result = await run(args)
    check(`wants to be told: oc-slim ${args.join(" ")}`, result.code === 1 && result.said.includes("real opencode sessions") && result.said.includes("oc-slim serve --as-opencode") && !read(entries.own) && read(entries.opencode)?.pid === service.pid && alive(service.pid), result)
  }

  install(`#!/bin/sh\necho "opencode v2.7.0"\n`)
  result = await run([...oc]); check("wants the opencode that it knows", result.code === 1 && result.said.includes("2.7.0 is installed") && result.said.includes("opencode upgrade 2.6.7") && !read(entries.own), result)
  install()
  result = await run([...oc, "run", "say in its place"]); const ours = read(entries.opencode)
  check(`takes the place of opencode (${result.took} ms)`, result.code === 0 && result.said.includes("You said: say in its place") && ours?.pid === read(entries.own)?.pid && ours.pid !== service.pid, result)
  check("warns", result.said.includes("Experimental") && result.said.includes("desktop app") && result.said.includes("plugins"), result)
  check("the server stays", alive(ours.pid) && (await ask(ours, "/api/info")).pid === ours.pid)
  check("its files are private", ["service.json", "service.log"].every((file) => (fs.statSync(`${home}/state/oc-slim/${file}`).mode & 0o777) === 0o600))
  result = await run([...oc, "run", "say once more"]); check(`stays in its place, and warns only once (${result.took} ms)`, result.code === 0 && read(entries.opencode)?.pid === ours.pid && !result.said.includes("Experimental"), result)
  // The newest one may still be another, which has just got its title.
  const elsewhere = async () => (await ask(ours, "/api/session?limit=20")).data.find((session: any) => session.location.directory === `${home}/two`)
  check("plain opencode uses it from any folder", (await type("say from elsewhere", "two")).includes("You said: say from elsewhere") && read(entries.opencode)?.pid === ours.pid && await elsewhere())
  const last = (await elsewhere()).id
  check("opencode -s goes on with a session", (await type("say and more", "two", "-s", last)).includes("You said: say and more")
    && (await ask(ours, `/api/session/${last}/message`)).data.filter((message: any) => message.type === "user").length === 2)

  // The real interface: started for another folder, which is changed again with /cd.
  fs.mkdirSync(`${home}/three`, { recursive: true }); let screen = ""
  const face = Bun.spawn([own, "--as-opencode", "../two"], { cwd: `${home}/one`, env, terminal: { cols: 120, rows: 40, data: (_, data) => { screen += new TextDecoder().decode(data) } } } as any) as any
  const newest = async () => (await ask(ours, "/api/session?limit=1")).data[0]
  const press = async (text: string) => { face.terminal.write(text); await Bun.sleep(700); face.terminal.write("\r") }
  const until = async (good: () => Promise<boolean>) => { for (let left = 100; left; left--) { if (await good()) return true; await Bun.sleep(100) } return false }
  await until(async () => screen.length > 3000); await Bun.sleep(1500)
  await press("say from the interface")
  check("the interface opens in the folder it is given", await until(async () => JSON.stringify(await ask(ours, `/api/session/${(await newest()).id}/message`)).includes("You said: say from the interface") && (await newest()).location.directory === `${home}/two`), await newest())
  // The first Enter takes the folder from the list, the second one goes there.
  await press("/cd ../three"); await Bun.sleep(500); face.terminal.write("\r"); check("/cd changes the folder", await until(async () => (await newest()).location.directory === `${home}/three`), await newest())
  // It goes on by itself with the server of opencode.
  result = await run(["stop"]); check(`stops (${result.took} ms)`, result.code === 0 && result.said.includes("itself again") && !read(entries.own) && result.took < 4000, result)
  check("an open interface starts the server of opencode again", await until(async () => { const now = read(entries.opencode)?.pid; note(); return now && now !== ours.pid && alive(now) }), read(entries.opencode))
  face.kill(); await Bun.sleep(300); check("the process has ended", !alive(ours.pid))
  result = await run(["stop"]); check("leaves the server of opencode alone", result.said.includes("not running") && alive(read(entries.opencode).pid), result)
  check("opencode reads what was written here", (await type("say back", "two", "-s", last)).includes("You said: say back"))

  const both = await Promise.all([run([...oc, "run", "say a"]), run([...oc, "run", "say b"], { cwd: `${home}/two` })]); const shared = read(entries.own)
  check("two at once share one server", both.every((one) => one.code === 0) && running().join() === String(shared.pid), [running(), shared.pid, both])
  process.kill(shared.pid, "SIGKILL"); await Bun.sleep(100)
  result = await run([...oc, "run", "say again"]); check("starts again after a crash", result.code === 0 && read(entries.own).pid !== shared.pid && result.said.includes("say again"), result)

  // An interface that stays open, and does not look after the server that it has as a child.
  await run(["stop"]); install(`#!/bin/sh\n[ "$1" = --version ] && echo "opencode v2.6.7" && exit\necho "$@" > ${home}/given; exec sleep 30\n`)
  const open = Bun.spawn([own, "--as-opencode", "-c"], { cwd: `${home}/one`, env, stdin: "ignore", stdout: "ignore", stderr: "ignore" })
  for (let left = 200; left && !fs.existsSync(`${home}/given`); left--) await Bun.sleep(50)
  note(); check("passes on what opencode gets", fs.readFileSync(`${home}/given`, "utf8") === "-c\n", fs.readFileSync(`${home}/given`, "utf8"))
  result = await run(["stop"]); check(`stops below an open interface (${result.took} ms)`, result.code === 0 && result.took < 4000, result); open.kill()
  const alone = Bun.spawn([own, "--as-opencode", "serve"], { cwd: `${home}/one`, env, stdin: "ignore", stdout: "ignore", stderr: "ignore" })
  check("serve stays in the foreground, wherever the flag is", await until(async () => { note(); return read(entries.own)?.pid === alone.pid }) && alone.exitCode === null)
  alone.kill("SIGINT"); check("until Ctrl+C", (await alone.exited) === 0 && !read(entries.own))
}

try { await test() } catch (error) { failed++; console.error(error) }
note(); for (const pid of servers) if (alive(pid)) try { process.kill(pid, "SIGKILL") } catch {}
model.stop()
if (failed) console.log(`${failed} failed; files in ${home}`); else fs.rmSync(home, { recursive: true, force: true })
process.exit(failed ? 1 : 0)

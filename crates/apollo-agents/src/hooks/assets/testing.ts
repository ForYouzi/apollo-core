// What the tests of the hooks share. For tests only.
import { mock } from "bun:test";
import { spawnSync } from "node:child_process";
import {
  chmodSync, existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, relative } from "node:path";

const windows = process.platform === "win32";

const AGENTS: Record<string, { agent: string; folder?: string }> = {
  claude: { agent: "claude", folder: "CLAUDE_CONFIG_DIR" },
  codex: { agent: "codex", folder: "CODEX_HOME" },
  antigravity_cli: { agent: "agy" },
};

/** The files as they are installed: the crate fills them in the same way. */
function assemble(): string {
  const dir = mkdtempSync(join(tmpdir(), "apollo-hooks-"));
  process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
  const apc = readFileSync(join(import.meta.dir, "apc.js"), "utf8");
  for (const name of readdirSync(import.meta.dir, { recursive: true }) as string[]) {
    if (!/\.(js|ts|py|yaml)$/.test(name) || /\.test\.ts$|^testing\.ts$|^plugin-driver\.ts$|^apc\.js$/.test(name)) continue;
    mkdirSync(join(dir, dirname(name)), { recursive: true });
    const text = readFileSync(join(import.meta.dir, name), "utf8");
    writeFileSync(join(dir, name), text.replace("//= apc.js\n", () => apc).replaceAll("@VERSION@", "1"));
  }
  return dir;
}

let assembled: string | undefined;

/** The installed file of an asset, `pi/apollo-agent-state.ts` for example. */
export function installed(name: string): string {
  assembled ??= assemble();
  return join(assembled, relative(".", name));
}

/** The hook of an agent that runs scripts. */
export function script(target: string, extension: "sh" | "ps1"): string {
  const path = installed(`${target}.${extension}`);
  // Another test can be running it, and Windows writes over no file that is read.
  if (existsSync(path)) return path;
  const { agent, folder } = AGENTS[target] ?? { agent: target };
  const text = readFileSync(join(import.meta.dir, `hook.${extension}`), "utf8");
  writeFileSync(path, text.replaceAll("@AGENT@", agent).replaceAll("@FOLDER@", folder ?? "").replaceAll("@ID@", target)
    .replaceAll("@VERSION@", "1"));
  return path;
}

/** What core got to know. */
export type Told = {
  state?: string;
  message?: string;
  conversation?: string;
  folder?: string;
  /** It has no message yet. */
  new?: boolean;
  /** The command that starts it again. Null: none, also not the one of the agent before. */
  resume?: string[] | null;
  /** Of the command, when it is another text than the conversation. */
  key?: string;
  /** The agent that told it. */
  agent: string;
  pid?: string;
};

type Request = { id: number; method: string; params: Record<string, any> };

/** Reads one call of apc. Undefined when it only asked. */
export function told(args: string[], input: string): Told | undefined {
  if (args[0] === "report") {
    const [, state, app, agent, source, from, message, ...rest] = args;
    if (app !== "--app" || source !== "--source" || from !== `apollo.${agent}` || rest.length) throw new Error(`unexpected call: ${args.join(" ")}`);
    return { agent: agent!, state, ...(message ? { message: message.replace(/^--message=/, "") } : {}) };
  }
  if (args.join(" ") !== "connect") throw new Error(`unexpected call: ${args.join(" ")}`);
  const requests: Request[] = input.split("\n").filter(Boolean).map((line) => JSON.parse(line));
  const label = requests.find(({ method }) => method === "terminal.label");
  if (!label) return undefined;
  const labels = label.params.labels;
  // Empty says the default folder, and has to be said.
  if (typeof labels["apollo.conversation-folder"] !== "string") throw new Error("the folder is missing");
  const [agent, ...id] = labels["apollo.conversation"].split("/");
  const resume = requests.find(({ method }) => method === "terminal.resume");
  const key = resume?.params.key;
  // Core then leaves the command of another process there alone.
  if (resume?.params.argv === null && String(resume.params.pid) !== labels["apollo.conversation-pid"]) throw new Error("forgets without its process");
  return {
    agent, conversation: id.join("/"), pid: labels["apollo.conversation-pid"],
    ...(labels["apollo.conversation-folder"] ? { folder: labels["apollo.conversation-folder"] } : {}),
    // It names the process, so that one of an earlier agent never counts.
    ...(labels["apollo.conversation-new"] ? { new: labels["apollo.conversation-new"] === labels["apollo.conversation-pid"] } : {}),
    ...(resume ? { resume: resume.params.argv } : {}),
    ...(resume?.params.argv && key !== labels["apollo.conversation"] ? { key } : {}),
  };
}

/** Stands in for apc without starting a program. Load the plugin after this. */
export function mockApc() {
  const all: Told[] = [];
  const held: Array<(failed?: boolean) => void> = [];
  const control = { all, held, hold: false, fail: false, started: 0, onTold: (_told: Told) => {} };
  let conversation: string | undefined;
  mock.module("node:child_process", () => ({
    spawn(_program: string, args: string[]) {
      control.started += 1;
      const on: Record<string, (value: unknown) => void> = {};
      let print = (_text: string) => {};
      const exit = (input: string, failed: boolean) => {
        const what = told(args, input);
        if (!what) {
          print(`${JSON.stringify({ id: 1, result: { processes: [{ pid: process.pid, parent: 1, started_ms: 1, argv: ["node"] }] } })}\n`);
          print(`${JSON.stringify({ id: 2, result: { labels: {} } })}\n`);
        }
        on.close?.(failed ? 1 : 0);
      };
      return {
        on: (name: string, handler: (value: unknown) => void) => (on[name] = handler),
        stdout: { setEncoding() {}, on: (_: string, handler: typeof print) => (print = handler) },
        stdin: {
          on() {},
          end(input: string) {
            const what = told(args, input);
            const failed = control.fail;
            if (what && !failed) {
              if (what.conversation) conversation = what.conversation;
              // A state is about the conversation that was told last.
              const known = what.state && conversation ? { conversation, ...what } : what;
              all.push(known);
              control.onTold(known);
            }
            if (control.hold && what) held.push((late = false) => exit(input, late));
            else queueMicrotask(() => exit(input, failed));
          },
        },
        kill() {},
        unref() {},
      };
    },
  }));
  return Object.assign(control, {
    reset() {
      all.length = held.length = control.started = 0;
      control.hold = control.fail = false;
      control.onTold = () => {};
      conversation = undefined;
      process.env.APC_TERMINAL_ID = "t7";
    },
  });
}

const SCRIPT = `#!/bin/sh
dir=$FAKE_CORE
input=
[ "$1" != connect ] || input=$(cat)
{ printf '%s\\037' "$@"; printf '\\035%s\\036' "$input"; } >> "$dir/calls"
if [ -e "$dir/hang" ]; then printf '%s ' "$$" >> "$dir/pids"; exec sleep 30; fi
if [ -e "$dir/fail-twice" ]; then mv "$dir/fail-twice" "$dir/fail-once"; exit 1; fi
if [ -e "$dir/fail-once" ]; then rm "$dir/fail-once"; exit 1; fi
[ ! -e "$dir/fail" ] || exit 1
[ "$1" = connect ] || exit 0
printf '{"id":1,"jsonrpc":"2.0","result":{"complete":true,"processes":['
# What is above this call, and above the test: a hook goes on when its script has ended.
ps -A -o pid= -o ppid= -o comm= | awk -v starts="$$ $FAKE_AGENT" '
  { parent[$1] = $2; name[$1] = $3 }
  END {
    count = split(starts, start, " ")
    for (i = 1; i <= count; i++) for (pid = start[i]; pid > 1 && !told[pid]; pid = parent[pid]) {
      printf "%s{\\"argv\\":[\\"%s\\",\\"{pid\\"],\\"name\\":\\"x\\",\\"parent\\":%d,\\"pid\\":%d,\\"started_ms\\":179861095%d}", comma, name[pid], parent[pid], pid, pid
      told[pid] = 1
      comma = ","
    }
  }'
chain=$(ps -A -o pid= -o ppid= -o comm= | awk -v pid=$$ -v test="$FAKE_AGENT" '
  { parent[$1] = $2; name[$1] = $3 }
  END { self = pid; while (pid > 1 && (pid == self || name[pid] ~ /(^|\\/)-?(ba|da|z)?sh$/)) pid = parent[pid]; if (pid <= 1) pid = test; print pid, parent[pid] }')
labels=$(sed "s/@PID@/\${chain% *}/g; s/@STARTED@/179861095\${chain% *}/g; s/@ABOVE@/\${chain#* }/g" "$dir/labels" 2>/dev/null || printf '{}')
names=$(cat "$dir/names" 2>/dev/null || printf 'null')
printf ']}}\\n{"id":2,"jsonrpc":"2.0","result":{"foreground":{"argv":["x"],"pid":1},"labels":%s,"names":%s,"turn":1}}\\n' "$labels" "$names"
`;

// Windows starts only real programs, so the same steps are compiled there.
const PROGRAM = `
import { appendFileSync, existsSync, readFileSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
const dir = process.env.FAKE_CORE;
if (dirname(process.execPath).endsWith("foreign")) {
  appendFileSync(join(dir, "foreign-started"), "yes");
  process.exit(0);
}
const args = process.argv.slice(2);
const input = args[0] === "connect" ? await Bun.stdin.text() : "";
appendFileSync(join(dir, "calls"), args.map((arg) => arg + "\\x1f").join("") + "\\x1d" + input + "\\x1e");
if (existsSync(join(dir, "hang"))) {
  appendFileSync(join(dir, "pids"), process.pid + " ");
  await Bun.sleep(30_000);
}
if (existsSync(join(dir, "fail-twice"))) {
  renameSync(join(dir, "fail-twice"), join(dir, "fail-once"));
  process.exit(1);
}
if (existsSync(join(dir, "fail-once"))) {
  rmSync(join(dir, "fail-once"));
  process.exit(1);
}
if (existsSync(join(dir, "fail"))) process.exit(1);
if (args[0] === "connect") {
  // The test, and between it and this call the script or the plugin that runs here.
  const test = { pid: Number(process.env.FAKE_AGENT ?? 0), parent: 4, started_ms: 11, argv: ["agent.exe"] };
  const caller = { pid: process.ppid, parent: test.pid, started_ms: 12, argv: [process.env.FAKE_CALLER ?? "agent.exe"] };
  const processes = [...(caller.pid === test.pid ? [] : [caller]), test, { pid: 4, parent: 0, started_ms: 10, argv: ["explorer.exe"] }];
  const agent = processes.find(({ argv }) => !/powershell/.test(argv[0]));
  const text = existsSync(join(dir, "labels")) ? readFileSync(join(dir, "labels"), "utf8") : "{}";
  const labels = JSON.parse(text.replaceAll("@PID@", agent.pid).replaceAll("@STARTED@", agent.started_ms).replaceAll("@ABOVE@", agent.parent));
  const names = existsSync(join(dir, "names")) ? JSON.parse(readFileSync(join(dir, "names"), "utf8")) : null;
  console.log(JSON.stringify({ id: 1, result: { processes } }) + "\\n" + JSON.stringify({ id: 2, result: { labels, names } }));
}
`;

let compiled: string | undefined;

function compileProgram(): string {
  if (!compiled) {
    const dir = mkdtempSync(join(tmpdir(), "apollo-fake-program-"));
    writeFileSync(join(dir, "apc.ts"), PROGRAM);
    compiled = join(dir, "apc.exe");
    const built = spawnSync(process.execPath, ["build", "--compile", join(dir, "apc.ts"), "--outfile", compiled]);
    if (built.status !== 0) throw new Error(String(built.stderr));
    process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
  }
  return compiled;
}

/** A program that stands in for core and writes down each call. */
export function fakeApc() {
  const dir = mkdtempSync(join(tmpdir(), "apollo-fake-"));
  const home = join(dir, "home");
  // Where the installer of core puts it.
  const local = windows ? join(dir, "Programs", "apollo-core") : join(home, ".local", "bin");
  mkdirSync(local, { recursive: true });
  const end = windows ? ".exe" : "";
  const path = join(dir, `apollo-core${end}`);
  // Another program with the short name of core. It has to stay alone.
  const foreign = join(dir, "foreign");
  // Core with nothing but its short name.
  const short = join(dir, "short");
  // The current folder: a project can bring programs of both names, and nobody may start them.
  const project = join(dir, "project", "foreign");
  for (const folder of [foreign, short, project]) mkdirSync(folder, { recursive: true });
  if (windows) {
    for (const place of [path, join(local, "apollo-core.exe"), join(foreign, "apc.exe"), join(short, "apc.exe"),
      join(project, "apollo-core.exe"), join(project, "apc.exe")]) {
      linkSync(compileProgram(), place);
    }
  } else {
    // Written under another name first: a file open for writing cannot be run.
    writeFileSync(`${path}.new`, SCRIPT);
    chmodSync(`${path}.new`, 0o755);
    renameSync(`${path}.new`, path);
    for (const place of [join(local, "apollo-core"), join(short, "apc")]) {
      writeFileSync(place, `#!/bin/sh\nexec '${path}' "$@"\n`, { mode: 0o755 });
    }
    for (const place of [join(foreign, "apc"), join(project, "apollo-core"), join(project, "apc")]) {
      writeFileSync(place, '#!/bin/sh\necho yes >> "$FAKE_CORE/foreign-started"\n', { mode: 0o755 });
    }
  }
  const read = (name: string) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8") : "");
  const all = { FAKE_CORE: dir, FAKE_AGENT: String(process.pid), FAKE_PROJECT: project, APC_TERMINAL_ID: "t7" };
  const pathOf = (...folders: string[]) => [...folders, withoutCore()].join(delimiter);
  return {
    dir,
    calls: join(dir, "calls"),
    /** Found in the PATH, and without that where it was installed, and last by its short name. */
    env: { ...all, PATH: pathOf(foreign, dir), HOME: join(dir, "empty"), LOCALAPPDATA: "" },
    installedEnv: { ...all, PATH: pathOf(foreign), HOME: home, LOCALAPPDATA: dir },
    shortEnv: { ...all, PATH: pathOf(short), HOME: join(dir, "empty"), LOCALAPPDATA: "" },
    missingEnv: { ...all, PATH: pathOf(), HOME: "/nowhere", LOCALAPPDATA: "" },
    /** Every call from now on: "hang", "fail", or only the first ones: "fail-once", "fail-twice". */
    set(mode: "hang" | "fail" | "fail-once" | "fail-twice") {
      writeFileSync(join(dir, mode), "");
    },
    labels(labels: Record<string, string>) {
      writeFileSync(join(dir, "labels"), JSON.stringify(labels));
    },
    /** What core calls this agent, and whether a person gave it that name. */
    names(agent: string, given: boolean) {
      writeFileSync(join(dir, "names"), JSON.stringify({ agent, cwd: "/a}", folder: "a", given, short: "x" }));
    },
    started(): number {
      return read("calls").split("\x1e").length - 1;
    },
    told(): Told[] {
      if (read("foreign-started")) throw new Error("another program with the name apc was started");
      return read("calls").split("\x1e").slice(0, -1).flatMap((call) => {
        const [args, input] = call.split("\x1d");
        const what = told(args!.split("\x1f").slice(0, -1), input!);
        return what ? [what] : [];
      });
    },
    remove() {
      for (const pid of read("pids").split(" ").filter(Boolean)) {
        try {
          process.kill(Number(pid), "SIGKILL");
        } catch {}
      }
      try {
        rmSync(dir, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
      } catch (error) {
        // Windows can hold a program that has just ended for some seconds, and that says nothing about a hook.
        if (!windows) throw error;
      }
    },
  };
}

function withoutCore(): string {
  const names = ["apc", "apollo-core"].map((name) => (windows ? `${name}.exe` : name));
  const hasCore = (folder: string) => names.some((name) => existsSync(join(folder, name)));
  return (process.env.PATH ?? "").split(delimiter).filter((folder) => !hasCore(folder)).join(delimiter);
}

export async function waitFor(ready: () => boolean, timeoutMs = 5_000): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (!ready() && Date.now() < deadline) await Bun.sleep(5);
  return ready();
}

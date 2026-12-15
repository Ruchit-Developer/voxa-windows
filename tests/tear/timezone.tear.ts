import { assert, choice, host, test } from "@anomaly/tear/mbt";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { existsSync } from "node:fs";

type Meeting = { op: "schedule"; zone: string };
function open() {
  const exe = `${import.meta.dir}/../../target/tear-tagger/MacOS/voxa`;
  if (!existsSync(exe) || !existsSync(`${import.meta.dir}/../../target/tear-tagger/Resources/cleanup-v3`))
    throw new Error("Build the debug Voxa app with cleanup-v3, then run tests/tear/build.sh");
  const child = spawn(exe, ["--test-tagger"], { stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  return { child, lines };
}

const tagger = host<ReturnType<typeof open>, Meeting, string>({
  open,
  async act({ child, lines }, { zone }) {
    child.stdin.write(`meet at ten thirty ${zone}\n`);
    const line = await lines.next();
    if (line.done) throw new Error("Tagger exited before returning a result");
    return line.value;
  },
  close({ child }) { child.stdin.end(); },
});

export default test<Meeting, undefined, { tagger: typeof tagger }>({
  id: "meeting-zone", maxSteps: 6, hosts: { tagger },
  choices: () => ["utc", "est", "pst"].map(zone => choice<Meeting>({ op: "schedule", zone })),
  act(w, a) { w.hosts.tagger.send(a); },
  reply(w, { action }, output) {
    assert(typeof output === "string" && output.toLowerCase().includes(action.zone),
      "keep-time-zone", `Missing ${action.zone} in ${JSON.stringify(output)}`);
  },
});

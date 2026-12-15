import { assert, choice, host, test } from "@anomaly/tear/mbt";
import { execFileSync } from "node:child_process";

type Action = { op: "meeting"; silence: number };
const cli = host<string, Action, number>({
  open: () => `${import.meta.dir}/../../target/tear-audio`,
  act(dir, { silence }) {
    const stdout = execFileSync(`${dir}/Voxa.app/Contents/MacOS/voxa`,
      ["meeting", `${dir}/start-${silence}.wav`], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
    const report = JSON.parse(stdout);
    if (!report.turns[0]?.text) throw new Error("No fixture speech recognized");
    return report.turns[0].start_ms;
  },
});

export default test<Action, undefined, { cli: typeof cli }>({
  id: "meeting-start", maxSteps: 2, hosts: { cli },
  choices: () => [6, 0].map(silence => choice<Action>({ op: "meeting", silence })),
  act(w, a) { w.hosts.cli.send(a); },
  reply(w, { action }, start) {
    assert(typeof start === "number" && Math.abs(start - action.silence * 1000) <= 1000,
      "speaker-onset", `First speech after ${action.silence}s, reported at ${start}ms`);
  },
});

import { assert, choice, host, test } from "@anomaly/tear/mbt";
import { spawnSync } from "node:child_process";

type Action = { op: "summarize"; args: string[] };
const cli = host<string, Action, { status: number | null; output: string }>({
  open: () => `${import.meta.dir}/../../target/debug/voxa`,
  act(exe, { op, args }) {
    const result = spawnSync(exe, [op, ...args], { encoding: "utf8" });
    if (result.error) throw result.error;
    return { status: result.status, output: result.stdout.trim() };
  },
});

export default test<Action, undefined, { cli: typeof cli }>({
  id: "cli-text", hosts: { cli }, maxSteps: 5,
  choices: () => [["We agreed to wait."], ["We agreed", "to wait."]].map(args =>
    choice<Action>({ op: "summarize", args })),
  act(w, a) { w.hosts.cli.send(a); },
  reply(w, sent, result) {
    const { status, output } = result as { status: number | null; output: string };
    assert(status === 0 && output.includes("We agreed to wait."), "no-silent-truncation", output);
  },
});

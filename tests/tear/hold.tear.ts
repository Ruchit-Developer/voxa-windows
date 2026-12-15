import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearHold: { args: ["i32", "i32", "bool"], returns: "i32" },
});
type Action = { op: "release" | "chord"; ms: number; start: number };
const fn = host<typeof symbols, Action, number>({
  open: () => symbols,
  act: (app, a) => app.tearHold(a.start, a.ms, a.op === "chord"),
});

export default test<Action, undefined, { fn: typeof fn }>({
  id: "fn-hold", maxSteps: 8, hosts: { fn },
  choices: w => [100, 120, 125].flatMap(ms => (["release", "chord"] as const)
    .map(op => choice<Action>({ op, ms, start: 10000 + 1000 * w.step }))),
  act(w, a) { w.hosts.fn.send(a); },
  reply(w, { action: a }, event) {
    expect(event, "hold-at-120ms").toEqual(a.ms < 120 ? 0 : a.op === "release" ? 2 : 18);
  },
});

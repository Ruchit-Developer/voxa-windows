import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-advanced.dylib`, {
  tearEditText: { args: ["cstring", "cstring"], returns: "cstring" },
});
type Action = { op: string; source: string; expected: string };
const native = host<typeof symbols, Action, string>({
  open: () => symbols,
  act: (app, a) => app.tearEditText(Buffer.from(a.op + "\0"), Buffer.from(a.source + "\0")).toString(),
});

export function edits(id: string, cases: [string, string, string][]) {
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 5, hosts: { native },
    choices: () => cases.map(([op, source, expected]) => choice<Action>({ op, source, expected })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, text) { expect(text, id).toEqual(action.expected); },
  });
}

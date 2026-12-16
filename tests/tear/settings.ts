import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";
const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-settings.dylib`, {
  tearSettings: { args: ["cstring", "cstring"], returns: "cstring" },
});
type Action = { op: "language" | "mode" | "template" | "learn"; saved: object; expected: string };
const native = host<typeof symbols, Action, string>({
  open: () => symbols,
  act: (app, a) => app.tearSettings(Buffer.from(a.op + "\0"), Buffer.from(JSON.stringify(a.saved) + "\0")).toString(),
});

export function settings(id: string, op: Action["op"], cases: [object, string][]) {
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 6, hosts: { native },
    choices: () => cases.map(([saved, expected]) => choice<Action>({ op, saved, expected })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, result) { expect(result, id).toEqual(action.expected); },
  });
}

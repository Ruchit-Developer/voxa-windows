import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";
const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-lifecycle.dylib`, {
  lifecycleSwitch: { args: ["i32"], returns: "bool" },
  lifecycleOpens: { args: ["i32"], returns: "i32" },
  lifecycleCapture: { args: ["bool"], returns: "i32" },
  lifecycleControls: { args: ["i32", "bool"], returns: "i32" },
});

type Action = { op: string; expected: number };
export function lifecycle(id: string, cases: Record<string, [number, (app: typeof symbols) => number]>) {
  const native = host<typeof symbols, Action, number>({
    open: () => symbols,
    act: (app, a) => cases[a.op][1](app),
  });
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 5, hosts: { native },
    choices: () => Object.entries(cases).map(([op,[expected]]) => choice<Action>({op,expected})),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, result) { expect(result, id).toEqual(action.expected); },
  });
}

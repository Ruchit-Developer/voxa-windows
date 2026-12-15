import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearValidKeys: { args: ["cstring"], returns: "bool" },
  tearKeyEvents: { args: ["i32", "i32", "i32", "i32"], returns: "i32" },
});

type Check = { op: "validate"; keys: unknown[]; valid: boolean };
export function bindings(id: string, cases: [unknown[], boolean][]) {
  const native = host<typeof symbols, Check, boolean>({
    open: () => symbols,
    act: (app, a) => app.tearValidKeys(Buffer.from(JSON.stringify(a.keys) + "\0")),
  });
  return test<Check, undefined, { native: typeof native }>({
    id, maxSteps: 10, hosts: { native },
    choices: () => cases.map(([keys, valid]) => choice<Check>({ op: "validate", keys, valid })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, valid) { expect(valid, id).toEqual(action.valid); },
  });
}

type Press = { op: "press"; key: number; style: number; repeats: number; gap: number; count: number };
export function presses(id: string, cases: Omit<Press, "op">[]) {
  const native = host<typeof symbols, Press, number>({
    open: () => symbols,
    act: (app, a) => app.tearKeyEvents(a.key, a.style, a.repeats, a.gap),
  });
  return test<Press, undefined, { native: typeof native }>({
    id, maxSteps: 6, hosts: { native },
    choices: () => cases.map(c => choice<Press>({ op: "press", ...c })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, count) { expect(count, id).toEqual(action.count); },
  });
}

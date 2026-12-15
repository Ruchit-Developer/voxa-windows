import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearClipboard: { args: ["cstring"], returns: "cstring" },
});
type Action = { op: string };
const native = host<typeof symbols, Action, string>({
  open: () => symbols,
  act: (app, { op }) => app.tearClipboard(Buffer.from(op + "\0")).toString(),
});

// Each independent attempt returns delivery status, event count and final contents.
export function clipboard(id: string, cases: Record<string, string>) {
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 5, hosts: { native },
    choices: () => Object.keys(cases).map(op => choice<Action>({ op })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, result) { expect(result, id).toEqual(cases[action.op]); },
  });
}

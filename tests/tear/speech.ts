import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearSpeech: { args: ["cstring"], returns: "cstring" },
});
type Action = { op: "dictate"; input: string; expected: string };
const native = host<typeof symbols, Action, string>({
  open: () => symbols,
  act: (app, a) => app.tearSpeech(Buffer.from(a.input + "\0")).toString(),
});

export function speech(id: string, cases: [string, string][]) {
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 6, hosts: { native },
    choices: () => cases.map(([input, expected]) => choice<Action>({ op: "dictate", input, expected })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, text) { expect(text, id).toEqual(action.expected); },
  });
}

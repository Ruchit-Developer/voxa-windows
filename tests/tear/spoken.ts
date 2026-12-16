import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-spoken.dylib`, {
  tear_spoken: { args: ["cstring", "ptr", "usize"], returns: "usize" },
});
type Action = { op: "format"; input: string; expected: string };
const native = host<typeof symbols, Action, string>({
  open: () => symbols,
  act(app, { input }) {
    const out = Buffer.alloc(1024);
    const length = Number(app.tear_spoken(Buffer.from(input + "\0"), out, out.length));
    if (length > out.length) throw new Error("Spoken fixture too large");
    return out.toString("utf8", 0, length);
  },
});

export function spoken(id: string, cases: [string, string][]) {
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 5, hosts: { native },
    choices: () => cases.map(([input, expected]) => choice<Action>({ op: "format", input, expected })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, { action }, text) { expect(text, id).toEqual(action.expected); },
  });
}

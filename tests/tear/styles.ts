import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearStyle: { args: ["cstring", "cstring"], returns: "cstring" },
});
type Mode = "Casual" | "Professional" | "Notes" | "Prompt";
type Action = { op: Mode; input: string; expected: string };
const style = host<typeof symbols, Action, string>({
  open: () => symbols,
  act(app, { op, input }) {
    return app.tearStyle(Buffer.from(op + "\0"), Buffer.from(input + "\0")).toString();
  },
});

export function styles(id: string, cases: [Mode, string, string][]) {
  return test<Action, undefined, { style: typeof style }>({
    id, maxSteps: 6, hosts: { style },
    choices: () => cases.map(([op, input, expected]) => choice<Action>({ op, input, expected })),
    act(w, a) { w.hosts.style.send(a); },
    reply(w, { action }, output) { expect(output, id).toEqual(action.expected); },
  });
}

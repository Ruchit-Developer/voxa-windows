import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearInsert: { args: ["cstring", "cstring", "cstring", "bool"], returns: "cstring" },
});
type Case = [left: string, spoken: string, right: string, expected: string];
type Action = { op: "insert"; index: number };
const c = (s: string) => Buffer.from(s + "\0");

export function caret(id: string, nearby: boolean, cases: Case[]) {
  const editor = host<typeof symbols, Action, string>({
    open: () => symbols,
    act(app, { index }) {
      const [left, spoken, right] = cases[index];
      return app.tearInsert(c(left), c(spoken), c(right), nearby).toString();
    },
  });
  return test<Action, undefined, { editor: typeof editor }>({
    id, maxSteps: 5, hosts: { editor },
    choices: () => cases.map((_, index) => choice<Action>({ op: "insert", index })),
    act(w, a) { w.hosts.editor.send(a); },
    reply(w, { action }, payload) {
      expect(payload, id).toEqual(cases[action.index][3]);
    },
  });
}

import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";
const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-vocab.dylib`, {
  tearVocabulary: { args: ["cstring", "i32", "cstring"], returns: "cstring" },
});
type Action = { op: "extract"; index: number };
type Field = { text: string; expected: string; caret?: number; policy?: string };
export function vocab(id: string, cases: Field[]) {
  const editor = host<typeof symbols, Action, string>({
    open: () => symbols,
    act(app, { index }) {
      const { text, caret = text.length, policy = "on" } = cases[index];
      return app.tearVocabulary(Buffer.from(text + "\0"), caret, Buffer.from(policy + "\0")).toString();
    },
  });
  return test<Action, undefined, { editor: typeof editor }>({
    id, maxSteps: 5, hosts: { editor },
    choices: () => cases.map((_, index) => choice<Action>({ op: "extract", index })),
    act(w, a) { w.hosts.editor.send(a); },
    reply(w, { action }, result) { expect(result, id).toEqual(cases[action.index].expected); },
  });
}

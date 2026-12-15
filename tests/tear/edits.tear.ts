import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearEditText: { args: ["cstring", "cstring"], returns: "cstring" },
});
type Edit = { op: "camel case" | "snake case" | "kebab case" };
const editor = host<{ text: string }, Edit, string, string>({
  open: () => ({ text: "first name" }),
  act(app, { op }: Edit) {
    app.text = symbols.tearEditText(Buffer.from(op + "\0"), Buffer.from(app.text + "\0")).toString();
    return app.text;
  },
  observe: app => app.text,
});

export default test<Edit, undefined, { editor: typeof editor }>({
  id: "selection-case", maxSteps: 10, hosts: { editor },
  choices: () => [choice<Edit>({ op: "camel case" }), choice<Edit>({ op: "snake case" }),
                  choice<Edit>({ op: "kebab case" })],
  act(w, a) { w.hosts.editor.send(a); },
  reply(w, sent, text) {
    if (sent.action.op === "camel case")
      expect(text, "camel-preserves-words").toEqual("firstName");
  },
});

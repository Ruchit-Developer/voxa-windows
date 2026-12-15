import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearClean: { args: ["cstring"], returns: "cstring" },
});
type Action = { op: "punctuate"; amount: string };
const clean = host<typeof symbols, Action, string>({
  open: () => symbols,
  act(app, { amount }) {
    return app.tearClean(Buffer.from(`Add ${amount} liters\0`)).toString();
  },
});

export default test<Action, undefined, { clean: typeof clean }>({
  id: "clean-quantities", hosts: { clean }, maxSteps: 8,
  choices: () => ["0.5", ".5", "5"].map(amount => choice<Action>({ op: "punctuate", amount })),
  act(w, a) { w.hosts.clean.send(a); },
  reply(w, { action }, text) {
    expect(text, "keep-quantity").toEqual(`Add ${action.amount} liters.`);
  },
});

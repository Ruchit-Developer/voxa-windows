import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  resetReplay: { args: [], returns: "void" },
  deliverSnippet: { args: ["bool"], returns: "cstring" },
});
type Action = { op: "dictate" | "replay" };
const delivery = host<typeof symbols, Action, string>({
  open() { symbols.resetReplay(); return symbols; },
  act(app, a) { return app.deliverSnippet(a.op === "replay").toString(); },
});

export default test<Action, undefined, { delivery: typeof delivery }>({
  id: "snippet-replay", maxSteps: 6, hosts: { delivery },
  choices: w => w.step === 1 ? [choice<Action>({ op: "dictate" })] :
    [choice<Action>({ op: "dictate" }), choice<Action>({ op: "replay" })],
  act(w, a) { w.hosts.delivery.send(a); },
  reply(w, sent, text) { expect(text, "literal-snippet-payload").toEqual("The file."); },
});

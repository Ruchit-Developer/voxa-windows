import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearReplace: { args: ["cstring", "cstring"], returns: "cstring" },
});
type Action = { op: "replace"; term: string };
const commands = host<typeof symbols, Action, string>({
  open: () => symbols,
  act(app, { term }) {
    const command = Buffer.from(`Voxa, replace ${term} with Rust.\0`);
    const selection = Buffer.from(`Use ${term} and NET\0`);
    return app.tearReplace(command, selection).toString();
  },
});

export default test<Action, undefined, { commands: typeof commands }>({
  id: "voice-replace", hosts: { commands }, maxSteps: 6,
  choices: () => ["Java", "C++", ".NET"].map(term => choice<Action>({ op: "replace", term })),
  act(w, a) { w.hosts.commands.send(a); },
  reply(w, sent, text) { expect(text, "only-requested-substring").toEqual("Use Rust and NET"); },
});

import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearMergedRule: { args: ["cstring"], returns: "cstring" },
});
type Action = { op: "learned"; trigger: string };
const settings = host<typeof symbols, Action, string>({
  open: () => symbols,
  act(app, { trigger }) {
    return app.tearMergedRule(Buffer.from(trigger + " => learned\0")).toString();
  },
});

export default test<Action, undefined, { settings: typeof settings }>({
  id: "spelling-priority", maxSteps: 8, hosts: { settings },
  choices: () => ["straße", "Straße", "STRASSE"].map(trigger => choice<Action>({ op: "learned", trigger })),
  act(w, a) { w.hosts.settings.send(a); },
  reply(w, sent, value) { expect(value, "manual-wins").toEqual("manual"); },
});

import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols: native } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  resetRules: { args: [], returns: "void" },
  saveRules: { args: ["bool", "cstring"], returns: "bool" },
  applyRules: { args: ["cstring"], returns: "cstring" },
});
const cstr = (s: string) => Buffer.from(s + "\0");
type Save = { op: "dictionary" | "snippets"; source: string };

export function rulesTest(id: string, op: Save["op"], sources: string[], probes: string[]) {
  const rules = host<typeof native, Save, boolean, string[]>({
    open() { native.resetRules(); return native; },
    act(app, action: Save) {
      return app.saveRules(action.op === "dictionary", cstr(action.source));
    },
    observe(app) {
      return probes.map(text => app.applyRules(cstr(text)).toString());
    },
  });
  return test<Save, undefined, { rules: typeof rules }>({
    id, maxSteps: 10, hosts: { rules },
    choices: () => sources.map(source => choice<Save>({ op, source })),
    act(w, a) { w.hosts.rules.send(a); },
    reply(w, sent, accepted) { expect(accepted, "valid-rule").toEqual(true); },
    check(w) {
      if (w.step > 0) {
        const [canonical, ...variants] = w.snapshots.rules;
        expect(sources.some(s => s.endsWith(" => " + canonical)), "canonical-expands").toEqual(true);
        for (const value of variants) expect(value, id).toEqual(canonical);
      }
    },
  });
}

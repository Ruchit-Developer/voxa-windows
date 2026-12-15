import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-validators.dylib`, {
  acceptsCandidate: { args: ["bool", "cstring", "cstring"], returns: "bool" },
});
type Candidate = { op: "accept" | "reject"; input: string; output: string };

export function validator(id: string, mode: "rewrite" | "polish", examples: Candidate[]) {
  const guard = host<typeof symbols, Candidate, boolean>({
    open: () => symbols,
    act(app, { input, output }) {
      return app.acceptsCandidate(mode === "rewrite", Buffer.from(input + "\0"), Buffer.from(output + "\0"));
    },
  });
  return test<Candidate, undefined, { guard: typeof guard }>({
    id, maxSteps: 8, hosts: { guard },
    choices: () => examples.map(a => choice(a)),
    act(w, a) { w.hosts.guard.send(a); },
    reply(w, { action }, accepted) { expect(accepted, id).toEqual(action.op === "accept"); },
  });
}

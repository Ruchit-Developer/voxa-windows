import { choice, expect, test } from "@anomaly/tear/mbt";
import { learning, type Correction } from "./learning";

export default test<Correction, undefined, { learning: typeof learning }>({
  id: "spelling-addresses", maxSteps: 8, hosts: { learning },
  choices: () => ["Sarah", "Sarah.jones", "Sarah+news"].map(local =>
    choice<Correction>({ op: "correct", text: `Email ${local}@example.org today.` })),
  act(w, a) { w.hosts.learning.send(a); },
  reply(w, sent, eligible) { expect(eligible, "skip-address-corrections").toEqual(false); },
});

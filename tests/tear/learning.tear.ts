import { choice, expect, test } from "@anomaly/tear/mbt";
import { learning, type Correction } from "./learning";

export default test<Correction, undefined, { learning: typeof learning }>({
  id: "spelling-position", maxSteps: 8, hosts: { learning },
  choices: () => ["Ask Sarah today.", "Ask Sarah.", "Sarah called.", "Ask Sarah"].map(text =>
    choice<Correction>({ op: "correct", text })),
  act(w, a) { w.hosts.learning.send(a); },
  reply(w, sent, eligible) { expect(eligible, "one-word-correction").toEqual(true); },
});

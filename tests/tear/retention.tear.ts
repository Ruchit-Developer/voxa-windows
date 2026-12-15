import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearRetained: { args: ["i32", "i32"], returns: "u32" },
});
type Policy = { op: "retain"; limit: number; days: number };
const history = host<typeof symbols, Policy, number>({
  open: () => symbols,
  act: (app, a) => app.tearRetained(a.limit, a.days),
});

export default test<Policy, undefined, { history: typeof history }>({
  id: "history-retention", maxSteps: 8, hosts: { history },
  choices: () => [10, 50, 100, 250].flatMap(limit => [0, 1, 7, 30, 90]
    .map(days => choice<Policy>({ op: "retain", limit, days }))),
  act(w, a) { w.hosts.history.send(a); },
  reply(w, { action: a }, count) {
    expect(count, "newest-within-both-limits").toEqual(Math.min(a.days ? 12 : 60, a.limit));
  },
});

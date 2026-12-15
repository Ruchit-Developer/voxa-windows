import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  resetTaps: { args: [], returns: "void" },
  sampleTap: { args: ["i32"], returns: "i32" },
});
type Pair = { op: "double-tap"; gap: number; start: number };
const fn = host<typeof symbols, Pair, number[]>({
  open() { symbols.resetTaps(); return symbols; },
  act(app, { start, gap }) {
    return [app.sampleTap(start), app.sampleTap(start + gap)];
  },
});

export default test<Pair, undefined, { fn: typeof fn }>({
  id: "fn-double-tap", hosts: { fn }, maxSteps: 10,
  // Separate pairs by enough time that a late tap cannot start the next pair.
  choices: w => [375, 385, 380].map(gap =>
    choice<Pair>({ op: "double-tap", gap, start: 10000 + w.step * 1000 })),
  act(w, a) { w.hosts.fn.send(a); },
  reply(w, { action }, events) {
    expect(events, "toggle-within-380ms").toEqual([0, action.gap <= 380 ? 13 : 0]);
  },
});

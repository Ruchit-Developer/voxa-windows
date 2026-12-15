import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearStartAudio: { args: [], returns: "void" },
  tearEndAudio: { args: [], returns: "void" },
  tearAppend: { args: ["bool", "u32"], returns: "void" },
  tearBuffered: { args: [], returns: "u32" },
  tearMix: { args: [], returns: "i32" },
});
type Action = { op: "restart" } | { op: "mix" } | { op: "append" | "late"; count: number };
const audio = host<typeof symbols, Action, { before: number; mixed: number }, number>({
  open() { symbols.tearStartAudio(); return symbols; },
  close(app) { app.tearEndAudio(); },
  observe: app => app.tearBuffered(),
  act(app, a) {
    const before = app.tearBuffered();
    const mixed = a.op === "mix" ? app.tearMix() : 0;
    if (a.op === "restart") app.tearStartAudio();
    else if (a.op !== "mix") app.tearAppend(a.op === "late", a.count);
    return { before, mixed };
  },
});

export default test<Action, undefined, { audio: typeof audio }>({
  id: "meeting-audio", hosts: { audio }, maxSteps: 10,
  choices: () => [choice<Action>({ op: "restart" }), choice<Action>({ op: "mix" }, 2),
    choice<Action>({ op: "late", count: 640 }), choice<Action>({ op: "append", count: 400 }),
    choice<Action>({ op: "append", count: 4096 })],
  act(w, a) { w.hosts.audio.send(a); },
  reply(w, { action: a }, reply) {
    const { before, mixed } = reply as { before: number; mixed: number };
    const after = w.snapshots.audio;
    if (a.op === "mix") {
      expect(mixed, "current-audio-only").toEqual(Math.min(before, 640) * 16383);
      expect(after, "drain-once").toEqual(Math.max(0, before - 640));
    }
    if (a.op === "restart") expect(after, "empty-on-restart").toEqual(0);
    if (a.op === "late") expect(after, "ignore-old-stream").toEqual(before);
    if (a.op === "append") expect(after, "bounded-buffer").toEqual(Math.min(4000, before + a.count));
  },
});

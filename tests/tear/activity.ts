import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear-activity.dylib`, {
  activityMeeting: { args: ["i32", "i32"], returns: "cstring" },
  activityTotals: { args: ["i32", "i32"], returns: "i32" },
  activityNavigate: { args: ["i32"], returns: "bool" },
  activitySearch: { args: ["i32", "cstring"], returns: "bool" },
  activityImportStatus: { args: ["i32"], returns: "bool" },
});
type Action = { op: "check"; index: number };
export function activity(id: string, indices: number[], check: (s: typeof symbols, index: number) => boolean) {
  const native = host<typeof symbols, Action, boolean>({
    open: () => symbols,
    act: (app, a) => check(app, a.index),
  });
  return test<Action, undefined, { native: typeof native }>({
    id, maxSteps: 4, hosts: { native },
    choices: () => indices.map(index => choice<Action>({ op: "check", index })),
    act(w, a) { w.hosts.native.send(a); },
    reply(w, _, result) { expect(result, id).toEqual(true); },
  });
}

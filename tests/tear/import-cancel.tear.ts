import { dlopen } from "bun:ffi";
import { choice, expect, host, test } from "@anomaly/tear/mbt";

const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearOpenImport: { args: [], returns: "void" },
  tearCancelImport: { args: [], returns: "void" },
  tearCanCancel: { args: [], returns: "bool" },
  tearLoaded: { args: [], returns: "bool" },
  import_cancelled: { args: [], returns: "bool" },
  speech_memory: { args: ["bool"], returns: "void" },
});
type Action = { op: "cancel" | "loaded" };
type Snap = { pending: boolean; loaded: boolean; enabled: boolean };
const panel = host<typeof symbols, Action, null, Snap>({
  open() { symbols.tearOpenImport(); return symbols; },
  act(app, a) {
    if (a.op === "cancel") app.tearCancelImport();
    else app.speech_memory(true);
    return null;
  },
  observe: app => ({ pending: app.import_cancelled(), loaded: app.tearLoaded(), enabled: app.tearCanCancel() }),
});

export default test<Action, undefined, { panel: typeof panel }>({
  id: "import-cancel", maxSteps: 2, hosts: { panel },
  choices(w) {
    const { pending, loaded } = w.snapshots.panel;
    return [
      ...(!pending ? [choice<Action>({ op: "cancel" })] : []),
      ...(!loaded ? [choice<Action>({ op: "loaded" })] : []),
    ];
  },
  act(w, a) { w.hosts.panel.send(a); },
  check(w) {
    const { pending, enabled } = w.snapshots.panel;
    expect(enabled, "disable-pending-cancel").toEqual(!pending);
  },
});
